//! Manifest-only edits never stage the edited file. A URL change also
//! synchronizes the superproject registration when the module is active.
use super::mapping;
use crate::{
    Context, ExitStatus,
    config::{self, Matcher, Outcome, Request},
    output_error,
};
use fori_core::{Error, FileMode, Lock, Result};
use std::{ffi::OsString, io::Write, os::unix::ffi::OsStrExt};

pub(super) fn run(ctx: &mut Context<'_>, args: &[OsString], url: bool, mut quiet: bool) -> Result<ExitStatus> {
    let mut args = args.iter();
    let mut flags = true;
    let mut default = false;
    let mut branch = None;
    let mut values = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            b"--" if flags => flags = false,
            b"-q" | b"--quiet" if flags => quiet = true,
            b"-d" | b"--default" if flags && !url => default = true,
            b"-b" | b"--branch" if flags && !url => {
                let Some(value) = args.next() else { return Ok(ExitStatus::Usage) };
                branch = Some(value.as_bytes());
            }
            arg if flags && !url && arg.starts_with(b"--branch=") => branch = arg.strip_prefix(b"--branch="),
            arg if flags && arg.starts_with(b"-") => return Err(Error::unsupported("submodule edit option")),
            arg => values.push(arg),
        }
    }
    let (path, value) = match (url, values.as_slice()) {
        (true, [path, new]) => (*path, Some(*new)),
        (false, [path]) if default != branch.is_some() => (*path, branch),
        (false, [_]) => return Err(Error::invalid("specify either --branch or --default")),
        _ => return Ok(ExitStatus::Usage),
    };
    if !ctx.repo.layout.prefix.is_empty() {
        return Err(Error::unsupported("submodule edit from subdirectory"));
    }
    let root = ctx.root()?;
    let dir = mapping::directory(root, path)?;
    let file = root.join(".gitmodules");
    let (bytes, permissions) = mapping::contents(root)?.ok_or_else(|| Error::invalid("missing .gitmodules"))?;
    let manifest = mapping::parse(&bytes)?;
    let modules = mapping::by_path(&manifest)?;
    let module = modules.get(path).ok_or_else(|| {
        Error::invalid(format!(
            "no submodule mapping found in .gitmodules for path '{}'",
            String::from_utf8_lossy(path)
        ))
    })?;
    let name = std::str::from_utf8(module.name).map_err(|_| Error::unsupported("non-UTF-8 module name"))?;
    let key = format!("submodule.{name}.{}", if url { "url" } else { "branch" });
    let sync =
        url && ctx.repo.config.boolean(&format!("submodule.{name}.active"), ctx.repo.config.raw(&key).is_some())?;
    if url && ctx.repo.config.raw("submodule.active").is_some() {
        return Err(Error::unsupported("active submodule pathspec"));
    }
    let resolved = if sync { value.map(|raw| super::url::resolve(ctx, raw)).transpose()? } else { None };
    if sync {
        match dir.join(".git").symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            _ => return Err(Error::unsupported("populated submodule URL synchronization")),
        }
        let local = ctx.repo.layout.common_dir.join("config");
        if !local.symlink_metadata().is_ok_and(|m| m.is_file()) {
            return Err(Error::invalid("expected regular repository config"));
        }
    }
    let mut updated = Vec::new();
    let req = Request::Pair { key: key.as_bytes(), value, matcher: Matcher::Any, all: false, append: false };
    if config::edit::rewrite(&bytes, req, &mut updated)? != Outcome::Changed {
        return Ok(ExitStatus::Failure);
    }
    mapping::by_path(&mapping::parse(&updated)?)?;
    let mut lock = match Lock::take(&file, FileMode::Normal) {
        Ok(lock) => lock,
        Err(e) if matches!(e.reason(), fori_core::Reason::Locked(_)) => {
            let _ = writeln!(
                std::io::stderr(),
                "error: could not lock config file .gitmodules: File exists\nwarning: Could not update .gitmodules entry {key}"
            );
            return Ok(ExitStatus::Failure);
        }
        Err(e) => return Err(e),
    };
    if mapping::contents(root)?.is_none_or(|(now, mode)| now != bytes || mode != permissions) {
        return Err(Error::invalid(".gitmodules changed during edit"));
    }
    lock.file().set_permissions(permissions).map_err(|e| Error::io("chmod", &file, e))?;
    lock.write_all(&updated).map_err(|e| Error::io("write", &file, e))?;
    lock.commit()?;
    if sync {
        if !quiet {
            writeln!(ctx.out, "Synchronizing submodule url for '{}'", String::from_utf8_lossy(path))
                .map_err(output_error)?;
        }
        config::set_local(ctx, key.as_bytes(), resolved.as_deref())
            .map_err(|e| Error::invalid(format!(".gitmodules updated, failed to register URL: {e}")))?;
    }
    Ok(ExitStatus::Success)
}
