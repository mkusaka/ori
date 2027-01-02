//! Closed transaction files keep their identities, not one descriptor per object.
use super::fanout_dir;
use fori_core::{Error, HashKind, Id, Result, TempFile};
use rustix::fs::{AtFlags, FileType, Stat, fstat, statat, unlinkat};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

pub(super) struct Directory {
    pub path: PathBuf,
    pub file: File,
}

impl Directory {
    pub(super) fn pin(path: PathBuf) -> Result<Arc<Self>> {
        let file = fanout_dir(&path).map_err(|e| Error::io("open temporary object directory", &path, e))?;
        Ok(Arc::new(Self { path, file }))
    }

    pub(super) fn check(&self) -> io::Result<()> {
        let live = self.file.metadata()?;
        let named = self.path.symlink_metadata()?;
        if !named.is_dir() || (named.dev(), named.ino()) != (live.dev(), live.ino()) {
            return Err(io::Error::other("temporary object directory was replaced"));
        }
        Ok(())
    }
}

#[derive(PartialEq, Eq)]
struct Identity {
    device: u64,
    inode: u64,
    size: i64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl From<Stat> for Identity {
    fn from(st: Stat) -> Self {
        Self {
            device: st.st_dev as _,
            inode: st.st_ino as _,
            size: st.st_size as _,
            modified: (st.st_mtime as _, st.st_mtime_nsec as _),
            changed: (st.st_ctime as _, st.st_ctime_nsec as _),
        }
    }
}

pub(super) enum Access {
    Publish,
    Cleanup,
}

pub(super) struct Staged {
    pub dir: Arc<Directory>,
    pub path: PathBuf,
    original: Identity,
    moved: AtomicBool,
}

impl Staged {
    pub(super) fn close(dir: &Arc<Directory>, temp: TempFile) -> Result<Self> {
        let original = fstat(temp.file()).map_err(|e| Error::io("stat", temp.path(), e.into()))?.into();
        Ok(Self { dir: dir.clone(), path: temp.into_closed_path()?, original, moved: AtomicBool::new(false) })
    }

    pub(super) fn name(&self) -> io::Result<&OsStr> {
        self.path.file_name().ok_or_else(|| io::Error::other("missing temporary object name"))
    }

    pub(super) fn check<H: HashKind>(&self, id: &Id<H>, access: Access) -> io::Result<()> {
        let stat = || statat(&self.dir.file, self.name()?, AtFlags::SYMLINK_NOFOLLOW).map_err(io::Error::from);
        let st = stat()?;
        if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
            return Err(io::Error::other("not a regular temporary object"));
        }
        let linked = matches!(access, Access::Cleanup) && st.st_nlink > 1;
        let current = Identity::from(st);
        if (current.device, current.inode, current.size)
            != (self.original.device, self.original.inode, self.original.size)
        {
            return Err(io::Error::other("temporary object was replaced"));
        }
        // Publication changes ctime. Freshening the published link changes mtime too.
        if current.modified != self.original.modified || !linked && current.changed != self.original.changed {
            let file = super::loose_file(&self.dir.file, self.name()?)?;
            crate::loose::decode(io::BufReader::new(file), &self.path, id, Some(&mut io::sink()))
                .map_err(io::Error::other)?;
            if current != Identity::from(stat()?) {
                return Err(io::Error::other("temporary object changed during verification"));
            }
        }
        Ok(())
    }

    pub(super) fn mark_moved(&self) {
        self.moved.store(true, Ordering::Relaxed);
    }

    pub(super) fn moved(&self) -> bool {
        self.moved.load(Ordering::Relaxed)
    }

    pub(super) fn remove<H: HashKind>(&self, id: &Id<H>) -> io::Result<()> {
        if self.moved() {
            return Ok(());
        }
        self.check(id, Access::Cleanup)?;
        unlinkat(&self.dir.file, self.name()?, AtFlags::empty())?;
        Ok(())
    }
}

pub(super) fn warn(path: &Path, result: io::Result<()>, mut warnings: impl Write) {
    if let Err(e) = result
        && e.kind() != io::ErrorKind::NotFound
    {
        let _ = writeln!(warnings, "warning: unable to remove '{}': {e}", path.display());
    }
}
