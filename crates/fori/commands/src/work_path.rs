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
    let split = name.iter().rposition(|&b| b == b'/');
    // One call for the whole parent, unless a link is in it or the path of the root.
    if let Some(split) = split
        && let Some(prefix) = name.get(..split)
        && let Some(leaf) = name.get(split + 1..)
        && let Some(Ok(dir)) =
            fori_work::open_beneath(fs::CWD, root.join(OsStr::from_bytes(prefix)).as_os_str().as_bytes())
    {
        return Ok(Parent { dir, leaf: OsStr::from_bytes(leaf) });
    }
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

/// The parent of the last file removed, kept for the files next to it. Each
/// file is still compared right before it is unlinked.
#[derive(Default)]
pub(super) struct Siblings(Option<(Vec<u8>, OwnedFd)>);

impl Siblings {
    pub(super) fn parent<'a>(&mut self, root: &Path, name: &'a [u8]) -> Result<(&OwnedFd, &'a OsStr)> {
        let (prefix, leaf) = match name.iter().rposition(|&b| b == b'/') {
            Some(i) => (name.get(..i), name.get(i + 1..)),
            None => (Some(b"".as_slice()), Some(name)),
        };
        let (Some(prefix), Some(leaf)) = (prefix, leaf) else { return Err(Error::invalid("path")) };
        let dir = match self.0.take() {
            Some((held, dir)) if held == prefix => dir,
            _ => parent(root, name)?.dir,
        };
        let held = self.0.insert((prefix.to_vec(), dir));
        Ok((&held.1, OsStr::from_bytes(leaf)))
    }

    /// Removes a file that is still as `expected`, then the directories it leaves
    /// empty, but none that holds `keep` or `later`.
    pub(super) fn remove(
        &mut self,
        root: &Path,
        name: &[u8],
        expected: fori_work::FileStat,
        keep: &[u8],
        later: &[u8],
    ) -> Result<()> {
        let (dir, leaf) = self.parent(root, name)?;
        let now = match fs::statat(dir, leaf, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) => fori_work::FileStat::from(stat),
            Err(Errno::NOENT) => return Ok(()),
            Err(e) => return Err(Error::io("stat", leaf, e.into())),
        };
        if now.mode != expected.mode || now.stat != expected.stat {
            return Err(Error::invalid("file changed before removal"));
        }
        fs::unlinkat(dir, leaf, AtFlags::empty()).map_err(|e| Error::io("remove", leaf, e.into()))?;
        // Only empty ancestors can be pruned. Do not cross the worktree root.
        let mut path = name;
        while let Some(i) = path.iter().rposition(|&b| b == b'/') {
            path = path.get(..i).ok_or_else(|| Error::invalid("path"))?;
            let holds =
                |held: &[u8]| held.strip_prefix(path).is_some_and(|tail| tail.is_empty() || tail.starts_with(b"/"));
            if holds(keep) || holds(later) {
                break;
            }
            let Ok(p) = parent(root, path) else { break };
            if fs::unlinkat(&p.dir, p.leaf, AtFlags::REMOVEDIR).is_err() {
                break;
            }
            self.0 = None;
        }
        Ok(())
    }
}
