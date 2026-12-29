//! Resolve paths from the superproject index, not from an untrusted manifest.
mod edit;
mod foreach;
mod mapping;
mod remote;
mod status;
mod url;

#[derive(Clone, Copy, PartialEq)]
enum Operation {
    Status,
    Init,
    Sync,
}
use crate::{Context, ExitStatus, output_error, stage::Snapshot};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use std::{
    ffi::OsString,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    ctx.root()?;
    match args {
        [action, rest @ ..] if action == "set-branch" || action == "set-url" => {
            return edit::run(ctx, rest, action == "set-url", false);
        }
        [flag, action, rest @ ..]
            if (flag == "--quiet" || flag == "-q") && (action == "set-branch" || action == "set-url") =>
        {
            return edit::run(ctx, rest, action == "set-url", true);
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
            v if options && (!action || v.starts_with(b"-")) => {
                return Err(Error::unsupported("submodule command or option"));
            }
            path => {
                mapping::validate(path)?;
                paths.push(path);
            }
        }
    }
    if op == Operation::Sync && recursive {
        return Err(Error::unsupported("recursive submodule sync"));
    }
    if op != Operation::Status && (cached || recursive) {
        return Ok(ExitStatus::Usage);
    }
    if !ctx.repo.layout.prefix.is_empty() && (op != Operation::Status || !paths.is_empty()) {
        return Err(Error::unsupported("submodule pathspec from subdirectory"));
    }
    let mut listing = status::Listing { quiet, cached, recursive, ..Default::default() };
    match ctx.repo.layout.format {
        Format::Sha1 => execute::<Sha1>(ctx, op, &mut listing, &paths, 0)?,
        Format::Sha256 => execute::<Sha256>(ctx, op, &mut listing, &paths, 0)?,
    }
    ctx.out.write_all(&listing.bytes).map_err(output_error)?;
    Ok(ExitStatus::Success)
}

pub(crate) fn helper(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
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
        if ctx.repo.config.raw(&key).is_some() || ctx.repo.config.raw("extensions.submodulepathconfig").is_some() {
            return Err(Error::unsupported("configured submodule gitdir"));
        }
        let path = layout.common_dir.join("modules").join(name);
        let relative = path.strip_prefix(ctx.root()?).unwrap_or(&path);
        ctx.out.write_all(relative.as_os_str().as_bytes()).map_err(output_error)?;
        ctx.out.write_all(b"\n").map_err(output_error)?;
        return Ok(ExitStatus::Success);
    }
    if let [action, rest @ ..] = args
        && action == "foreach"
    {
        return foreach::run(ctx, rest, false, true);
    }
    if args.first().is_some_and(|a| a == "init" || a == "status" || a == "sync" || a == "set-branch" || a == "set-url")
    {
        return run(ctx, args);
    }
    Err(Error::unsupported("submodule helper"))
}

fn execute<H: HashKind>(
    ctx: &Context<'_>,
    op: Operation,
    listing: &mut status::Listing,
    paths: &[&[u8]],
    depth: u8,
) -> Result<()> {
    let root = ctx.root()?;
    if ctx.repo.config.raw("submodule.active").is_some() {
        return Err(Error::unsupported("active submodule pathspec"));
    }
    let image = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let cfg = mapping::load(ctx, &image)?;
    let mappings = mapping::by_path(&cfg)?;
    let mut links = Vec::new();
    for slot in image.index.slots() {
        let entry = image.index.entry(slot)?;
        if entry.mode == 0o040000 {
            return Err(Error::unsupported("sparse submodule index"));
        }
        if entry.mode != 0o160000 || (!paths.is_empty() && !paths.contains(&entry.path)) {
            continue;
        }
        if entry.stage != 0 {
            return Err(Error::unsupported("unmerged submodule"));
        }
        let Some(module) = mappings.get(entry.path) else {
            return Err(Error::invalid(format!(
                "no submodule mapping found in .gitmodules for path '{}'",
                String::from_utf8_lossy(entry.path)
            )));
        };
        let dir = mapping::directory(root, entry.path)?;
        let name = std::str::from_utf8(module.name).map_err(|_| Error::unsupported("non-UTF-8 module name"))?;
        let key = format!("submodule.{name}");
        let known = ctx.repo.config.raw(&format!("{key}.url")).is_some();
        let active = ctx.repo.config.boolean(&format!("{key}.active"), known)?;
        if op == Operation::Sync && active && foreach::populated(&ctx.repo, root, entry.path, module.name)?.is_some() {
            return Err(Error::unsupported("populated submodule sync"));
        }
        let resolved = if (op == Operation::Init && !known) || (op == Operation::Sync && active) {
            Some(url::resolve(ctx, module.url.ok_or_else(|| Error::invalid("missing submodule URL"))?)?)
        } else {
            None
        };
        if op == Operation::Status {
            let populated = active && foreach::populated(&ctx.repo, root, entry.path, module.name)?.is_some();
            listing.push(ctx, &dir, entry.id, populated, depth)?;
        }
        links.push((entry, module, key, active, resolved));
    }
    if paths.iter().any(|path| !links.iter().any(|(entry, ..)| entry.path == *path)) {
        return Err(Error::unsupported("submodule pathspec"));
    }
    if op == Operation::Status || links.is_empty() {
        return Ok(());
    }
    if !ctx.repo.layout.common_dir.join("config").symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err(Error::invalid("expected regular repository config"));
    }
    for (entry, module, key, active, resolved) in links {
        if op == Operation::Sync {
            if let Some(value) = resolved {
                crate::config::set_local(ctx, format!("{key}.url").as_bytes(), Some(&value))?;
                if !listing.quiet {
                    listing.bytes.extend_from_slice(b"Synchronizing submodule url for '");
                    listing.bytes.extend_from_slice(entry.path);
                    listing.bytes.extend_from_slice(b"'\n");
                }
            }
        } else {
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
                        String::from_utf8_lossy(&value),
                        String::from_utf8_lossy(entry.path)
                    );
                }
            }
            let update = format!("{key}.update");
            if module.update.is_some() && ctx.repo.config.raw(&update).is_none() {
                crate::config::set_local(ctx, update.as_bytes(), module.update)?;
            }
        }
    }
    Ok(())
}
