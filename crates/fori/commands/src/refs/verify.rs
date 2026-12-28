use crate::{Context, ExitStatus};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_refs::{PackedRefs, RefName, Reftable, Target};
use fori_repo::RefStorage;
use std::{
    ffi::OsString,
    fs,
    io::{ErrorKind, Read},
    os::unix::ffi::OsStrExt,
    path::Path,
};

pub(super) fn run(ctx: &Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut verbose = false;
    for arg in args {
        match arg.as_bytes() {
            b"--verbose" => verbose = true,
            b"--no-verbose" => verbose = false,
            b"--strict" | b"--no-strict" => (),
            _ => return Ok(ExitStatus::Usage),
        }
    }
    if ctx.repo.config.entries().any(|(_, k, _)| k.starts_with(b"fsck.")) {
        return Err(Error::unsupported("configured fsck severity"));
    }
    let result = match ctx.repo.layout.format {
        Format::Sha1 => verify::<Sha1>(ctx, verbose),
        Format::Sha256 => verify::<Sha256>(ctx, verbose),
    };
    match result {
        Ok(()) => Ok(ExitStatus::Success),
        Err(e) => {
            eprintln!("error: {e}");
            Ok(ExitStatus::Negative)
        }
    }
}

pub(crate) fn verify<H: HashKind>(ctx: &Context<'_>, verbose: bool) -> Result<()> {
    let root = &ctx.repo.layout.common_dir;
    let mut stores = vec![root.clone()];
    let worktrees = root.join("worktrees");
    match fs::read_dir(&worktrees) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry.map_err(|e| Error::io("list worktrees", &worktrees, e))?;
                if entry.file_type().map_err(|e| Error::io("stat worktree", entry.path(), e))?.is_dir() {
                    stores.push(entry.path());
                }
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => (),
        Err(e) => return Err(Error::io("list worktrees", worktrees, e)),
    }
    for dir in &stores {
        if verbose {
            eprintln!("Checking references consistency");
        }
        match ctx.repo.layout.ref_storage {
            RefStorage::Reftable => Reftable::<H>::new(dir).verify(|name| {
                if verbose {
                    eprintln!("Checking table: {}", String::from_utf8_lossy(name));
                }
            })?,
            RefStorage::Files => {
                loose::<H>(dir, verbose)?;
                if dir != root {
                    continue;
                }
                let path = root.join("packed-refs");
                if verbose {
                    eprintln!("Checking packed-refs file {}", path.strip_prefix(&ctx.cwd).unwrap_or(&path).display());
                }
                let bytes = match fs::read(&path) {
                    Ok(bytes) => bytes,
                    Err(e) if e.kind() == ErrorKind::NotFound => continue,
                    Err(e) => return Err(Error::io("read", path, e)),
                };
                for record in PackedRefs::<H>::parse(&bytes)?.scan(b"") {
                    if record.id.is_null() {
                        return Err(Error::corrupt("null packed reference"));
                    }
                }
            }
        }
    }
    Ok(())
}

fn loose<H: HashKind>(root: &Path, verbose: bool) -> Result<()> {
    let mut pending = vec![root.to_owned(), root.join("refs")];
    while let Some(dir) = pending.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(Error::io("list refs", dir, e)),
        };
        for entry in entries {
            let entry = entry.map_err(|e| Error::io("list refs", &dir, e))?;
            let path = entry.path();
            let name = path.strip_prefix(root).map_err(|_| Error::invalid("reference path"))?.as_os_str().as_bytes();
            if dir == root && !RefName::new(name).is_ok_and(RefName::is_root) {
                continue;
            }
            if name.ends_with(b".lock") {
                continue;
            }
            let kind = entry.file_type().map_err(|e| Error::io("stat ref", &path, e))?;
            if kind.is_dir() {
                pending.push(path);
                continue;
            }
            if verbose {
                eprintln!("Checking {}", String::from_utf8_lossy(name));
            }
            RefName::new(name)?;
            if kind.is_symlink() {
                let dest = fs::read_link(&path).map_err(|e| Error::io("read ref link", &path, e))?;
                RefName::qualified(dest.as_os_str().as_bytes())?;
            } else if kind.is_file() {
                check::<H>(name, &path)?;
            } else {
                return Err(Error::corrupt("invalid loose reference type"));
            }
        }
    }
    Ok(())
}

fn check<H: HashKind>(name: &[u8], path: &Path) -> Result<()> {
    let mut raw = Vec::new();
    fs::File::open(path)
        .and_then(|f| f.take(65537).read_to_end(&mut raw))
        .map_err(|e| Error::io("read ref", path, e))?;
    let label = String::from_utf8_lossy(name);
    if raw.len() > 65536 {
        return Err(Error::corrupt("oversized reference"));
    }
    let target = fori_refs::parse_loose::<H>(&raw).map_err(|_| {
        Error::invalid(format!("{label}: badRefContent: {}", String::from_utf8_lossy(raw.trim_ascii_end())))
    })?;
    if !raw.ends_with(b"\n") {
        eprintln!("warning: {label}: refMissingNewline: misses LF at the end");
    }
    match target {
        Target::Direct(id, _) if id.is_null() => {
            Err(Error::invalid(format!("{label}: badRefOid: points to invalid object ID '{id}'")))
        }
        Target::Symbolic(dest) if name == b"HEAD" && !dest.starts_with(b"refs/heads/") => Err(Error::invalid(format!(
            "{label}: badHeadTarget: HEAD points to non-branch '{}'",
            String::from_utf8_lossy(&dest)
        ))),
        Target::Symbolic(dest)
            if !dest.starts_with(b"refs/") && !dest.starts_with(b"worktrees/") && !RefName::new(&dest)?.is_root() =>
        {
            Err(Error::invalid(format!(
                "{label}: badReferentName: points to invalid refname '{}'",
                String::from_utf8_lossy(&dest)
            )))
        }
        _ => Ok(()),
    }
}
