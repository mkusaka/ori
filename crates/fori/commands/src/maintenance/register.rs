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

#[derive(Default)]
struct Registration {
    found: bool,
    missing_value: bool,
}

impl Registration {
    fn observe(&mut self, key: &[u8], value: Option<&[u8]>, root: &[u8]) {
        if key == KEY {
            self.found |= value == Some(root);
            self.missing_value |= value.is_none();
        }
    }

    fn registered(&self) -> bool {
        // Git rejects the entire list if even one entry has no value.
        if self.missing_value {
            eprintln!("error: missing value for 'maintenance.repo'");
            return false;
        }
        self.found
    }
}

fn inspect(path: &Path, root: &[u8]) -> Result<Registration> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => (),
        Ok(_) => return Err(Error::unsupported("non-regular maintenance config")),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Registration::default()),
        Err(e) => return Err(Error::io("stat config", path, e)),
    }
    let bytes = fs::read(path).map_err(|e| Error::io("read config", path, e))?;
    let mut found = Registration::default();
    fori_repo::parse(&bytes, |key, value| {
        found.observe(key, value, root);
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
    let mut loaded = Registration::default();
    for (_, key, v) in ctx.repo.config.entries() {
        loaded.observe(key, v, value);
    }
    let path = match file {
        Some(name) => root.join(name),
        None => config::global_path(ctx)?,
    };
    let target = inspect(&path, value)?;
    if remove {
        let registration = if file.is_some() { target } else { loaded };
        if !registration.registered() {
            return if force {
                Ok(ExitStatus::Success)
            } else {
                Err(Error::invalid(format!("repository '{}' is not registered", canonical.display())))
            };
        }
        let request = Request::Pair { key: KEY, value: None, matcher: Matcher::Fixed(value), all: true, append: false };
        if config::edit::apply(&path, request)? != Outcome::Changed {
            return Err(Error::invalid("could not unregister repository"));
        }
    } else {
        inspect(&layout.common_dir.join("config"), value)?;
        config::set_local(ctx, b"maintenance.auto", Some(b"false"))?;
        if ctx.repo.config.raw("maintenance.strategy").is_none() {
            config::set_local(ctx, b"maintenance.strategy", Some(b"incremental"))?;
        }
        // An explicit file is not necessarily among the loaded config sources.
        if !loaded.registered() {
            let request =
                Request::Pair { key: KEY, value: Some(value), matcher: Matcher::Any, all: false, append: true };
            if config::edit::apply(&path, request)? != Outcome::Changed {
                return Err(Error::invalid("could not register repository"));
            }
        }
    }
    Ok(ExitStatus::Success)
}
