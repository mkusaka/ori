//! System-call contracts for wrapper.rs. Only the foreign side is replaced.
#![allow(dead_code, reason = "stubs referenced by proof attributes")]

use super::*;

pub(crate) mod libc {
    pub use ::libc::*;

    // Single-threaded harnesses. Allow one retry before requiring a terminal outcome.
    pub static mut CAPACITY: usize = usize::MAX;
    pub static mut ERROR: i32 = 0;
    pub static mut RETRIED: bool = false;
    pub static mut SUCCESS: bool = false;

    /// Set by the harnesses of this file. Any other one that gets to a system call fails there, as with a foreign function,
    /// and the solver does not follow what comes behind it.
    pub static mut USED: bool = false;

    fn called() {
        assert!(unsafe { USED }, "system call that the harness does not replace");
    }

    pub fn error() -> i32 {
        unsafe { ERROR }
    }

    fn count(n: usize) -> isize {
        let result: isize = kani::any_where(|&r| -1 <= r && r <= n as isize);
        if result < 0 {
            unsafe {
                ERROR = kani::any();
                if matches!(ERROR, EINTR | EAGAIN) {
                    kani::assume(!RETRIED);
                    RETRIED = true;
                }
            }
        }
        result
    }

    pub unsafe fn poll(p: *mut pollfd, n: nfds_t, _: i32) -> i32 {
        called();
        assert!(n <= 1, "one poll slot");
        if n == 1 {
            unsafe {
                let _ = ((*p).fd, (*p).events);
                (*p).revents = kani::any();
            }
        }
        kani::any_where(|&r| -1 <= r && r <= n as i32)
    }

