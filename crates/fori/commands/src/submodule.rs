//! Resolve paths from the superproject index, not from an untrusted manifest.
mod absorb;
mod add;
pub(crate) use add::move_link;
pub(crate) mod children;
pub(crate) mod deinit;
mod edit;
mod foreach;
mod fresh;
mod helper_clone;
pub(crate) use fresh::Checkout as InitialCheckout;
mod mapping;
mod options;
pub(crate) use mapping::{Gitdirs, admin, contents as manifest_contents};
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

pub(crate) fn run(ctx: &mut Context<'_>, mut args: &[OsString]) -> Result<ExitStatus> {
    let (mut quiet, mut cached) = (false, false);
    while let Some((flag, rest)) = args.split_first() {
        match flag.as_bytes() {
            b"-q" | b"--quiet" => quiet = true,
            b"--cached" => cached = true,
            _ => break,
        }
        args = rest;
    }
    dispatch(ctx, args, quiet, cached, false)
}

fn dispatch(ctx: &mut Context<'_>, args: &[OsString], quiet: bool, cached: bool, helper: bool) -> Result<ExitStatus> {
    let root = if helper { Some(ctx.root()?) } else { ctx.repo.layout.worktree.as_deref() };
    if !root.is_some_and(|root| ctx.cwd.starts_with(root)) {
        eprintln!("fatal: git-submodule cannot be used without a working tree.");
        return Ok(ExitStatus::Failure);
    }
    let (action, rest) = args.split_first().map_or((b"status".as_slice(), args), |(a, rest)| (a.as_bytes(), rest));
    if cached && !matches!(action, b"status" | b"summary") {
        return options::usage();
    }
    let op = match action {
        b"set-branch" | b"set-url" => return edit::run(ctx, rest, action, quiet, helper),
        b"add" => return add::run(ctx, rest, quiet),
        b"summary" => return summary::run(ctx, rest, cached, helper),
        b"absorbgitdirs" => return absorb::run(ctx, rest),
        b"deinit" => return deinit::run(ctx, rest, quiet, helper),
        b"update" => return update::run(ctx, rest, quiet),
        b"foreach" => return foreach::run(ctx, rest, quiet, helper),
        b"init" => Operation::Init,
        b"status" => Operation::Status,
        b"sync" => Operation::Sync,
        _ => return options::usage(),
    };
    let options::Arguments { quiet, cached, recursive, super_prefix, operands: paths, .. } =
        match options::parse(ctx, action, rest, helper, quiet, cached)? {
            Ok(options) => options,
            Err(status) => return Ok(status),
        };
    if !super_prefix.is_empty() && !ctx.repo.layout.prefix.is_empty() {
        return Err(Error::unsupported("submodule with both prefix and super-prefix"));
    }
    if op == Operation::Sync {
        let parent = sync::Inputs::capture(ctx)?;
        let mut plan = sync::Plan { quiet, recursive, super_prefix, ..Default::default() };
        let matched = match ctx.repo.layout.format {
            Format::Sha1 => plan.visit::<Sha1>(ctx, &paths, None, 0)?,
            Format::Sha256 => plan.visit::<Sha256>(ctx, &paths, None, 0)?,
        };
        if !matched {
            return Ok(ExitStatus::Failure);
        }
        plan.prepare(ctx, Some(parent))?.publish()?;
        ctx.out.write_all(&plan.messages).map_err(output_error)?;
        return Ok(ExitStatus::Success);
    }
    let mut listing = status::Listing { quiet, cached, recursive, super_prefix, ..Default::default() };
    let matched = match ctx.repo.layout.format {
        Format::Sha1 => execute::<Sha1>(ctx, op, &mut listing, &paths, 0, None)?,
        Format::Sha256 => execute::<Sha256>(ctx, op, &mut listing, &paths, 0, None)?,
    };
    if !matched {
        return Ok(ExitStatus::Failure);
    }
    ctx.out.write_all(&listing.bytes).map_err(output_error)?;
    Ok(ExitStatus::Success)
}

pub(crate) fn helper(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    if let [action, rest @ ..] = args
        && (action == "clone" || action == "add")
    {
        return helper_clone::run(ctx, rest, action == "add");
    }
    if let [action, rest @ ..] = args
        && action == "update"
    {
        return update::direct(ctx, rest);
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
        if layout.submodule_paths {
            mapping::admin(&ctx.repo, name.as_bytes())?;
            let value = ctx.repo.config.get(&format!("submodule.{name}.gitdir")).unwrap_or_default();
            ctx.out.write_all(value).map_err(output_error)?;
        } else {
            let path = layout.git_dir.strip_prefix(ctx.root()?).unwrap_or(&layout.git_dir).join("modules").join(name);
            ctx.out.write_all(path.as_os_str().as_bytes()).map_err(output_error)?;
        }
        ctx.out.write_all(b"\n").map_err(output_error)?;
        return Ok(ExitStatus::Success);
    }
    if let [action, rest @ ..] = args
        && action == "foreach"
    {
        return foreach::run(ctx, rest, false, true);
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
        return dispatch(ctx, args, false, false, true);
    }
    Err(Error::unsupported("submodule helper"))
}

