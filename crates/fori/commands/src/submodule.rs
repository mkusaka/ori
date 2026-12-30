//! Resolve paths from the superproject index, not from an untrusted manifest.
mod absorb;
mod add;
pub(crate) use add::move_link;
pub(crate) mod children;
pub(crate) mod deinit;
mod edit;
mod foreach;
mod fresh;
mod mapping;
mod options;
pub(crate) use mapping::contents as manifest_contents;
mod remote;
pub(crate) mod selection;
mod status;
mod summary;
pub(crate) mod sync;
mod update;
use selection::Selection;
mod url;

#[derive(Clone, Copy, PartialEq)]
enum Operation {
    Status,
    Init,
    Sync,
}
use crate::{Context, ExitStatus, output_error};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use std::{
    ffi::OsString,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
};

// Fresh only admits the default files layout. Unlike clone, the submodule
// helper accepts format names, never an object directory payload.
fn check_object_storage(value: &[u8]) -> Result<()> {
    if value != b"files" {
        return Err(Error::invalid(format!("unknown object storage format '{}'", String::from_utf8_lossy(value))));
    }
    Ok(())
}

pub(crate) fn manifest_section(bytes: &[u8], path: &[u8]) -> Result<Option<Vec<u8>>> {
    let config = mapping::parse(bytes)?;
    Ok(mapping::by_path(&config)?.get(path).map(|entry| [b"submodule.".as_slice(), entry.name].concat()))
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    if !ctx.cwd.starts_with(ctx.root()?) {
        eprintln!("fatal: git-submodule cannot be used without a working tree.");
        return Ok(ExitStatus::Failure);
    }
    match args {
        [action, rest @ ..] if action == "set-branch" || action == "set-url" => {
            return edit::run(ctx, rest, action == "set-url", false);
        }
        [flag, action, rest @ ..]
            if (flag == "--quiet" || flag == "-q") && (action == "set-branch" || action == "set-url") =>
        {
            return edit::run(ctx, rest, action == "set-url", true);
        }
        [action, rest @ ..] if action == "add" => return add::run(ctx, rest, false, false),
        [flag, action, rest @ ..] if (flag == "--quiet" || flag == "-q") && action == "add" => {
            return add::run(ctx, rest, true, false);
        }
        [action, rest @ ..] if action == "summary" => return summary::run(ctx, rest),
        [action, rest @ ..] if action == "absorbgitdirs" => return absorb::run(ctx, rest),
        [action, rest @ ..] if action == "deinit" => return deinit::run(ctx, rest, false),
        [flag, action, rest @ ..] if (flag == "--quiet" || flag == "-q") && action == "deinit" => {
            return deinit::run(ctx, rest, true);
        }
        [action, rest @ ..] if action == "update" => return update::run(ctx, rest, false, false),
        [flag, action, rest @ ..] if (flag == "--quiet" || flag == "-q") && action == "update" => {
            return update::run(ctx, rest, true, false);
        }
        [action, rest @ ..] if action == "foreach" => return foreach::run(ctx, rest, false, false),
        [flag, action, rest @ ..] if (flag == "--quiet" || flag == "-q") && action == "foreach" => {
            return foreach::run(ctx, rest, true, false);
        }
        _ => (),
    }
    let mut op = Operation::Status;
    let mut quiet = false;
    let mut cached = false;
    let mut recursive = false;
    let mut action = false;
    let mut options = true;
    let mut paths = Vec::new();
    for arg in args {
        match arg.as_bytes() {
            b"--" | b"--end-of-options" | b"--recursive" if options && !action => {
                eprintln!("usage: git submodule [--quiet] [--cached]");
                return Ok(ExitStatus::Failure);
            }
            b"--" if options => options = false,
            b"init" if options && !action => {
                op = Operation::Init;
                action = true;
            }
            b"status" if options && !action => action = true,
            b"sync" if options && !action => {
                op = Operation::Sync;
                action = true;
            }
            b"-q" | b"--quiet" if options => quiet = true,
            b"--cached" if options => cached = true,
            b"--recursive" if options => recursive = true,
            v if options
                && !action
                && !v.starts_with(b"-")
                && !matches!(
                    v,
                    b"add"
                        | b"deinit"
                        | b"update"
                        | b"summary"
                        | b"foreach"
                        | b"absorbgitdirs"
                        | b"set-url"
                        | b"set-branch"
                ) =>
            {
                eprintln!("usage: git submodule [--quiet] [--cached]");
                return Ok(ExitStatus::Failure);
            }
            v if options && (!action || v.starts_with(b"-")) => {
                return Err(Error::unsupported("submodule command or option"));
            }
            _ => paths.push(arg.clone()),
        }
    }
    if op != Operation::Status && cached || op == Operation::Init && recursive {
        return Ok(ExitStatus::Usage);
    }
    if op == Operation::Sync {
        let mut plan = sync::Plan { quiet, recursive, ..Default::default() };
        let matched = match ctx.repo.layout.format {
            Format::Sha1 => plan.visit::<Sha1>(ctx, &paths, None, 0)?,
            Format::Sha256 => plan.visit::<Sha256>(ctx, &paths, None, 0)?,
        };
        if !matched {
            return Ok(ExitStatus::Failure);
        }
        plan.prepare()?.publish()?;
        ctx.out.write_all(&plan.messages).map_err(output_error)?;
        return Ok(ExitStatus::Success);
    }
    let mut listing = status::Listing { quiet, cached, recursive, ..Default::default() };
    let matched = match ctx.repo.layout.format {
        Format::Sha1 => execute::<Sha1>(ctx, op, &mut listing, &paths, 0)?,
        Format::Sha256 => execute::<Sha256>(ctx, op, &mut listing, &paths, 0)?,
    };
    if !matched {
        return Ok(ExitStatus::Failure);
    }
    ctx.out.write_all(&listing.bytes).map_err(output_error)?;
    Ok(ExitStatus::Success)
}

