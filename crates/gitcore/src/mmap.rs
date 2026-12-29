//! Memory-mapped files; `xmmap()` and `munmap()` of upstream's wrapper.c.

use crate::parse::git_env_ulong;
use crate::usage::errno;
use std::ops::Deref;
use std::sync::OnceLock;

/// In proofs, functions that stand for those of the system.
#[cfg(kani)]
use self::proofs::libc;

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

pub(crate) fn mmap_limit_check(length: usize) {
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

/// Harnesses for functions that are private here, see proofs.rs.
#[cfg(kani)]
pub(crate) mod proofs {
    use super::*;
    use std::ffi::c_void;

    /// The mapping that there is, as the kernel knows it.
    static mut REQUEST: Option<(i32, i64, usize)> = None;
    static mut MAPPED: Option<(*mut c_void, usize)> = None;

    pub(crate) fn request() -> Option<(i32, i64, usize)> {
        // SAFETY: a harness has one thread.
        unsafe { REQUEST }
    }

    pub(crate) fn mapped() -> Option<(*mut c_void, usize)> {
        // SAFETY: a harness has one thread.
        unsafe { MAPPED }
    }

    /// The functions that are used here do what their documentation allows, and check what it asks for.
    pub mod libc {
        use super::{MAPPED, c_void, mapped};
        pub use ::libc::*;
        use std::alloc::{Layout, alloc, dealloc};

        /// No address space has room for more.
        const MOST: usize = 1 << 47;

        /// Set by the harnesses that mean this. Any other one that gets here fails, as with a foreign function.
        pub static mut USED: bool = false;

        fn called() {
            // SAFETY: a harness has one thread.
            assert!(unsafe { USED }, "library call that the harness does not replace");
        }

        /// Memory of the length asked for with any contents, or a failure.
        pub unsafe fn mmap(addr: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut c_void {
            called();
            assert!(addr.is_null() && flags & MAP_FIXED == 0, "no memory that exists is replaced");
            assert!(prot == PROT_READ && flags == MAP_PRIVATE, "a private mapping for reading");
            assert!(len > 0, "a mapping has a length");
            // SAFETY: the harness has one thread.
            unsafe { super::REQUEST = Some((fd, offset, len)) };
            if len > MOST || kani::any() {
                return MAP_FAILED;
            }
            // SAFETY: the size is not zero, and a harness has one thread.
            unsafe {
                let data = alloc(Layout::from_size_align_unchecked(len, 1)).cast();
                MAPPED = Some((data, len));
                data
            }
        }

        /// The memory is gone.
        pub unsafe fn munmap(addr: *mut c_void, len: usize) -> i32 {
            called();
            assert!(mapped() == Some((addr, len)), "exactly what was mapped");
            // SAFETY: allocated in `mmap` with this layout, and a harness has one thread.
            unsafe {
                MAPPED = None;
                dealloc(addr.cast(), Layout::from_size_align_unchecked(len, 1));
            }
            0
        }
    }

    /// Any limit: a mapping above it ends the process.
    pub(crate) fn limit_check(_length: usize) {}

    #[kani::proof]
    #[kani::stub(mmap_limit_check, limit_check)]
    fn u04_mapping() {
        // SAFETY: the harness has one thread.
        unsafe { libc::USED = true };
        let len: usize = kani::any();
        let (fd, offset) = (kani::any(), kani::any());
        let map = Mmap::map(fd, offset, len);
        // SAFETY: the harness has one thread.
        let request = unsafe { REQUEST };
        assert!(request == (len != 0).then_some((fd, offset, len)), "the requested file range");
        assert!(mapped().is_some() == (len > 0 && map.is_some()), "a mapping belongs to a value");
        if let Some(map) = map {
            // The value may move, and the slice is taken from where it is then.
            let map = Box::new(map);
            let slice: &[u8] = &map;
            assert!(slice.len() == len, "the length of the mapping");
            let i: usize = kani::any();
            if i < len {
                // Kani checks that this is within memory that is still there.
                let base = mapped().unwrap().0.cast::<u8>();
                assert!(slice.as_ptr() == base, "the mapping address");
                // SAFETY: the recorded mapping is live and i is within its length.
                assert!(slice[i] == unsafe { *base.add(i) }, "the same contents");
                kani::cover!(i > 1 << 40, "far into the mapping");
            }
            drop(map);
            kani::cover!(len > 0, "unmapped");
        } else {
            assert!(len > 0, "nothing is mapped for an empty file");
            kani::cover!(true, "failed");
        }
        assert!(mapped().is_none(), "nothing stays mapped");
        kani::cover!(true, "the end is reached");
    }
}
