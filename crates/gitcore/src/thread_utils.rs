//! Threading helpers. Ported from thread-utils.c.

pub fn online_cpus() -> i32 {
    #[cfg(target_os = "macos")]
    {
        // HW_AVAILCPU, which the libc crate does not define.
        let mut mib = [libc::CTL_HW, 25];
        let mut count = 0i32;
        let mut len = size_of::<i32>();
        // SAFETY: `count` is valid for `len` bytes and `mib` has two entries.
        let ret =
            unsafe { libc::sysctl(mib.as_mut_ptr(), 2, (&raw mut count).cast(), &mut len, std::ptr::null_mut(), 0) };
        if ret == 0 {
            return count;
        }
    }
    // SAFETY: a plain query.
    let n = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) };
    if n > 0 { n as i32 } else { 1 }
}