pub(crate) fn helper(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    if let [action, rest @ ..] = args
        && action == "clone"
    {
        return fresh::helper(ctx, rest);
    }
    if let [action, rest @ ..] = args
        && action == "update"
    {
        return update::run(ctx, rest, false, true);
    }
    if let [action, rest @ ..] = args
        && action == "get-default-remote"
    {
        return remote::run(ctx, rest);
    }
    if let [action, name] = args
        && action == "gitdir"
    {
        mapping::validate(name.as_bytes())?;
        let layout = &ctx.repo.layout;
        let Some(name) = name.to_str() else { return Err(Error::unsupported("non-UTF-8 module name")) };
        let key = format!("submodule.{name}.gitdir");
        let path = if ctx.repo.config.raw(&key).is_some() {
            match layout.format {
                Format::Sha1 => mapping::configured::<Sha1>(ctx, name)?,
                Format::Sha256 => mapping::configured::<Sha256>(ctx, name)?,
            }
        } else if ctx.repo.config.boolean("extensions.submodulepathconfig", false)? {
            return Err(Error::unsupported("missing configured submodule gitdir"));
        } else {
            layout.git_dir.strip_prefix(ctx.root()?).unwrap_or(&layout.git_dir).join("modules").join(name)
        };
        ctx.out.write_all(path.as_os_str().as_bytes()).map_err(output_error)?;
        ctx.out.write_all(b"\n").map_err(output_error)?;
        return Ok(ExitStatus::Success);
    }
    if let [action, rest @ ..] = args
        && action == "foreach"
    {
        return foreach::run(ctx, rest, false, true);
    }
    if let [action, rest @ ..] = args
        && action == "add"
    {
        return add::run(ctx, rest, false, true);
    }
    if args.first().is_some_and(|a| {
        a == "summary"
            || a == "absorbgitdirs"
            || a == "deinit"
            || a == "init"
            || a == "status"
            || a == "sync"
            || a == "set-branch"
            || a == "set-url"
    }) {
        return run(ctx, args);
    }
    Err(Error::unsupported("submodule helper"))
}