// A helper's super-prefix is literal output, never a filesystem or pathspec prefix.
fn display_path(prefix: &[u8], top: &std::path::Path, dir: &std::path::Path) -> Vec<u8> {
    let relative = crate::rev_parse::relative(top, dir);
    if prefix.is_empty() { relative } else { [prefix, &relative].concat() }
}

struct InitGuard<'a> {
    parent: &'a mut fresh::Parent,
    verify: &'a dyn Fn(&fori_repo::Repository) -> Result<()>,
}

impl InitGuard<'_> {
    fn check(&self, repo: &fori_repo::Repository) -> Result<()> {
        self.parent.check(repo)?;
        (self.verify)(repo)
    }
}

// Clones that follow a registration resolve the gitdirs it has just recorded.
fn reload(ctx: &mut Context<'_>) -> Result<()> {
    if ctx.repo.layout.submodule_paths {
        let current = fori_repo::Repository::discover_child(ctx.root()?, &ctx.overrides)?;
        if current.layout.git_dir != ctx.repo.layout.git_dir || !current.layout.submodule_paths {
            return Err(Error::invalid("superproject changed during submodule registration"));
        }
        ctx.repo.config = current.config;
    }
    Ok(())
}

fn execute<H: HashKind>(
    ctx: &Context<'_>,
    op: Operation,
    listing: &mut status::Listing,
    paths: &[OsString],
    depth: u8,
    guard: Option<&mut InitGuard<'_>>,
) -> Result<bool> {
    let root = ctx.root()?;
    let mut selection = Selection::new(ctx, paths)?;
    let mut plan = sync::Plan::default();
    let inputs = (op == Operation::Init).then(|| sync::Inputs::capture(ctx)).transpose()?;
    let image =
        if inputs.is_some() { plan.snapshot::<H>(ctx)? } else { crate::sparse_checkout::read_expanded::<H>(ctx)?.0 };
    let cfg = mapping::load(ctx, &image)?;
    let mappings = mapping::by_path(&cfg)?;
    let mut gitdirs = mapping::Gitdirs::new(&ctx.repo)?;
    let mut edits = sync::Edits::new();
    let mut last_conflict = None;
    let Some(slots) = selection.gitlinks(&image.index, paths)? else { return Ok(false) };
    for slot in slots {
        let entry = image.index.entry(slot)?;
        if entry.stage != 0 && op != Operation::Status {
            return Err(Error::unsupported("unmerged submodule"));
        }
        let missing_url = || {
            Error::invalid(format!(
                "No url found for submodule path '{}' in .gitmodules",
                String::from_utf8_lossy(&display_path(
                    &listing.super_prefix,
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
        let (dir, replaced) = if op == Operation::Status {
            mapping::status_path(root, entry.path)?
        } else {
            (mapping::directory(root, entry.path)?, false)
        };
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
            Some(url::resolve_relative(ctx, module.url.ok_or_else(missing_url)?, true, None)?)
        } else {
            None
        };
        if op == Operation::Status {
            let populated =
                active && !replaced && foreach::populated(&ctx.repo, root, entry.path, module.name)?.is_some();
            listing.push(ctx, &dir, entry, populated, depth)?;
            continue;
        }
        if !active {
            edits.push((format!("{key}.active").into_bytes(), b"true".to_vec()));
        }
        if let Some(value) = resolved {
            if !listing.quiet {
                let url = if value.contains(&b'@') && value.windows(3).any(|s| s == b"://") {
                    b"<redacted>".as_slice()
                } else {
                    &value
                };
                plan.messages.extend_from_slice(
                    &[
                        b"Submodule '".as_slice(),
                        module.name,
                        b"' (",
                        url,
                        b") registered for path '",
                        &display_path(&listing.super_prefix, &ctx.cwd, &dir),
                        b"'\n",
                    ]
                    .concat(),
                );
            }
            edits.push((format!("{key}.url").into_bytes(), value.into_owned()));
        }
        let update = format!("{key}.update");
        if let Some(value) = module.update
            && ctx.repo.config.raw(&update).is_none()
        {
            edits.push((update.into_bytes(), value.to_vec()));
        }
        if let Some(value) = gitdirs.plan(module.name)?.value {
            edits.push((format!("{key}.gitdir").into_bytes(), value));
        }
    }
    if !edits.is_empty() {
        plan.edits.insert(ctx.repo.layout.common_dir.join("config"), edits);
        let configs = plan.prepare_init(ctx, inputs)?;
        // Discovery may predate the first config stamp, including during a private clone.
        let current = fori_repo::Repository::discover_child(root, &ctx.overrides)?;
        if current.layout.git_dir != ctx.repo.layout.git_dir
            || current.layout.common_dir != ctx.repo.layout.common_dir
            || current.layout.worktree != ctx.repo.layout.worktree
            || !fresh::settings(&current.config).eq(fresh::settings(&ctx.repo.config))
        {
            return Err(Error::invalid("configuration changed during submodule initialization"));
        }
        if let Some(guard) = &guard {
            guard.check(&ctx.repo)?;
        }
        configs.publish_init(|| {
            if let Some(guard) = guard {
                guard.parent.registered(ctx)?;
                (guard.verify)(&ctx.repo)?;
            }
            Ok(())
        })?;
        io::stderr().write_all(&plan.messages).map_err(output_error)?;
    }
    Ok(true)
}
