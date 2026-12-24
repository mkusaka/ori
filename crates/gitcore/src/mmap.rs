//! Memory-mapped files; `xmmap()` and `munmap()` of upstream's wrapper.c.

use crate::parse::git_env_ulong;
use crate::usage::errno;
use std::ops::Deref;
use std::sync::OnceLock;

/// A read-only private mapping. As in C, the file must not be truncated while it
/// is mapped; Git never modifies the files it maps in place.
pub struct Mmap {
    data: *const u8,
    len: usize,
}

// SAFETY: the mapping is read-only and not tied to a thread.
unsafe impl Send for Mmap {}
// SAFETY: as above.
unsafe impl Sync for Mmap {}

fn mmap_limit_check(length: usize) {
    static LIMIT: OnceLock<u64> = OnceLock::new();
    let limit = *LIMIT.get_or_init(|| match git_env_ulong("GIT_MMAP_LIMIT", 0) {
        0 => u64::MAX,
        limit => limit,
    });
    if length as u64 > limit {
        die!("attempting to mmap {} over limit {}", length, limit);
    }
}

/// How to raise the limit where it can be raised; continues an error message.
pub fn mmap_os_err() -> &'static str {
    if errno() == libc::ENOMEM && cfg!(target_os = "linux") {
        ", check sys.vm.max_map_count and/or RLIMIT_DATA"
    } else {
        ""
    }
}

impl Mmap {
    /// `xmmap_gently()`: maps `len` bytes from `offset`, which must be a
    /// multiple of the page size. Fails with errno set.
    pub fn map(fd: i32, offset: i64, len: usize) -> Option<Mmap> {
        mmap_limit_check(len);
        if len == 0 {
            return Some(Mmap { data: std::ptr::null(), len });
        }
        // SAFETY: creates a new mapping, which affects no existing memory.
        let data = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_PRIVATE, fd, offset) };
        // Only then: dropping one that failed would change errno.
        (data != libc::MAP_FAILED).then(|| Mmap { data: data.cast(), len })
    }

    /// `xmmap()`: dies on failure.
    pub fn map_or_die(fd: i32, offset: i64, len: usize) -> Mmap {
        Mmap::map(fd, offset, len).unwrap_or_else(|| {
            die_errno!("mmap failed{}", mmap_os_err());
        })
    }
}

impl Deref for Mmap {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        if self.len == 0 {
            return &[];
        }
        // SAFETY: the mapping is `len` bytes long and lives as long as `self`.
        unsafe { std::slice::from_raw_parts(self.data, self.len) }
    }
}

impl Drop for Mmap {
    fn drop(&mut self) {
        if self.len > 0 {
            // SAFETY: unmaps exactly what was mapped; no slice outlives `self`.
            unsafe { libc::munmap(self.data.cast_mut().cast(), self.len) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;

    #[test]
    fn keeps_errno() {
        let dir = std::fs::File::open("/").unwrap();
        // SAFETY: a new mapping, which is not even made.
        let raw =
            unsafe { libc::mmap(std::ptr::null_mut(), 4096, libc::PROT_READ, libc::MAP_PRIVATE, dir.as_raw_fd(), 0) };
        assert_eq!(raw, libc::MAP_FAILED);
        let expected = errno();
        assert!(Mmap::map(dir.as_raw_fd(), 0, 4096).is_none());
        assert_eq!(errno(), expected);
    }
}
