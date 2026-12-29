//! Registration edits configuration, never the scheduler.
use crate::config::{self, Matcher, Outcome, Request};
use crate::{Context, ExitStatus};
use fori_core::{Error, Result};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

const KEY: &[u8] = b"maintenance.repo";

fn contains(path: &Path, root: &[u8]) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => (),
        Ok(_) => return Err(Error::unsupported("non-regular maintenance config")),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(Error::io("stat config", path, e)),
    }
    let bytes = fs::read(path).map_err(|e| Error::io("read config", path, e))?;
    let mut found = false;
    fori_repo::parse(&bytes, |key, value| {
        found |= key == KEY && value == Some(root);
        Ok(())
    })?;
    Ok(found)
}

pub(super) fn run(ctx: &Context<'_>, args: &[OsString], remove: bool) -> Result<ExitStatus> {
    let mut force = false;
    let mut file = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            b"--force" | b"-f" if remove => force = true,
            b"--no-force" if remove => force = false,
            b"--config-file" => {
                let Some(path) = args.next() else { return Ok(ExitStatus::Usage) };
                file = Some(path.as_os_str());
            }
            b"--" if args.len() == 0 => break,
            raw => {
                let Some(path) = raw.strip_prefix(b"--config-file=") else { return Ok(ExitStatus::Usage) };
                file = Some(OsStr::from_bytes(path));
            }
        }
    }
    let layout = &ctx.repo.layout;
    let root = layout.worktree.as_ref().unwrap_or(&layout.git_dir);
    let canonical = root.canonicalize().map_err(|e| Error::io("resolve maintenance repository", root, e))?;
    let value = canonical.as_os_str().as_bytes();
    let registered = ctx.repo.config.entries().any(|(_, key, v)| key == KEY && v == Some(value));
    let path = match file {
        Some(name) => root.join(name),
        None => config::global_path(ctx)?,
    };
    let present = contains(&path, value)?;
    if remove {
        if !(if file.is_some() { present } else { registered }) {
            return if force { Ok(ExitStatus::Success) } else { Err(Error::invalid("repository is not registered")) };
        }
        let request = Request::Pair { key: KEY, value: None, matcher: Matcher::Fixed(value), all: true, append: false };
        if config::edit::apply(&path, request)? != Outcome::Changed {
            return Err(Error::invalid("could not unregister repository"));
        }
    } else {
        contains(&layout.common_dir.join("config"), value)?;
        config::set_local(ctx, b"maintenance.auto", Some(b"false"))?;
        if ctx.repo.config.raw("maintenance.strategy").is_none() {
            config::set_local(ctx, b"maintenance.strategy", Some(b"incremental"))?;
        }
        // An explicit file is not necessarily among the loaded config sources.
        if !registered {
            let request =
                Request::Pair { key: KEY, value: Some(value), matcher: Matcher::Any, all: false, append: true };
            if config::edit::apply(&path, request)? != Outcome::Changed {
                return Err(Error::invalid("could not register repository"));
            }
        }
    }
    Ok(ExitStatus::Success)
}
