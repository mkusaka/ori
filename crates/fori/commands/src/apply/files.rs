use crate::work_path::Parent;
use fori_core::{Error, RepoPath, Result};
use rustix::{
    fs::{self, AtFlags, FileType, Mode, OFlags},
    io::Errno,
};
use std::{
    ffi::OsStr,
    fs::File,
    io::{Read, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
};

// Every lookup starts at the worktree and descends through opened
// directories. Never reopen a joined path after checking for symlinks.
fn parent<'a>(root: &Path, name: &'a [u8], create: bool) -> Result<Option<Parent<'a>>> {
    RepoPath::new(name)?;
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    let mut dir = fs::open(root, flags, Mode::empty()).map_err(|e| Error::io("open worktree", root, e.into()))?;
    let mut parts = name.split(|&b| b == b'/').map(OsStr::from_bytes);
    let leaf = parts.next_back().ok_or_else(|| Error::invalid("empty patch path"))?;
    for part in parts {
        let mut child = fs::openat(&dir, part, flags, Mode::empty());
        if matches!(child, Err(Errno::NOENT)) {
            if !create {
                return Ok(None);
            }
            match fs::mkdirat(&dir, part, Mode::from_raw_mode(0o777)) {
                Ok(()) | Err(Errno::EXIST) => (),
                Err(e) => return Err(Error::io("create directory", part, e.into())),
            }
            child = fs::openat(&dir, part, flags, Mode::empty());
        }
        dir = child.map_err(|e| Error::io("open patch directory", part, e.into()))?;
        // An earlier letter can remove a gitlink while leaving its checkout.
        match fs::statat(&dir, ".git", AtFlags::SYMLINK_NOFOLLOW) {
            Err(Errno::NOENT) => (),
            Ok(_) => return Err(Error::invalid("patch would enter a nested repository")),
            Err(e) => return Err(Error::io("inspect patch directory", part, e.into())),
        }
    }
    Ok(Some(Parent { dir, leaf }))
}
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Identity {
    dev: u64,
    ino: u64,
    size: i64,
    mode: u32,
    mtime: i64,
    nanos: i64,
    pub stat: fori_index::StatData,
}
impl Identity {
    // rustix stat widths differ between macOS and Linux.
    #[allow(clippy::unnecessary_cast)]
    fn from(s: fs::Stat) -> Self {
        Self {
            dev: s.st_dev as u64,
            ino: s.st_ino as u64,
            size: s.st_size,
            mode: s.st_mode as u32,
            mtime: s.st_mtime,
            nanos: s.st_mtime_nsec as i64,
            stat: fori_work::FileStat::from(s).stat,
        }
    }
    pub(super) fn mode(self) -> u32 {
        if self.mode & 0o170000 == 0o120000 {
            0o120000
        } else if self.mode & 0o100 != 0 {
            0o100755
        } else {
            0o100644
        }
    }
}
fn inspect(p: &Parent<'_>, allow_link: bool) -> Result<Option<Identity>> {
    match fs::statat(&p.dir, p.leaf, AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOENT) => Ok(None),
        Err(e) => Err(Error::io("stat patch target", p.leaf, e.into())),
        Ok(stat)
            if FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile
                || allow_link && FileType::from_raw_mode(stat.st_mode) == FileType::Symlink =>
        {
            Ok(Some(Identity::from(stat)))
        }
        Ok(_) => Err(Error::invalid("patch target is not a regular file")),
    }
}
pub(super) fn stat(root: &Path, name: &[u8]) -> Result<Option<Identity>> {
    let Some(p) = parent(root, name, false)? else { return Ok(None) };
    inspect(&p, false)
}
// Inspect the leaf itself (including a dangling symlink). Never dereference
// it or relax the no-follow checks for its parent directories.
pub(super) fn leaf(root: &Path, name: &[u8]) -> Result<Option<Identity>> {
    let Some(p) = parent(root, name, false)? else { return Ok(None) };
    inspect(&p, true)
}
pub(super) fn symlink(root: &Path, name: &[u8]) -> Result<bool> {
    let Some(p) = parent(root, name, false)? else { return Ok(false) };
    match fs::statat(&p.dir, p.leaf, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(s) => Ok(FileType::from_raw_mode(s.st_mode) == FileType::Symlink),
        Err(Errno::NOENT) => Ok(false),
        Err(e) => Err(Error::io("stat patch target", p.leaf, e.into())),
    }
}
pub(super) fn read(root: &Path, name: &[u8], expected: Identity) -> Result<Vec<u8>> {
    let Some(p) = parent(root, name, false)? else { return Err(changed()) };
    if expected.mode() == 0o120000 {
        let bytes = fs::readlinkat(&p.dir, p.leaf, Vec::new())
            .map_err(|e| Error::io("read patch symlink", p.leaf, e.into()))?
            .into_bytes();
        if inspect(&p, true)? != Some(expected) {
            return Err(changed());
        }
        return Ok(bytes);
    }
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let mut file = File::from(
        fs::openat(&p.dir, p.leaf, flags, Mode::empty())
            .map_err(|e| Error::io("open patch target", p.leaf, e.into()))?,
    );
    let verify = |file: &File| -> Result<()> {
        let s = fs::fstat(file).map_err(|e| Error::io("stat patch target", p.leaf, e.into()))?;
        if Identity::from(s) != expected {
            return Err(changed());
        }
        Ok(())
    };
    verify(&file)?;
    let mut data = Vec::new();
    file.read_to_end(&mut data).map_err(|e| Error::io("read patch target", p.leaf, e))?;
    verify(&file)?;
    Ok(data)
}
fn changed() -> Error {
    Error::invalid("patch target changed during application")
}
pub(super) fn write(
    root: &Path,
    name: &[u8],
    expected: Option<Identity>,
    result: Option<(&[u8], u32)>,
) -> Result<Option<fori_index::StatData>> {
    let Some(p) = parent(root, name, result.is_some())? else { return Err(changed()) };
    let link = expected.is_some_and(|id| id.mode() == 0o120000);
    use crate::work_path::guard::{self, Leaf};
    let leaf = guard::leaf(inspect(&p, link)?, expected, |observed, expected| observed == expected);
    if matches!(leaf, Leaf::AlreadyRemoved | Leaf::Changed) {
        return Err(changed());
    }
    let Some((bytes, mode)) = result else {
        if matches!(leaf, Leaf::Remove) {
            fs::unlinkat(&p.dir, p.leaf, AtFlags::empty())
                .map_err(|e| Error::io("unlink patch target", p.leaf, e.into()))?;
        }
        return Ok(None);
    };
    // A patch can carry unstaged context that exists nowhere else. Finish
    // the replacement in the pinned directory before retiring the preimage.
    let draft = format!(".fori-apply-{}", std::process::id());
    let leaf = OsStr::new(&draft);
    if leaf == p.leaf {
        return Err(changed());
    }
    let (stat, ready) = if mode == 0o120000 {
        fs::symlinkat(bytes, &p.dir, leaf).map_err(|e| Error::io("create patch symlink", p.leaf, e.into()))?;
        let stat = fs::statat(&p.dir, leaf, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|e| Error::io("stat patch symlink", p.leaf, e.into()))?;
        let target =
            fs::readlinkat(&p.dir, leaf, Vec::new()).map_err(|e| Error::io("read patch symlink", p.leaf, e.into()))?;
        if target.as_bytes() != bytes {
            return Err(changed());
        }
        (stat, Ok(()))
    } else {
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mode = Mode::from_raw_mode(if mode & 0o100 != 0 { 0o777 } else { 0o666 });
        let mut file = File::from(
            fs::openat(&p.dir, leaf, flags, mode).map_err(|e| Error::io("create patch target", p.leaf, e.into()))?,
        );
        let write = file.write_all(bytes).map_err(|e| Error::io("write patch target", p.leaf, e));
        let stat = fs::fstat(&file).map_err(|e| Error::io("stat patch target", p.leaf, e.into()))?;
        (stat, write.and(fori_core::close(file).map_err(|e| Error::io("close patch target", p.leaf, e))))
    };
    let written = Identity::from(stat);
    let ours = || {
        fs::statat(&p.dir, leaf, AtFlags::SYMLINK_NOFOLLOW)
            .is_ok_and(|s| s.st_nlink == 1 && Identity::from(s) == written)
    };
    let published = ready.and_then(|()| {
        let replace = guard::patch(inspect(&p, link)? == expected, ours, expected.is_some()).ok_or_else(changed)?;
        guard::publish(
            replace,
            || fs::renameat(&p.dir, leaf, &p.dir, p.leaf),
            || crate::effects::claim::move_new_at(&p.dir, leaf.as_ref(), &p.dir, p.leaf.as_ref()),
        )
        .map_err(|e| Error::io("publish patch target", p.leaf, e.into()))
    });
    if published.is_err() && ours() {
        let _ = fs::unlinkat(&p.dir, leaf, AtFlags::empty());
    }
    published?;
    // The rename changed the ctime; an index entry must carry the final one.
    let now = inspect(&p, mode == 0o120000)?.ok_or_else(changed)?;
    if (now.dev, now.ino) != (written.dev, written.ino) {
        return Err(changed());
    }
    Ok(Some(now.stat))
}

