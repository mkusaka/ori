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
    // rustix 1.1 lacks Linux sync_file_range. Refuse the explicit method
    // during configuration too, before a command can change anything.
    #[cfg(not(target_os = "macos"))]
    if method == FsyncMethod::WriteoutOnly {
        return Err(io::ErrorKind::Unsupported.into());
    }
    crate::trace::count("fsync", if method == FsyncMethod::WriteoutOnly { "writeout-only" } else { "hardware-flush" });
    rustix::fs::fsync(file).map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FileMode, TempFile};

    #[test]
    fn sync_methods() -> crate::Result<()> {
        let temp = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
        for method in [FsyncMethod::Fsync, FsyncMethod::Batch, FsyncMethod::WriteoutOnly] {
            let result = fsync_with(temp.file(), method);
            if cfg!(target_os = "macos") || method != FsyncMethod::WriteoutOnly {
                result.map_err(|e| crate::Error::io("sync", temp.path(), e))?;
            } else {
                assert!(matches!(result, Err(e) if e.kind() == io::ErrorKind::Unsupported));
            }
        }
        Ok(())
    }
}