fn execute<H: HashKind>(
    ctx: &Context<'_>,
    op: Operation,
    listing: &mut status::Listing,
    paths: &[OsString],
    depth: u8,
) -> Result<bool> {
    let root = ctx.root()?;
    let mut selection = Selection::new(ctx, paths)?;
    let (image, _) = crate::sparse_checkout::read_expanded::<H>(ctx)?;
    let cfg = mapping::load(ctx, &image)?;
    let mappings = mapping::by_path(&cfg)?;
    let mut links = Vec::new();
    let mut last_conflict = None;
    for slot in image.index.slots() {
        let entry = image.index.entry(slot)?;
        if entry.mode == 0o040000 {
            return Err(Error::unsupported("sparse submodule index"));
        }
        if !selection.selected(entry.path)? || entry.mode != 0o160000 {
            continue;
        }
        if entry.stage != 0 && op != Operation::Status {
            return Err(Error::unsupported("unmerged submodule"));
        }
        let missing_url = || {
            Error::invalid(format!(
                "No url found for submodule path '{}' in .gitmodules",
                String::from_utf8_lossy(&crate::rev_parse::relative(
                    &ctx.cwd,
                    &root.join(std::ffi::OsStr::from_bytes(entry.path))
                ))
            ))
        };
        let Some(module) = mappings.get(entry.path) else {
            if op == Operation::Init {
                return Err(missing_url());
            }
            return Err(Error::invalid(format!(
                "no submodule mapping found in .gitmodules for path '{}'",
                String::from_utf8_lossy(entry.path)
            )));
        };
        let dir = mapping::directory(root, entry.path)?;
        if entry.stage != 0 {
            // One line per conflicted path, even when stage one is absent.
            if last_conflict != Some(entry.path) {
                listing.unmerged::<H>(ctx, &dir)?;
                last_conflict = Some(entry.path);
            }
            continue;
        }
        let name = std::str::from_utf8(module.name).map_err(|_| Error::unsupported("non-UTF-8 module name"))?;
        let key = format!("submodule.{name}");
        let known = ctx.repo.config.raw(&format!("{key}.url")).is_some();
        let active = selection.active(ctx, module.name, entry.path)?;
        if op == Operation::Init && paths.is_empty() && selection.active_paths.is_some() && !active {
            continue;
        }
        let resolved = if op == Operation::Init && !known {
            Some(url::resolve_relative(ctx, module.url.ok_or_else(missing_url)?, true)?)
        } else {
            None
        };
        if op == Operation::Status {
            let populated = active && foreach::populated(&ctx.repo, root, entry.path, module.name)?.is_some();
            listing.push(ctx, &dir, entry.id, populated, depth)?;
        }
        links.push((entry, module, key, active, resolved));
    }
    if !selection.matched(paths)? {
        return Ok(false);
    }
    if op == Operation::Status || links.is_empty() {
        return Ok(true);
    }
    if !ctx.repo.layout.common_dir.join("config").symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err(Error::invalid("expected regular repository config"));
    }
    for (entry, module, key, active, resolved) in links {
        {
            if !active {
                crate::config::set_local(ctx, format!("{key}.active").as_bytes(), Some(b"true"))?;
            }
            if let Some(value) = resolved {
                crate::config::set_local(ctx, format!("{key}.url").as_bytes(), Some(&value))?;
                if !listing.quiet {
                    let _ = writeln!(
                        io::stderr(),
                        "Submodule '{}' ({}) registered for path '{}'",
                        String::from_utf8_lossy(module.name),
                        String::from_utf8_lossy(if value.contains(&b'@') && value.windows(3).any(|s| s == b"://") {
                            b"<redacted>"
                        } else {
                            &value
                        }),
                        String::from_utf8_lossy(&crate::rev_parse::relative(
                            &ctx.cwd,
                            &root.join(std::ffi::OsStr::from_bytes(entry.path))
                        ))
                    );
                }
            }
            let update = format!("{key}.update");
            if module.update.is_some() && ctx.repo.config.raw(&update).is_none() {
                crate::config::set_local(ctx, update.as_bytes(), module.update)?;
            }
        }
    }
    Ok(true)
}
