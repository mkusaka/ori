//! Destructive worktree commands must not follow an intermediate symlink,
//! even when a directory is replaced between scanning and execution.
use fori_core::{Error, RepoPath, Result};
use rustix::{
    fd::OwnedFd,
    fs::{self, AtFlags, Mode, OFlags},
    io::Errno,
};
use std::{ffi::OsStr, os::unix::ffi::OsStrExt, path::Path};

pub(super) fn unmatched(arg: &OsStr) -> Result<()> {
    use std::io::Write;
    let mut err = std::io::stderr().lock();
    for bytes in [b"error: pathspec '".as_slice(), arg.as_bytes(), b"' did not match any file(s) known to git\n"] {
        err.write_all(bytes).map_err(crate::output_error)?;
    }
    Ok(())
}

pub(super) struct Parent<'a> {
    pub dir: OwnedFd,
    pub leaf: &'a OsStr,
}

pub(super) fn parent<'a>(root: &Path, name: &'a [u8]) -> Result<Parent<'a>> {
    open_parent(root, name, Parents::Existing)
}

pub(super) fn destination<'a>(root: &Path, name: &'a [u8], source: &[u8]) -> Result<Parent<'a>> {
    open_parent(root, name, Parents::Destination(source))
}

/// Only during publication: moving a dirty file outside the cone may
/// require materializing a previously skipped directory.
pub(super) fn materialize_parent<'a>(root: &Path, name: &'a [u8]) -> Result<Parent<'a>> {
    open_parent(root, name, Parents::Create)
}

enum Parents<'a> {
    Existing,
    Destination(&'a [u8]),
    Create,
}

fn open_parent<'a>(root: &Path, name: &'a [u8], parents: Parents<'_>) -> Result<Parent<'a>> {
    RepoPath::new(name)?;
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::DIRECTORY | OFlags::NOFOLLOW;
    let mut dir = fs::open(root, flags, Mode::empty()).map_err(|e| Error::io("open worktree", root, e.into()))?;
    let mut parts = name.split(|&b| b == b'/');
    let leaf = OsStr::from_bytes(parts.next_back().ok_or_else(|| Error::invalid("empty path"))?);
    for part in parts {
        let sub = OsStr::from_bytes(part);
        let mut opened = fs::openat(&dir, sub, flags, Mode::empty());
        if matches!(parents, Parents::Create) && matches!(opened, Err(Errno::NOENT)) {
            match fs::mkdirat(&dir, sub, Mode::from_raw_mode(0o777)) {
                Ok(()) | Err(Errno::EXIST) => opened = fs::openat(&dir, sub, flags, Mode::empty()),
                Err(e) => return Err(Error::io("create directory", sub, e.into())),
            }
        }
        dir = opened.map_err(|e| {
            if let Parents::Destination(source) = parents
                && matches!(e, Errno::NOENT | Errno::NOTDIR | Errno::LOOP)
            {
                // O_NOFOLLOW on a symlink can produce either ELOOP or ENOTDIR.
                // Inspect the failed component only for the diagnostic.
                let kind =
                    fs::statat(&dir, sub, AtFlags::SYMLINK_NOFOLLOW).map(|s| fs::FileType::from_raw_mode(s.st_mode));
                let reason = match kind {
                    Ok(fs::FileType::Symlink) => "destination is beyond a symbolic link",
                    Ok(_) => "destination is not a directory",
                    Err(_) => "destination directory does not exist",
                };
                return Error::invalid(format!(
                    "{reason}, source={}, destination={}",
                    String::from_utf8_lossy(source),
                    String::from_utf8_lossy(name)
                ));
            }
            Error::io("open directory", sub, e.into())
        })?;
    }
    Ok(Parent { dir, leaf })
}

pub(super) fn remove(root: &Path, name: &[u8], expected: fori_work::FileStat, keep: &[u8]) -> Result<()> {
    let Parent { dir, leaf } = parent(root, name)?;
    let now = match fs::statat(&dir, leaf, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => fori_work::FileStat::from(stat),
        Err(Errno::NOENT) => return Ok(()),
        Err(e) => return Err(Error::io("stat", leaf, e.into())),
    };
    if now.mode != expected.mode || now.stat != expected.stat {
        return Err(Error::invalid("file changed before removal"));
    }
    fs::unlinkat(&dir, leaf, AtFlags::empty()).map_err(|e| Error::io("remove", leaf, e.into()))?;
    // Only empty ancestors can be pruned. Do not cross the worktree root.
    let mut path = name;
    while let Some(i) = path.iter().rposition(|&b| b == b'/') {
        path = path.get(..i).ok_or_else(|| Error::invalid("path"))?;
        if keep.strip_prefix(path).is_some_and(|tail| tail.is_empty() || tail.starts_with(b"/")) {
            break;
        }
        let Ok(p) = parent(root, path) else { break };
        if fs::unlinkat(&p.dir, p.leaf, AtFlags::REMOVEDIR).is_err() {
            break;
        }
    }
    Ok(())
}