    pub unsafe fn read(_: i32, p: *mut c_void, n: usize) -> isize {
        called();
        assert!(n <= unsafe { CAPACITY }, "within borrowed slice");
        let result = count(n);
        // Every byte can be the last one written. A full successful read
        // exercises the entire advertised range even if shorter reads exist.
        if result > 0 {
            let bytes: [u8; 4] = kani::any();
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.cast(), result as usize) };
        }
        result
    }

    pub unsafe fn pread(fd: i32, p: *mut c_void, n: usize, _: off_t) -> isize {
        unsafe { read(fd, p, n) }
    }

    pub unsafe fn write(_: i32, p: *const c_void, n: usize) -> isize {
        called();
        assert!(n <= unsafe { CAPACITY }, "within borrowed slice");
        if n != 0 {
            let i: usize = kani::any_where(|&i| i < n);
            let _byte = unsafe { *p.cast::<u8>().add(i) };
        }
        count(n)
    }

    pub unsafe fn writev(_: i32, vec: *const iovec, n: i32) -> isize {
        called();
        assert!(n >= 0 && n <= 2, "vector count");
        let mut total = 0;
        for i in 0..n {
            let v = unsafe { &*vec.add(i as usize) };
            if v.iov_len != 0 {
                let j: usize = kani::any_where(|&j| j < v.iov_len);
                let _byte = unsafe { *v.iov_base.cast::<u8>().add(j) };
            }
            total += v.iov_len;
        }
        count(total)
    }

    pub unsafe fn gethostname(p: *mut c_char, n: usize) -> i32 {
        called();
        assert!(n == 256, "hostname capacity");
        let bytes: [u8; 256] = kani::any();
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.cast(), n) };
        status()
    }

    pub unsafe fn getentropy(p: *mut c_void, n: usize) -> i32 {
        called();
        assert!(n <= 256, "entropy chunk limit");
        let bytes: [u8; 256] = kani::any();
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.cast(), n) };
        if n > 0 {
            // A write of its own, so that a control sees which bound is broken.
            unsafe { *p.cast::<u8>().add(n - 1) = kani::any() };
        }
        status()
    }

    fn status() -> i32 {
        if kani::any() { 0 } else { -1 }
    }

    pub static mut NAME: [u8; 3] = [0; 3];
    pub static mut VALUE: [u8; 5] = [0; 5];
    pub static mut STAGE: u8 = 0;
    pub static mut FAIL_SET: bool = false;

    fn prefix(p: *const c_char, expected: &[u8]) {
        for (i, &byte) in expected.iter().enumerate() {
            assert!(unsafe { *p.add(i) } as u8 == byte, "live environment prefix");
            if byte == 0 {
                return;
            }
        }
        panic!("missing terminator");
    }

    pub unsafe fn setenv(n: *const c_char, v: *const c_char, overwrite: i32) -> i32 {
        called();
        unsafe {
            assert!(STAGE == 0 && overwrite == 1);
            prefix(n, &{ NAME });
            prefix(v, &{ VALUE });
            STAGE = 1;
            if FAIL_SET { -1 } else { 0 }
        }
    }

    pub unsafe fn unsetenv(n: *const c_char) -> i32 {
        called();
        unsafe {
            assert!(STAGE == 1);
            prefix(n, &{ NAME });
            STAGE = 2;
        }
        if kani::any() { -1 } else { 0 }
    }

    fn path(p: *const c_char) {
        called();
        assert!(!p.is_null(), "live path");
        for i in 0..=4 {
            if unsafe { *p.add(i) } == 0 {
                return;
            }
        }
        panic!("unterminated path");
    }

    pub static mut OWNED: Option<i32> = None;

    pub unsafe fn close(fd: i32) -> i32 {
        called();
        unsafe {
            assert!(OWNED == Some(fd), "owned descriptor");
            OWNED = None;
        }
        status()
    }

    pub unsafe fn open(p: *const c_char, _: i32, _: c_uint) -> i32 {
        path(p);
        kani::any_where(|&fd| fd >= -1)
    }

    macro_rules! single {
        ($($name:ident),*) => {$(
            pub unsafe fn $name(p: *const c_char) -> i32 {
                path(p);
                status()
            }
        )*};
    }
    single!(unlink, rmdir, chdir);

    macro_rules! pair {
        ($($name:ident),*) => {$(
            pub unsafe fn $name(p: *const c_char, q: *const c_char) -> i32 {
                path(p);
                path(q);
                status()
            }
        )*};
    }
    pair!(rename, link, symlink);

    pub unsafe fn mkdir(p: *const c_char, _: mode_t) -> i32 {
        path(p);
        status()
    }
    pub use self::mkdir as chmod;

    pub unsafe fn access(p: *const c_char, _: i32) -> i32 {
        path(p);
        status()
    }

    pub unsafe fn utime(p: *const c_char, times: *const utimbuf) -> i32 {
        path(p);
        let _times = unsafe { *times };
        status()
    }

    pub unsafe fn fstat(_: i32, out: *mut ::libc::stat) -> i32 {
        called();
        let result = status();
        unsafe {
            SUCCESS = result == 0;
            if SUCCESS {
                let data: [u8; size_of::<::libc::stat>()] = kani::any();
                std::ptr::copy_nonoverlapping(data.as_ptr(), out.cast(), data.len());
            }
        }
        result
    }

    pub unsafe fn stat(p: *const c_char, out: *mut ::libc::stat) -> i32 {
        path(p);
        unsafe { fstat(0, out) }
    }
    pub use self::stat as lstat;
}

macro_rules! io {
    ($name:ident, $call:ident $(, $arg:expr)*) => {
        #[kani::proof]
        #[kani::unwind(7)]
        #[kani::stub(errno, libc::error)]
        fn $name() {
            unsafe { libc::USED = true };
            let mut bytes: [u8; 4] = kani::any();
            let len: usize = kani::any_where(|&n| n <= 4);
            unsafe { libc::CAPACITY = len };
            let n = $call(kani::any(), &mut bytes[..len] $(, $arg)*);
            assert!(n >= -1 && n <= len as isize, "slice count");
            kani::cover!(unsafe { libc::RETRIED }, "retried");
            kani::cover!(true, "the end is reached");
        }
    };
}
io!(u08_xread, xread);
io!(u08_xwrite, xwrite);
io!(u08_xpread, xpread, kani::any());

