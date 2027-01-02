//! Keep an immutable view when a concurrent compactor retires the original paths.
use fori_core::{Error, FileMode, Result, TempFile};
use std::{
    fs::File,
    io,
    os::unix::fs::{FileExt, MetadataExt},
    path::Path,
    sync::Arc,
};

pub(super) enum Source {
    File(File),
    Bytes(Vec<u8>),
    Shared { file: Arc<File>, start: u64, len: u64 },
    Checked { path: std::path::PathBuf, stamp: std::fs::Metadata },
}

impl Source {
    pub(super) fn read_exact_at(&self, out: &mut [u8], pos: u64) -> io::Result<()> {
        let short = || io::Error::from(io::ErrorKind::UnexpectedEof);
        match self {
            Self::File(file) => file.read_exact_at(out, pos),
            Self::Checked { path, stamp } => {
                let (file, current) = fori_core::open_regular(path)?;
                if !crate::files::same_generation(stamp, &current) {
                    return Err(io::Error::other("reftable member changed"));
                }
                file.read_exact_at(out, pos)
            }
            Self::Bytes(bytes) => {
                let start = usize::try_from(pos).map_err(|_| short())?;
                let end = start.checked_add(out.len()).ok_or_else(short)?;
                out.copy_from_slice(bytes.get(start..end).ok_or_else(short)?);
                Ok(())
            }
            Self::Shared { file, start, len } => {
                if pos.checked_add(out.len() as u64).is_none_or(|end| end > *len) {
                    return Err(short());
                }
                file.read_exact_at(out, start.checked_add(pos).ok_or_else(short)?)
            }
        }
    }
}

#[derive(Default)]
pub(in crate::table) struct Pins {
    memory: u64,
    spill: Option<(Arc<File>, u64)>,
}

impl Pins {
    pub(super) fn copy(&mut self, file: &File, path: &Path, len: u64) -> Result<Source> {
        let read = |e| Error::io("pin reftable", path, e);
        if self.memory.saturating_add(len) <= 4 * 1024 * 1024 {
            let mut bytes = vec![0; usize::try_from(len).map_err(|_| super::bad())?];
            file.read_exact_at(&mut bytes, 0).map_err(read)?;
            self.memory += len;
            return Ok(Source::Bytes(bytes));
        }
        // Unlink the empty private file before copying any repository data.
        let write = |e| Error::io("buffer reftable", path, e);
        let (shared, offset) = match &mut self.spill {
            Some(pair) => pair,
            None => {
                let temp = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
                let handle = temp.file().try_clone().map_err(write)?;
                temp.release_private()?;
                if handle.metadata().map_err(write)?.nlink() != 0 {
                    return Err(Error::invalid("reftable buffer still linked"));
                }
                self.spill.insert((Arc::new(handle), 0))
            }
        };
        let start = *offset;
        let end = start.checked_add(len).ok_or_else(super::bad)?;
        let mut buf = [0; 16384];
        while *offset < end {
            let n = usize::try_from(end - *offset).unwrap_or(usize::MAX).min(buf.len());
            let chunk = buf.get_mut(..n).ok_or_else(super::bad)?;
            file.read_exact_at(chunk, *offset - start).map_err(read)?;
            shared.write_all_at(chunk, *offset).map_err(write)?;
            *offset += n as u64;
        }
        Ok(Source::Shared { file: Arc::clone(shared), start, len })
    }
}

#[cfg(test)]
#[path = "../../../../tests/support/windows.rs"]
mod windows;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spill_is_unlinked_and_reads_cannot_cross_table_boundaries() -> std::result::Result<(), Box<dyn std::error::Error>>
    {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let file = File::open(&path)?;
        let mut pins = Pins { memory: 4 * 1024 * 1024 - 8, spill: None };
        let inline = pins.copy(&file, &path, 8)?;
        let first = pins.copy(&file, &path, 9)?;
        let second = pins.copy(&file, &path, 11)?;
        let (shared, size) = pins.spill.as_ref().ok_or("missing shared buffer")?;
        assert_eq!((*size, shared.metadata()?.nlink()), (20, 0));
        drop(pins);
        let mut expected = [0; 8];
        let mut actual = [0; 8];
        for (source, start) in [(inline, 0), (first, 1), (second, 3)] {
            file.read_exact_at(&mut expected, start)?;
            source.read_exact_at(&mut actual, start)?;
            assert_eq!(actual, expected);
            assert!(source.read_exact_at(&mut actual, start + 1).is_err());
            assert!(source.read_exact_at(&mut actual, u64::MAX).is_err());
        }
        Ok(())
    }
}
