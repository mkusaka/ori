//! Replacing FETCH_HEAD would lose concurrent appends through an open descriptor.
use fori_core::{Error, Result};
use rustix::fs::OFlags;
use std::{
    fs::{File, OpenOptions},
    io::Write,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

pub(crate) struct FetchHead {
    file: File,
    path: PathBuf,
}

impl FetchHead {
    pub(crate) fn open(dir: &Path, append: bool) -> Result<Self> {
        let path = dir.join("FETCH_HEAD");
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
            .open(&path)
            .map_err(|e| Error::io("open", &path, e))?;
        let meta = file.metadata().map_err(|e| Error::io("stat", &path, e))?;
        if !meta.is_file() || meta.nlink() != 1 {
            return Err(Error::invalid("FETCH_HEAD is not a private regular file"));
        }
        if !append {
            file.set_len(0).map_err(|e| Error::io("truncate", &path, e))?;
        }
        Ok(Self { file, path })
    }

    // Submit all records together so two fetches cannot interleave rows.
    pub(crate) fn publish(mut self, data: &[u8]) -> Result<()> {
        self.file.write_all(data).map_err(|e| Error::io("write", &self.path, e))?;
        fori_core::close(self.file).map_err(|e| Error::io("close", &self.path, e))
    }
}
