use fori_core::{Error, FileMode, Reason, Result, TempFile};
use std::{
    io::{ErrorKind, Write},
    path::Path,
    sync::atomic::{AtomicU32, Ordering},
};

pub(crate) fn temporary(dir: &Path, link: bool, bytes: &[u8]) -> Result<TempFile> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let prefix = if link { ".merge_link_" } else { ".merge_file_" };
    for _ in 0..128 {
        let slot = std::process::id().wrapping_mul(4099).wrapping_add(NEXT.fetch_add(1, Ordering::Relaxed));
        let path = dir.join(format!("{prefix}{:06x}", slot & 0xff_ffff));
        let mut file = match TempFile::create(path, FileMode::Private) {
            Err(err) if matches!(err.reason(), Reason::Io { source, .. } if source.kind() == ErrorKind::AlreadyExists) =>
            {
                continue;
            }
            result => result?,
        };
        file.file_mut().write_all(bytes).map_err(|err| Error::io("write checkout temporary", file.path(), err))?;
        return Ok(file);
    }
    Err(Error::invalid("no unused checkout temporary name"))
}
