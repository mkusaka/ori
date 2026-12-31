//! Registration edits configuration, never the scheduler.
use super::usage::Usage;
use crate::config::{self, LocalPair, Matcher, Outcome, Request};
use crate::{Context, ExitStatus};
use fori_core::{Error, Result};
use std::ffi::{OsStr, OsString};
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

    fn registered(&self) -> Result<bool> {
        // Git rejects the entire list if even one entry has no value.
        if self.missing_value {
            super::report(format_args!("error: missing value for 'maintenance.repo'"))?;
            return Ok(false);
        }
        Ok(self.found)
    }
}

fn inspect(path: &Path) -> Result<Option<Vec<u8>>> {
    match path.symlink_metadata() {
        Ok(m) if m.is_file() => (),
        Ok(_) => return Err(Error::unsupported("non-regular maintenance config")),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::io("stat config", path, e)),
    }
    let (bytes, _) = crate::bounded::Budget::new(16 << 20).regular_file(path)?;
    Ok(Some(bytes))
}

fn publish(path: &Path, prior: Option<&[u8]>, request: Request<'_>, timeout: i64) -> Result<()> {
    let result = match prior {
        Some(bytes) => crate::effects::config::apply_locked(path, request, timeout, path, None, Some(bytes))?,
        None => crate::effects::config::apply_absent(path, request, timeout)?,
    };
    if result != Outcome::Changed {
        return Err(Error::invalid("could not update maintenance configuration"));
    }
    Ok(())
}

pub(super) fn run(ctx: &mut Context<'_>, args: &[OsString], remove: bool) -> Result<ExitStatus> {
    let usage = if remove { Usage::Unregister } else { Usage::Register };
    let mut operand = false;
    let mut force = false;
    let mut file = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            b"--force" if remove => force = true,
            [b'-', b'f', rest @ ..] if remove && rest.iter().all(|&b| b == b'f') => force = true,
            b"--no-force" if remove => force = false,
            b"--no-config-file" => file = None,
            b"--config-file" => {
                let Some(path) = args.next() else {
                    let _ = super::report(format_args!("error: option `config-file' requires a value"));
                    return Ok(ExitStatus::Usage);
                };
                file = Some(path.as_os_str());
            }
            b"--" if args.len() == 0 => break,
            b"--" | b"--end-of-options" => return usage.error(),
            raw if let Some(path) = raw.strip_prefix(b"--config-file=") => file = Some(OsStr::from_bytes(path)),
            raw if raw == b"-" || !raw.starts_with(b"-") => operand = true,
            raw => return usage.unparsed(ctx, raw),
        }
    }
    // Registration, unlike run and is-needed, parses options past operands.
    if operand {
        return usage.error();
    }
    let layout = &ctx.repo.layout;
    let root = layout.worktree.as_ref().unwrap_or(&layout.git_dir);
    let canonical = root.canonicalize().map_err(|e| Error::io("resolve maintenance repository", root, e))?;
    let value = canonical.as_os_str().as_bytes();
    let local = layout.common_dir.join("config");
    let mut loaded = Registration::default();
    let mut auto = 0;
    for (source, key, v) in ctx.repo.config.entries() {
        loaded.observe(key, v, value);
        if key == b"maintenance.auto" && source.scope == fori_repo::Scope::Local && source.file.as_ref() == Some(&local)
        {
            auto += 1;
        }
    }
    if !remove && auto > 1 {
        return Err(Error::invalid("maintenance.auto has multiple values"));
    }
    // Registration checks the loaded list, even for an explicit target.
    // Unregistration with --config-file checks only that file.
    let mut registry = if remove || !loaded.registered()? {
        let path = match file {
            Some(name) => root.join(name),
            None => config::global_path(ctx)?,
        };
        let prior = inspect(&path)?;
        let mut target = Registration::default();
        if let Some(bytes) = &prior {
            fori_repo::parse(bytes, |key, v| {
                target.observe(key, v, value);
                Ok(())
            })?;
        }
        if remove {
            let registration = if file.is_some() { target } else { loaded };
            if !registration.registered()? {
                return if force {
                    Ok(ExitStatus::Success)
                } else {
                    Err(Error::invalid(format!("repository '{}' is not registered", canonical.display())))
                };
            }
            let request =
                Request::Pair { key: KEY, value: None, matcher: Matcher::Fixed(value), all: true, append: false };
            publish(&path, prior.as_deref(), request, 1000)?;
            return Ok(ExitStatus::Success);
        }
        Some((path, prior))
    } else {
        None
    };

    let mut pairs = vec![
        LocalPair::Single(b"maintenance.auto", Some(b"false")),
        if ctx.repo.config.raw("maintenance.strategy").is_none() {
            LocalPair::Single(b"maintenance.strategy", Some(b"incremental"))
        } else {
            LocalPair::Check(b"maintenance.strategy")
        },
        LocalPair::Check(KEY),
    ];
    // Compare directories only: a late symlink at the leaf is never an alias.
    let prior = if registry.as_ref().is_some_and(|(path, _)| {
        path == &local
            || (path.file_name() == local.file_name()
                && matches!((path.parent().and_then(|p| p.canonicalize().ok()), layout.common_dir.canonicalize()),
                (Some(a), Ok(b)) if a == b))
    }) {
        pairs.push(LocalPair::Append(KEY, value));
        registry.take().and_then(|(_, bytes)| bytes)
    } else {
        inspect(&local)?
    };
    let request = Request::Batch { path: &local, expected: &ctx.repo.config, pairs: &pairs, series: None };
    publish(&local, prior.as_deref(), request, ctx.repo.config.integer("core.configlocktimeout", 1000)?)?;
    if let Some((path, prior)) = registry {
        let request = Request::Pair { key: KEY, value: Some(value), matcher: Matcher::Any, all: false, append: true };
        if let Err(err) = publish(&path, prior.as_deref(), request, 1000) {
            return Err(Error::invalid(format!("local maintenance settings updated; registry update failed: {err}")));
        }
    }
    Ok(ExitStatus::Success)
}
