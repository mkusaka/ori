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
        if self.mode & 0o100 != 0 { 0o100755 } else { 0o100644 }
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
// A reject replaces the leaf itself (including a dangling symlink). Never
// dereference it or relax the no-follow checks for its parent directories.
pub(super) fn reject_target(root: &Path, name: &[u8]) -> Result<Option<Identity>> {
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
    if inspect(&p, name.ends_with(b".rej"))? != expected {
        return Err(changed());
    }
    if expected.is_some() {
        fs::unlinkat(&p.dir, p.leaf, AtFlags::empty())
            .map_err(|e| Error::io("unlink patch target", p.leaf, e.into()))?;
    }
    if let Some((bytes, mode)) = result {
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mode = Mode::from_raw_mode(if mode & 0o100 != 0 { 0o777 } else { 0o666 });
        let mut file = File::from(
            fs::openat(&p.dir, p.leaf, flags, mode).map_err(|e| Error::io("create patch target", p.leaf, e.into()))?,
        );
        file.write_all(bytes).map_err(|e| Error::io("write patch target", p.leaf, e))?;
        let stat = fs::fstat(&file).map_err(|e| Error::io("stat patch target", p.leaf, e.into()))?;
        return Ok(Some(fori_work::FileStat::from(stat).stat));
    }
    Ok(None)
}
