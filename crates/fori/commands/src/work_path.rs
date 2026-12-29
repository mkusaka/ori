//! Destructive worktree commands must not follow an intermediate symlink,
//! even when a directory is replaced between scanning and execution.
use fori_core::{Error, RepoPath, Result};
use rustix::{
    fd::OwnedFd,
    fs::{self, AtFlags, Mode, OFlags},
    io::Errno,
};
use std::{ffi::OsStr, os::unix::ffi::OsStrExt, path::Path};

pub(super) struct Parent<'a> {
    pub dir: OwnedFd,
    pub leaf: &'a OsStr,
}

pub(super) fn parent<'a>(root: &Path, name: &'a [u8]) -> Result<Parent<'a>> {
    RepoPath::new(name)?;
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::DIRECTORY | OFlags::NOFOLLOW;
    let mut dir = fs::open(root, flags, Mode::empty()).map_err(|e| Error::io("open worktree", root, e.into()))?;
    let mut parts = name.split(|&b| b == b'/');
    let leaf = OsStr::from_bytes(parts.next_back().ok_or_else(|| Error::invalid("empty path"))?);
    for part in parts {
        let sub = OsStr::from_bytes(part);
        dir = fs::openat(&dir, sub, flags, Mode::empty()).map_err(|e| Error::io("open directory", sub, e.into()))?;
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
