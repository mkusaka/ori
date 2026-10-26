use std::fs::File;
use std::path::Path;

#[cfg(unix)]
use std::ptr::NonNull;

/// A read-only mapping whose backing file is kept alive for the map's lifetime.
pub(crate) struct MappedFile {
    #[cfg(unix)]
    pointer: NonNull<u8>,
    #[cfg(unix)]
    length: usize,
    #[cfg(not(unix))]
    bytes: Vec<u8>,
}

#[cfg(unix)]
unsafe impl Send for MappedFile {}
#[cfg(unix)]
unsafe impl Sync for MappedFile {}

impl MappedFile {
    pub(crate) fn open(path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
        let length = usize::try_from(
            file.metadata()
                .map_err(|error| format!("{}: {error}", path.display()))?
                .len(),
        )
        .map_err(|_| format!("{}: file is too large to map", path.display()))?;
        #[cfg(unix)]
        {
            if length == 0 {
                return Ok(Self {
                    pointer: NonNull::dangling(),
                    length: 0,
                });
            }
            use std::os::fd::AsRawFd;
            // The mapping is read-only; Git pack and index files are immutable while read.
            let mapping = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    length,
                    libc::PROT_READ,
                    libc::MAP_PRIVATE,
                    file.as_raw_fd(),
                    0,
                )
            };
            if mapping == libc::MAP_FAILED {
                return Err(format!(
                    "{}: {}",
                    path.display(),
                    std::io::Error::last_os_error()
                ));
            }
            Ok(Self {
                pointer: NonNull::new(mapping.cast()).expect("mmap returned a non-null address"),
                length,
            })
        }
        #[cfg(not(unix))]
        {
            use std::io::Read;
            let mut bytes = Vec::with_capacity(length);
            let mut reader = file;
            reader
                .read_to_end(&mut bytes)
                .map_err(|error| format!("{}: {error}", path.display()))?;
            Ok(Self { bytes })
        }
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        #[cfg(unix)]
        {
            if self.length == 0 {
                &[]
            } else {
                // SAFETY: the mapping remains alive until Drop, and its length is fixed.
                unsafe { std::slice::from_raw_parts(self.pointer.as_ptr(), self.length) }
            }
        }
        #[cfg(not(unix))]
        {
            &self.bytes
        }
    }
}

#[cfg(unix)]
impl Drop for MappedFile {
    fn drop(&mut self) {
        if self.length != 0 {
            // SAFETY: pointer and length are exactly those returned by mmap.
            unsafe {
                libc::munmap(self.pointer.as_ptr().cast(), self.length);
            }
        }
    }
}
