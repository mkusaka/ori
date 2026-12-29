//! Construct the path in Git's spelling before applying --path-format.
use super::{Context, Error, Result, relative, shared_path};
use std::{
    ffi::OsStr,
    io::ErrorKind,
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
};

// Unlike canonicalize, Git accepts missing intermediate directories. Resolve a
// symlink before interpreting a subsequent `..`, even for a dangling target.
fn resolve(base: &mut PathBuf, path: &Path, remaining: &mut u8) -> Result<()> {
    for part in path.components() {
        match part {
            Component::CurDir => continue,
            Component::ParentDir => {
                base.pop();
                continue;
            }
            Component::Normal(name) => base.push(name),
            _ => {
                base.push(part);
                continue;
            }
        }
        match base.read_link() {
            Ok(target) => {
                *remaining = remaining.checked_sub(1).ok_or_else(|| Error::invalid("too many nested symlinks"))?;
                base.pop();
                resolve(base, &target, remaining)?;
            }
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::InvalidInput) => (),
            Err(e) => return Err(Error::io("resolve path", &*base, e)),
        }
    }
    Ok(())
}

fn skip_slashes(mut bytes: &[u8]) -> &[u8] {
    while let Some(rest) = bytes.strip_prefix(b"/") {
        bytes = rest;
    }
    bytes
}

fn git_path(ctx: &Context<'_>, name: &[u8]) -> Result<PathBuf> {
    let env = |key| ctx.repo.local_env(key).map(PathBuf::from);
    let grafts = name.strip_prefix(b"info/").is_some_and(|s| skip_slashes(s) == b"grafts");
    if grafts && let Some(path) = env("GIT_GRAFT_FILE") {
        return Ok(path);
    }
    if name == b"index"
        && let Some(path) = env("GIT_INDEX_FILE")
    {
        return Ok(path);
    }
    for prefix in [b"objects".as_slice(), b"hooks"] {
        if let Some(rest) = name.strip_prefix(prefix)
            && (rest.is_empty() || rest.starts_with(b"/"))
            && let Some(mut path) = if prefix == b"objects" {
                env("GIT_OBJECT_DIRECTORY")
            } else {
                ctx.repo.config.path("core.hookspath")?
            }
        {
            path.as_mut_os_string().push(OsStr::from_bytes(rest));
            return Ok(path);
        }
    }
    let name = if grafts { b"info/grafts".as_slice() } else { name };
    let mut dir = directory(ctx, shared_path(name));
    // This is a suffix, not a path to join: a leading slash must not discard git_dir.
    if !dir.as_os_str().as_bytes().ends_with(b"/") {
        dir.as_mut_os_string().push("/");
    }
    dir.as_mut_os_string().push(OsStr::from_bytes(name));
    Ok(dir)
}

fn directory(ctx: &Context<'_>, common: bool) -> PathBuf {
    let layout = &ctx.repo.layout;
    if common {
        if let Some(dir) = ctx.repo.local_env("GIT_COMMON_DIR") {
            return PathBuf::from(dir);
        }
        if layout.common_dir != layout.git_dir {
            return layout.common_dir.clone();
        }
    }
    if let Some(dir) = &ctx.git_dir {
        if !ctx.cwd.join(dir).is_file() {
            return PathBuf::from(dir);
        }
    } else if ctx.repo.dot_git_here()
        || layout.worktree.as_ref().is_some_and(|root| {
            let dot = root.join(".git");
            dot == layout.git_dir || dot.is_symlink() && dot.is_dir()
        })
    {
        return PathBuf::from(".git");
    } else if layout.git_dir == ctx.cwd {
        return PathBuf::from(".");
    }
    layout.git_dir.clone()
}

pub(super) fn display(ctx: &Context<'_>, name: Option<&[u8]>, absolute: Option<bool>) -> Result<Vec<u8>> {
    let path = match name {
        Some(name) => git_path(ctx, name)?,
        None => directory(ctx, true),
    };
    let mut raw = path.as_os_str().as_bytes();
    if name.is_some()
        && let Some(rest) = raw.strip_prefix(b"./")
    {
        raw = skip_slashes(rest);
    }
    let path = Path::new(OsStr::from_bytes(raw));
    let root = ctx.repo.layout.worktree.as_deref().unwrap_or(&ctx.cwd);
    if absolute.is_none() && (path.is_absolute() || ctx.cwd == root) {
        return Ok(if raw.is_empty() { b"./".to_vec() } else { raw.to_vec() });
    }
    let target = if absolute == Some(true) || absolute == Some(false) && path.is_relative() {
        let mut resolved = root.to_owned();
        resolve(&mut resolved, path, &mut 33)?;
        if absolute == Some(true) {
            return Ok(resolved.as_os_str().as_bytes().to_vec());
        }
        resolved
    } else {
        root.join(path)
    };
    let mut result = relative(&ctx.cwd, &target);
    if target.as_os_str().as_bytes().ends_with(b"/") && !result.ends_with(b"/") {
        result.push(b'/');
    }
    Ok(result)
}