#[kani::proof]
#[kani::unwind(8)]
#[kani::stub(errno, libc::error)]
fn u08_xwritev() {
    unsafe { libc::USED = true };
    let data: [u8; 4] = kani::any();
    let i: usize = kani::any_where(|&n| n <= 4);
    let n = xwritev(kani::any(), &[&data[..i], &data[i..]]);
    assert!((-1..=4).contains(&n));
    kani::cover!(true, "the end is reached");
}

#[kani::proof]
#[kani::unwind(5)]
fn u08_csprng_bytes() {
    unsafe { libc::USED = true };
    let mut bytes = [0; 257];
    let result = csprng_bytes(&mut bytes);
    kani::cover!(result, "both chunks filled");
    kani::cover!(true, "the end is reached");
}

#[kani::proof]
fn u08_sleep_millisec() {
    unsafe { libc::USED = true };
    sleep_millisec(kani::any());
    kani::cover!(true, "the end is reached");
}

#[kani::proof]
#[kani::unwind(258)]
fn u08_gethostname() {
    unsafe { libc::USED = true };
    let result = gethostname();
    kani::cover!(result.as_ref().is_some_and(|name| name.len() == 255), "truncation");
    kani::cover!(true, "the end is reached");
}

/// Only this ownership path: the raw number from open_once goes directly into Fd.
#[kani::proof]
#[kani::unwind(8)]
fn u11_fd_drop() {
    unsafe { libc::USED = true };
    let fd = Fd(open_once(b"f", ::libc::O_RDONLY, 0));
    if fd.0 >= 0 {
        unsafe { libc::OWNED = Some(fd.0) };
    }
    kani::cover!(fd.0 == 0, "descriptor zero");
    kani::cover!(fd.0 < 0, "no descriptor");
    drop(fd);
    assert!(unsafe { libc::OWNED == None }, "released descriptor");
    kani::cover!(true, "the end is reached");
}

fn no_cache() {}

macro_rules! paths {
    ($name:ident, $call:ident $(, $arg:expr)*) => {
        #[kani::proof]
        #[kani::unwind(8)]
        #[kani::stub(crate::symlinks::invalidate_lstat_cache, no_cache)]
        fn $name() {
            unsafe { libc::USED = true };
            let input: [u8; 4] = kani::any();
            let len: usize = kani::any_where(|&n| n <= 4);
            let _ = $call(&input[..len] $(, $arg)*);
            kani::cover!(true, "the end is reached");
        }
    };
}
paths!(u09_open_once, open_once, kani::any(), kani::any());
paths!(u09_mkdir, mkdir, kani::any());
paths!(u09_unlink, unlink);
paths!(u09_rmdir, rmdir);
paths!(u09_rename, rename, &kani::any::<[u8; 4]>());
paths!(u09_link, link, &kani::any::<[u8; 4]>());
paths!(u09_symlink, symlink, &kani::any::<[u8; 4]>());
paths!(u09_chmod, chmod, kani::any());
paths!(u09_chdir, chdir);
paths!(u09_access, access, kani::any());
paths!(u09_utime, utime, kani::any(), kani::any());

macro_rules! stats {
    ($name:ident, $call:expr) => {
        #[kani::proof]
        #[kani::unwind(8)]
        fn $name() {
            unsafe { libc::USED = true };
            let st = $call;
            assert!(st.is_some() == unsafe { libc::SUCCESS }, "stat success only");
            kani::cover!(st.is_some(), "initialized");
            kani::cover!(st.is_none(), "no record");
            kani::cover!(true, "the end is reached");
        }
    };
}
stats!(u10_stat, stat(&kani::any::<[u8; 4]>()));
stats!(u10_lstat, lstat(&kani::any::<[u8; 4]>()));
stats!(u10_fstat, fstat(kani::any()));
