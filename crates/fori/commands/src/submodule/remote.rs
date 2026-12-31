use super::{foreach, mapping, url};
use crate::{Context, ExitStatus, output_error};
use fori_core::{Error, Result};
use fori_repo::Repository;
use std::{
    ffi::OsString,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::{Component, Path},
};

pub(super) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let [arg] = args else {
        let _ = writeln!(io::stderr(), "usage: git submodule--helper get-default-remote <path>");
        return Ok(ExitStatus::Usage);
    };
    let root = ctx.root()?;
    let mut dir = ctx.cwd.clone();
    for part in Path::new(arg).components() {
        match part {
            Component::CurDir => (),
            Component::ParentDir if dir != root && dir.pop() => (),
            Component::Normal(name) => dir.push(name),
            _ => return Err(Error::unsupported("absolute or external submodule lookup")),
        }
    }
    let path = dir.strip_prefix(root).map_err(|_| Error::invalid("external submodule lookup"))?.as_os_str().as_bytes();
    let name = lookup(ctx, &ctx.repo, path, 0)?.ok_or_else(|| {
        Error::invalid(format!("could not get a repository handle for submodule '{}'", arg.to_string_lossy()))
    })?;
    ctx.out.write_all(&name).map_err(output_error)?;
    ctx.out.write_all(b"\n").map_err(output_error)?;
    Ok(ExitStatus::Success)
}

fn lookup(ctx: &Context<'_>, parent: &Repository, path: &[u8], depth: u8) -> Result<Option<Vec<u8>>> {
    if depth >= 32 {
        return Err(Error::invalid("submodule recursion too deep"));
    }
    let root = parent.layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing submodule worktree"))?;
    let manifest = mapping::read(root)?.unwrap_or_default();
    let modules = mapping::by_path(&manifest)?;
    // Validate each gitfile against its own parent before opening its config.
    for end in path.iter().enumerate().filter_map(|(i, c)| (*c == b'/').then_some(i)).chain([path.len()]) {
        let Some((prefix, tail)) = path.split_at_checked(end) else { continue };
        let Some(module) = modules.get(prefix) else { continue };
        let Some(dir) = foreach::populated(parent, root, prefix, module.name)? else { return Ok(None) };
        let child = Repository::discover_child(&dir, &ctx.overrides)?;
        if child.layout.worktree.as_deref() != Some(&dir) {
            return Ok(None);
        }
        if let Some(rest) = tail.strip_prefix(b"/") {
            return lookup(ctx, &child, rest, depth + 1);
        }
        // Only a direct mapping in the original superproject supplies a
        // preferred URL. Otherwise Git uses the nested repository's default.
        let url = if depth == 0 { module.url } else { None };
        return Ok(Some(name(ctx, &child, url)?.to_vec()));
    }
    Ok(None)
}

pub(super) fn branch(ctx: &Context<'_>, manifest: &fori_repo::Config, name: &str, detaching: bool) -> Result<Vec<u8>> {
    let key = format!("submodule.{name}.branch");
    let branch = ctx.repo.config.get(&key).or_else(|| manifest.get(&key)).unwrap_or(b"HEAD");
    if branch != b"." {
        return Ok(branch.to_vec());
    }
    // Recursive selection runs after the enclosing checkout has detached.
    if !detaching && let Some(branch) = url::branch(&ctx.repo.layout)?.strip_prefix(b"refs/heads/") {
        return Ok(branch.to_vec());
    }
    Err(Error::invalid(format!(
        "Submodule ({name}) branch configured to inherit branch from superproject, but the superproject is not on any branch"
    )))
}

pub(super) fn name<'a>(ctx: &Context<'_>, child: &'a Repository, raw_url: Option<&[u8]>) -> Result<&'a [u8]> {
    let mut remote = None;
    if let Some(raw) = raw_url {
        let resolved = url::resolve(ctx, raw)?;
        let expected = crate::transfer::config::fetch_url(&child.config, None, Some(&resolved))?;
        for (_, key, _) in child.config.entries() {
            if let Some(name) = key.strip_prefix(b"remote.").and_then(|k| k.strip_suffix(b".url"))
                && crate::transfer::config::urls(&child.config, name, false, false)?.contains(&expected)
            {
                remote = Some(name);
                break;
            }
        }
    }
    match remote {
        Some(name) => Ok(name),
        None => url::default_remote(child),
    }
}