// A gitlink owns only the directory entry. Never open, replace or descend into its contents.
pub(super) fn gitlink(root: &Path, name: &[u8], add: bool, write: bool) -> Result<()> {
    let Some(p) = parent(root, name, add && write)? else { return Ok(()) };
    match fs::statat(&p.dir, p.leaf, AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOENT) if add && write => fs::mkdirat(&p.dir, p.leaf, Mode::from_raw_mode(0o777))
            .map_err(|e| Error::io("create gitlink directory", p.leaf, e.into())),
        Err(Errno::NOENT) => Ok(()),
        Err(e) => Err(Error::io("inspect gitlink", p.leaf, e.into())),
        Ok(stat) if FileType::from_raw_mode(stat.st_mode) == FileType::Directory => {
            if write && !add {
                match fs::unlinkat(&p.dir, p.leaf, AtFlags::REMOVEDIR) {
                    Ok(()) | Err(Errno::NOENT) => (),
                    Err(Errno::NOTEMPTY | Errno::EXIST) => {
                        eprintln!("warning: unable to rmdir '{}': Directory not empty", String::from_utf8_lossy(name));
                    }
                    Err(e) => return Err(Error::io("remove gitlink directory", p.leaf, e.into())),
                }
            }
            Ok(())
        }
        Ok(_) => Err(Error::invalid("gitlink path is not a directory")),
    }
}
// Check all contents before deleting any leaf. Never remove an untracked
// obstruction or follow a link which has replaced a directory.
pub(super) fn check_directory(
    root: &Path,
    name: &[u8],
    deleted: &std::collections::HashSet<&[u8]>,
    dirs: &std::collections::HashSet<&[u8]>,
) -> Result<()> {
    let mut todo = vec![name.to_vec()];
    while let Some(path) = todo.pop() {
        let Some(p) = parent(root, &path, false)? else { continue };
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let dir = match fs::openat(&p.dir, p.leaf, flags, Mode::empty()) {
            Err(Errno::NOENT) => continue,
            other => other.map_err(|e| Error::io("open patch directory", p.leaf, e.into()))?,
        };
        let fail = |e: Errno| Error::io("read patch directory", p.leaf, e.into());
        for entry in fs::Dir::read_from(&dir).map_err(fail)? {
            let entry = entry.map_err(fail)?;
            let leaf = entry.file_name().to_bytes();
            if matches!(leaf, b"." | b"..") {
                continue;
            }
            let child = [path.as_slice(), b"/", leaf].concat();
            if dirs.contains(child.as_slice()) {
                todo.push(child);
            } else if !deleted.contains(child.as_slice()) {
                return Err(Error::invalid("patch would overwrite directory contents"));
            }
        }
    }
    Ok(())
}

pub(super) fn prune_parents(root: &Path, mut name: &[u8], prefix: &[u8]) -> Result<()> {
    while let Some(slash) = name.iter().rposition(|&b| b == b'/') {
        name = name.split_at(slash).0;
        if prefix.strip_suffix(b"/") == Some(name) {
            break;
        }
        if let Some(p) = parent(root, name, false)?
            && fs::unlinkat(&p.dir, p.leaf, AtFlags::REMOVEDIR).is_err()
        {
            break;
        }
    }
    Ok(())
}
