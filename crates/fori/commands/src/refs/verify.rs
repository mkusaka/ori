mod packed;

use crate::{Context, ExitStatus};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use fori_refs::{RefName, Reftable};
use fori_repo::RefStorage;
use std::{
    borrow::Cow,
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
    super::default_config(ctx)?;
    let mut severity = Severity::Error;
    for (_, key, value) in ctx.repo.config.entries().filter(|(_, k, _)| k.starts_with(b"fsck.")) {
        if key != b"fsck.badrefname" {
            return Err(Error::unsupported("configured fsck severity"));
        }
        severity = match value {
            Some(v) if v.eq_ignore_ascii_case(b"warn") => Severity::Warn,
            Some(v) if v.eq_ignore_ascii_case(b"ignore") => Severity::Ignore,
            Some(v) if v.eq_ignore_ascii_case(b"error") => Severity::Error,
            _ => return Err(Error::invalid("invalid fsck.badRefName severity")),
        };
    }
    let result = match ctx.repo.layout.format {
        Format::Sha1 => verify_with::<Sha1>(ctx, verbose, severity),
        Format::Sha256 => verify_with::<Sha256>(ctx, verbose, severity),
    };
    match result {
        Ok(()) => Ok(ExitStatus::Success),
        Err(e) => {
            eprintln!("error: {e}");
            Ok(ExitStatus::Negative)
        }
    }
}

// Keep the final error for the caller (fsck, maintenance or refs verify),
// but report every finding in order without accumulating an unbounded list.
enum Severity {
    Error,
    Warn,
    Ignore,
}

struct Report {
    pending: Option<String>,
    bad_name: Severity,
}
impl Report {
    fn bad_name(&mut self, message: String) {
        match self.bad_name {
            Severity::Error => self.error(message),
            Severity::Warn => self.warn(&message),
            Severity::Ignore => (),
        }
    }
    fn flush(&mut self) {
        if let Some(message) = self.pending.take() {
            eprintln!("error: {message}");
        }
    }
    fn error(&mut self, message: String) {
        self.flush();
        self.pending = Some(message);
    }
    fn warn(&mut self, message: &str) {
        eprintln!("warning: {message}");
    }
}
fn text(bytes: &[u8]) -> Cow<'_, str> {
    String::from_utf8_lossy(bytes)
}

fn table_name(raw: &[u8]) -> bool {
    let Ok(name) = std::str::from_utf8(raw) else { return false };
    let Some(base) = name.strip_suffix(".ref").or_else(|| name.strip_suffix(".log")) else { return false };
    let mut parts = base.split('-');
    (0..3).all(|_| {
        parts.next().is_some_and(|s| {
            let digits = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).unwrap_or(s);
            u64::from_str_radix(digits, 16).is_ok()
        })
    }) && parts.next().is_none()
}

pub(crate) fn verify<H: HashKind>(ctx: &Context<'_>, verbose: bool) -> Result<()> {
    // Maintenance must not inherit a diagnostic override from `refs verify`.
    crate::fsck::retry_root_scan(&ctx.repo.layout, || verify_with::<H>(ctx, verbose, Severity::Error))
}

fn verify_with<H: HashKind>(ctx: &Context<'_>, verbose: bool, bad_name: Severity) -> Result<()> {
    let (_, root) = ctx.repo.layout.ref_dirs();
    let mut stores = vec![root.to_owned()];
    // Registrations belong to the repository, even when references live elsewhere.
    let worktrees = ctx.repo.layout.common_dir.join("worktrees");
    match fs::read_dir(&worktrees) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry.map_err(|e| Error::io("list worktrees", &worktrees, e))?;
                if entry.file_type().map_err(|e| Error::io("stat worktree", entry.path(), e))?.is_dir() {
                    stores.push(root.join("worktrees").join(entry.file_name()));
                }
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => (),
        Err(e) => return Err(Error::io("list worktrees", worktrees, e)),
    }
    stores.sort();
    let mut report = Report { pending: None, bad_name };
    for dir in &stores {
        if verbose {
            eprintln!("Checking references consistency");
        }
        match ctx.repo.layout.ref_storage {
            RefStorage::Reftable => Reftable::<H>::new(dir)
                .verify(dir.strip_prefix(root).unwrap_or(dir), |name| {
                    if verbose {
                        eprintln!("Checking table: {}", text(name));
                    }
                    if !table_name(name) {
                        report.warn(&format!("{}: badReftableTableName: invalid reftable table name", text(name)));
                    }
                })
                .map_err(|e| {
                    if dir != root
                        && matches!(e.reason(), fori_core::Reason::Io { .. })
                        && let Some(id) = dir.file_name()
                    {
                        let admin = worktrees.join(id);
                        let lock = admin.join("locked");
                        if !dir.join("reftable/tables.list").exists()
                            && lock.symlink_metadata().is_ok_and(|m| m.is_file())
                            && let Ok(Some(reason)) = crate::worktree::read(&lock)
                            && (reason == b"initializing" || (reason.is_empty() && !admin.join("gitdir").exists()))
                        {
                            return Error::invalid(format!(
                                "worktree '{}' is initializing; retry after worktree add finishes",
                                id.to_string_lossy()
                            ));
                        }
                        return Error::invalid(format!(
                            "reftable stack for worktree '{}' is broken",
                            id.to_string_lossy()
                        ));
                    }
                    e
                })?,
            RefStorage::Files => {
                loose::<H>(root, dir, verbose, &mut report)?;
                if dir != root {
                    continue;
                }
                let path = root.join("packed-refs");
                if verbose {
                    eprintln!("Checking packed-refs file {}", path.strip_prefix(&ctx.cwd).unwrap_or(&path).display());
                }
                packed::check::<H>(&path, &mut report)?;
            }
        }
    }
    if let Some(error) = report.pending {
        return Err(Error::invalid(error));
    }
    Ok(())
}

