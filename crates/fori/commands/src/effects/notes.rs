//! Hold the common merge lock across publication of the files and both refs.
use crate::Context;
use fori_core::{Error, FileMode, HashKind, Id, Lock, Result};
use rustix::fs::{self, AtFlags, Mode, OFlags};
use std::{fs::File, io::Write, path::Path};
pub(crate) const DIRECTORY: &str = "NOTES_MERGE_WORKTREE";
pub(crate) fn directory(path: &Path) -> Result<File> {
    fs::open(path, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW, Mode::empty())
        .map(File::from)
        .map_err(|e| Error::io("open notes worktree", path, e.into()))
}

pub(crate) struct NotesMerge {
    _lock: Lock,
}
impl NotesMerge {
    pub(crate) fn take(ctx: &Context<'_>) -> Result<Self> {
        let lock = Lock::take(&ctx.repo.layout.common_dir.join("NOTES_MERGE"), FileMode::Normal)?;
        Ok(Self { _lock: lock })
    }
    pub(crate) fn publish<H: HashKind>(&self, path: &Path, files: Vec<(Id<H>, Vec<u8>)>) -> Result<File> {
        match std::fs::create_dir(path) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(Error::io("create notes worktree", path, e)),
        }
        let dir = directory(path)?;
        for (key, data) in files {
            let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW;
            let file = fs::openat(&dir, key.hex().as_bytes(), flags, Mode::from_raw_mode(0o666))
                .map_err(|e| Error::io("create note", path, e.into()))?;
            File::from(file).write_all(&data).map_err(|e| Error::io("write note", path, e))?;
        }
        Ok(dir)
    }
    pub(crate) fn clear(&self, dir: &File, path: &Path, files: Vec<Vec<u8>>) -> Result<()> {
        for file in files {
            fs::unlinkat(dir, file.as_slice(), AtFlags::empty())
                .map_err(|e| Error::io("remove note", path, e.into()))?;
        }
        Ok(())
    }
}
