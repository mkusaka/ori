use std::{fs::File, io};

/// Git write-or-die.c: a batch uses a hardware barrier except for the
/// individual loose files still held in a private object transaction.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FsyncMethod {
    #[cfg_attr(not(target_os = "macos"), default)]
    Fsync,
    #[cfg_attr(target_os = "macos", default)]
    WriteoutOnly,
    Batch,
}

pub fn fsync_with(file: &File, method: FsyncMethod) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    if method != FsyncMethod::WriteoutOnly {
        crate::trace::count("fsync", "hardware-flush");
        return rustix::fs::fcntl_fullfsync(file).map_err(Into::into);
    }
    // Linux: use the stronger fsync barrier until rustix exposes sync_file_range.
    let writeout = cfg!(target_os = "macos") && method == FsyncMethod::WriteoutOnly;
    crate::trace::count("fsync", if writeout { "writeout-only" } else { "hardware-flush" });
    // Like Git's fsync_loop, repeat only an interrupted barrier on this descriptor.
    rustix::io::retry_on_intr(|| rustix::fs::fsync(file)).map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FileMode, TempFile};

    #[test]
    fn sync_methods() -> crate::Result<()> {
        let temp = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
        for method in [FsyncMethod::Fsync, FsyncMethod::Batch, FsyncMethod::WriteoutOnly] {
            fsync_with(temp.file(), method).map_err(|e| crate::Error::io("sync", temp.path(), e))?;
        }
        Ok(())
    }
}