fn loose<H: HashKind>(common: &Path, root: &Path, verbose: bool, report: &mut Report) -> Result<()> {
    let mut pending = vec![root.to_owned(), root.join("refs")];
    let mut raw = Vec::new();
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
            let kind = entry.file_type().map_err(|e| Error::io("stat ref", &path, e))?;
            if kind.is_dir() {
                pending.push(path);
                continue;
            }
            if name.ends_with(b".lock") && !entry.file_name().as_bytes().starts_with(b".") {
                continue;
            }
            let label = text(path.strip_prefix(common).unwrap_or(&path).as_os_str().as_bytes());
            if verbose {
                eprintln!("Checking {label}");
            }
            if RefName::new(name).is_err() {
                report.bad_name(format!("{label}: badRefName: invalid refname format"));
            }
            if kind.is_symlink() {
                report.warn(&format!("{label}: symlinkRef: use deprecated symbolic link for symref"));
                let dest = fs::read_link(&path).map_err(|e| Error::io("read ref link", &path, e))?;
                let dest = dir.join(dest);
                let mut normalized = std::path::PathBuf::new();
                for component in dest.components() {
                    if component == std::path::Component::ParentDir {
                        normalized.pop();
                    } else {
                        normalized.push(component);
                    }
                }
                let relative = normalized.strip_prefix(common).unwrap_or(&normalized);
                symbolic(report, &label, name, relative.as_os_str().as_bytes());
            } else if kind.is_file() {
                check::<H>(report, &label, name, &path, &mut raw)?;
            } else {
                report.error(format!("{label}: badRefFiletype: not a regular file or symlink"));
            }
        }
    }
    Ok(())
}

fn symbolic(report: &mut Report, label: &str, name: &[u8], dest: &[u8]) {
    if name == b"HEAD" && !dest.starts_with(b"refs/heads/") {
        report.error(format!("{label}: badHeadTarget: HEAD points to non-branch '{}'", text(dest)));
    } else if RefName::new(dest).is_ok_and(RefName::is_root) {
        // Root ref targets need no namespace prefix.
    } else if RefName::qualified(dest).is_err() {
        report.error(format!("{label}: badReferentName: points to invalid refname '{}'", text(dest)));
    } else if !dest.starts_with(b"refs/") && !dest.starts_with(b"worktrees/") {
        report.warn(&format!("{label}: symrefTargetIsNotARef: points to non-ref target '{}'", text(dest)));
    }
}

fn check<H: HashKind>(report: &mut Report, label: &str, name: &[u8], path: &Path, raw: &mut Vec<u8>) -> Result<()> {
    raw.clear();
    match fs::File::open(path).and_then(|f| f.take(65537).read_to_end(raw)) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(Error::io("read ref", path, e)),
        Ok(_) => (),
    }
    if raw.len() > 65536 {
        return Err(Error::corrupt("oversized reference"));
    }
    let missing = || format!("{label}: refMissingNewline: misses LF at the end");
    if let Some(rest) = raw.strip_prefix(b"ref:") {
        let dest = rest.trim_ascii_start();
        let trimmed = dest.trim_ascii_end();
        if !dest.ends_with(b"\n") {
            report.warn(&missing());
        }
        if dest.len().saturating_sub(trimmed.len()) > 1 {
            report.warn(&format!("{label}: trailingRefContent: has trailing whitespaces or newlines"));
        }
        symbolic(report, label, name, trimmed);
    } else if let Some((hex, tail)) = raw.split_at_checked(H::LEN * 2)
        && let Some(id) = Id::<H>::from_hex(hex)
        && tail.first().is_none_or(u8::is_ascii_whitespace)
    {
        if tail.is_empty() {
            report.warn(&missing());
        } else if tail != b"\n" {
            report.warn(&format!("{label}: trailingRefContent: has trailing garbage: '{}'", text(tail)));
        } else if id.is_null() {
            report.error(format!("{label}: badRefOid: points to invalid object ID '{id}'"));
        }
    } else {
        report.error(format!("{label}: badRefContent: {}", text(raw.trim_ascii_end())));
    }
    Ok(())
}
