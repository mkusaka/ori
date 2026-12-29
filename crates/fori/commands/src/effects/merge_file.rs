//! The first input is also the destination. Never truncate it to stage the result.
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
        return Err(Error::unsupported("cannot safely replace linked or special merge input"));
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
