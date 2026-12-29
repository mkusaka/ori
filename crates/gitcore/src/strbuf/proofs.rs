//! U08: all full attempts followed by an error, a short result or the cap.
pub(super) mod libc {
    pub use ::libc::*;
    pub static mut NEXT: usize = 0;
    pub static mut RESULT: isize = 0;
    pub static mut PROBE: usize = 0;

    pub unsafe fn readlink(_: *const c_char, buf: *mut c_char, size: usize) -> isize {
        unsafe {
            assert!(NEXT == size && size <= 32768, "readlink growth");
            assert!(*buf.add(size - 1) == 0);
            let n: isize = kani::any_where(|&n| n >= -1 && n <= size as isize);
            RESULT = n;
            NEXT = if n == size as isize && size < 32768 { size * 2 } else { 0 };
            if n > 0 {
                PROBE = if size == 256 { kani::any_where(|&i| i < n as usize) } else { 0 };
                *buf.add(PROBE) = 42;
            }
            n
        }
    }
}

#[kani::proof]
#[kani::unwind(10)]
fn u08_link_growth() {
    unsafe { libc::NEXT = 256 };
    let result = super::readlink(b"x");
    let (n, i) = unsafe { (libc::RESULT, libc::PROBE) };
    assert!(unsafe { libc::NEXT } == 0, "retry full link");
    assert!(result.is_some() == (0..32768).contains(&n));
    if let Some(bytes) = result {
        assert!(bytes.len() == n as usize);
        if n > 0 {
            assert!(bytes[i] == 42);
        }
    }
    kani::cover!(n == -1);
    kani::cover!(n == 32767);
    kani::cover!(n == 32768);
    kani::cover!(true, "the end is reached");
}
