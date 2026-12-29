//! Every embedded repository is guarded before the first relocation.
use crate::{output_error, rev_parse, submodule::sync};
use fori_core::{Error, FileMode, Lock, Result, TempFile};
use std::{
    fs,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::PathBuf,
};

pub(crate) struct Prepared {
    source: PathBuf,
    target: PathBuf,
    config: Vec<u8>,
    replacement: Vec<u8>,
    display: Vec<u8>,
    gitfile: TempFile,
    guard: Lock,
}

// A dropped lock silently ignores an unlink failure. Never move that stale
// lock into the retained repository or report success with it still held.
pub(super) fn release(lock: Lock) -> Result<()> {
    let lock = lock.close()?;
    fs::remove_file(lock.path()).map_err(|e| Error::io("release lock", lock.path(), e))?;
    lock.parent_removed();
    Ok(())
}

impl Prepared {
    pub(crate) fn prepare(
        source: PathBuf,
        target: PathBuf,
        config: Vec<u8>,
        replacement: Vec<u8>,
        display: Vec<u8>,
    ) -> Result<Self> {
        let file = source.join("config");
        let guard = Lock::take(&file, FileMode::Private)?;
        if sync::read(&file)?.0 != config {
            return Err(Error::invalid("submodule config changed before migration"));
        }
        let dir = source.parent().ok_or_else(|| Error::invalid("missing submodule parent"))?;
        let mut gitfile = TempFile::new(dir, FileMode::Normal)?;
        gitfile
            .write_all(b"gitdir: ")
            .and_then(|()| gitfile.write_all(&rev_parse::relative(dir, &target)))
            .and_then(|()| gitfile.write_all(b"\n"))
            .map_err(|e| Error::io("write", &source, e))?;
        Ok(Self { source, target, config, replacement, display, gitfile, guard })
    }

    pub(crate) fn publish(self) -> Result<()> {
        let Self { gitfile, guard, .. } = self;
        let parent = self.target.parent().ok_or_else(|| Error::invalid("missing modules parent"))?;
        fs::create_dir_all(parent).map_err(|e| Error::io("create", parent, e))?;
        let mut stderr = io::stderr().lock();
        for part in [
            b"Migrating git directory of '".as_slice(),
            &self.display,
            b"' from\n'",
            self.source.as_os_str().as_bytes(),
            b"' to\n'",
            self.target.as_os_str().as_bytes(),
            b"'\n",
        ] {
            stderr.write_all(part).map_err(output_error)?;
        }
        // The source lock owns a path inside the directory being moved.
        release(guard)?;
        super::claim::move_new(&self.source, &self.target)
            .map_err(|e| Error::io("relocate", &self.source, e.into()))?;
        gitfile.persist_new(&self.source)?;
        let file = self.target.join("config");
        let mut lock = Lock::take(&file, FileMode::Private)?;
        let (bytes, mode) = sync::read(&file)?;
        if bytes != self.config {
            return Err(Error::invalid("submodule config changed during migration"));
        }
        lock.write_all(&self.replacement).map_err(|e| Error::io("write", &file, e))?;
        lock.file().set_permissions(mode).map_err(|e| Error::io("chmod", &file, e))?;
        lock.commit()
    }
}
