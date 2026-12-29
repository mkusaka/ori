//! Stage ordinary inputs; preserve shared inodes and symlink targets in place.
use crate::prune_packed::Stamp;
use fori_core::{Error, FileMode, Result, TempFile};
use rustix::fs::OFlags;
use std::{
    fs,
    io::Write,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

pub(crate) fn replace(path: &Path, original: Option<fs::Metadata>, bytes: &[u8]) -> Result<()> {
    let meta = original.ok_or_else(|| Error::invalid("merge input changed"))?;
    if !meta.is_file() || meta.nlink() != 1 || meta.mode() & 0o7000 != 0 {
        let current = path.symlink_metadata().map_err(|e| Error::io("stat", path, e))?;
        if Stamp::from_metadata(&meta) != Stamp::from_metadata(&current) {
            return Err(Error::invalid("merge input changed"));
        }
        let mut file = fs::OpenOptions::new().write(true).open(path).map_err(|e| Error::io("open", path, e))?;
        let target = file.metadata().map_err(|e| Error::io("stat", path, e))?;
        // A failed first write must not leave all aliases pointing at an empty file.
        file.write_all(bytes).map_err(|e| Error::io("write", path, e))?;
        if target.is_file() && target.len() > bytes.len() as u64 {
            file.set_len(bytes.len() as u64).map_err(|e| Error::io("truncate", path, e))?;
        }
        return fori_core::close(file).map_err(|e| Error::io("close", path, e));
    }
    let stamp = Stamp::from_metadata(&meta);
    let dir = path.parent().ok_or_else(|| Error::invalid("missing merge directory"))?;
    // Directory write access must not bypass the original file's permissions.
    let probe = fs::OpenOptions::new()
        .write(true)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
        .open(path)
        .map_err(|e| Error::io("open", path, e))?;
    fori_core::close(probe).map_err(|e| Error::io("close", path, e))?;
    let mut temp = TempFile::new(dir, FileMode::Private)?;
    temp.write_all(bytes).map_err(|e| Error::io("write", path, e))?;
    temp.file().set_permissions(meta.permissions()).map_err(|e| Error::io("chmod", path, e))?;
    if !stamp.matches(path) {
        return Err(Error::invalid("merge input changed"));
    }
    temp.persist(path)
}
