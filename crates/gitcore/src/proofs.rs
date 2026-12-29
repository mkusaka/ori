//! Harnesses for Kani. The names start with the ID of the property in
//! docs/verification.md; `compat/verify/run.py` runs them.
//!
//! Each of them ends with a cover property that its end is reached: an assumption that nothing meets would make all that follows it true.

use crate::gettext::{Msg, Translated};

mod delta;
mod ewah;
#[path = "../../githttp/src/expat.rs"]
mod expat;
pub(crate) mod hex;
mod integers;
pub(crate) mod libz_sys;
mod loose;
pub(crate) mod pcre2_sys;
mod pkt_line;
pub(crate) mod tree;

/// What stands for the functions of `usage` that report something, of which the callers use the result only: the real ones format,
/// translate and trace the message. What ends the process fails the proof.
#[allow(dead_code, reason = "only named by attributes")]
pub(crate) mod reports {
    use crate::gettext::Msg;
    use crate::usage::Report;
    use std::fmt::Arguments;

    pub fn report_msg(_msg: &Msg<'_>) -> Report {
        Report::without_text()
    }

    pub fn error_fl(_fmt: &str, _args: Arguments<'_>) -> i32 {
        -1
    }
    pub fn error_errno_fl(_e: i32, _fmt: &str, _args: Arguments<'_>) -> i32 {
        -1
    }
    pub fn error_msg(_msg: &Msg<'_>) -> i32 {
        -1
    }
    pub fn error_errno_msg(_e: i32, _msg: &Msg<'_>) -> i32 {
        -1
    }
    pub fn die_fl(_fmt: &str, _args: Arguments<'_>) -> ! {
        panic!("died")
    }
    pub fn die_errno_fl(_e: i32, _fmt: &str, _args: Arguments<'_>) -> ! {
        panic!("died")
    }
    pub fn die_msg(_msg: &Msg<'_>) -> ! {
        panic!("died")
    }
    pub fn die_errno_msg(_e: i32, _msg: &Msg<'_>) -> ! {
        panic!("died")
    }
    pub fn warning_fl(_fmt: &str, _args: Arguments<'_>) {}
    pub fn warning_msg(_msg: &Msg<'_>) {}
    /// Nothing follows the end of the process.
    pub fn ends_msg(_msg: &Msg<'_>) -> ! {
        kani::assume(false);
        unreachable!()
    }
    pub fn ends_bug(_file: &str, _line: u32, _fmt: &str, _args: Arguments<'_>) -> ! {
        kani::assume(false);
        unreachable!()
    }
    /// The format of the next report, for the trace.
    pub fn no_format(_fmt: impl std::fmt::Display) {}
    pub fn bug_fl(_file: &str, _line: u32, _fmt: &str, _args: Arguments<'_>) -> ! {
        panic!("BUG")
    }
}

/// A structure of which the functions that are shown only pass the address on. What is read there is any value for Kani.
pub(crate) fn never_read<T>() -> &'static T {
    // SAFETY: only for Kani: the memory is there and stays, and nothing is assumed about its contents.
    unsafe { &*Box::into_raw(Box::new(std::mem::MaybeUninit::<T>::uninit())).cast::<T>() }
}

/// Stands for `Repository::hash_algo()`.
#[allow(dead_code, reason = "only named by attributes")]
pub(crate) fn sha1_of_repository(_repo: &crate::repository::Repository) -> crate::hash::HashAlgo {
    crate::hash::HashAlgo::Sha1
}

/// Stands for `strbuf::addf()`: the text is not made.
#[allow(dead_code, reason = "only named by attributes")]
pub(crate) fn addf(_sb: &mut Vec<u8>, _args: std::fmt::Arguments<'_>) {}

/// Stands for `gettext::tr_msg()`, which looks the message up in a catalogue.
#[allow(dead_code, reason = "only named by attributes")]
pub(crate) fn tr_msg(_msg: &Msg<'_>) -> Translated {
    Translated(Vec::new())
}

/// Stands for `memchr()` of the C library, by its documentation (T4).
#[allow(dead_code, reason = "only named by attributes")]
pub(crate) fn memchr(c: u8, s: &[u8]) -> Option<usize> {
    let mut i = 0;
    while i < s.len() {
        if s[i] == c {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Memory of any length up to `most` with any contents.
pub(crate) fn any_memory(most: usize) -> &'static mut [u8] {
    let len: usize = kani::any_where(|&len| len <= most);
    // SAFETY: the layout has a size. Kani takes any contents for what was not written.
    unsafe {
        let data = std::alloc::alloc(std::alloc::Layout::from_size_align_unchecked(len.max(1), 1));
        std::slice::from_raw_parts_mut(data, len)
    }
}

/// Any zero-terminated message of up to three bytes. Probe the last writable byte too.
pub(crate) unsafe fn short_message(buffer: *mut u8, length: usize) -> usize {
    let end: usize = kani::any_where(|&end| end <= 3);
    assert!(length > end, "room for the message");
    // SAFETY: Kani checks the entire advertised extent, including the terminator.
    unsafe {
        buffer.add(length - 1).write(0);
        for i in 0..end {
            buffer.add(i).write(kani::any_where(|&c| c != 0));
        }
        buffer.add(end).write(0);
    }
    end
}

/// Stands for `String::from_utf8_lossy()` where the text is known to be ASCII.
#[allow(dead_code, reason = "only named by attributes")]
pub(crate) fn from_ascii(text: &[u8]) -> std::borrow::Cow<'_, str> {
    let mut i = 0;
    while i < text.len() {
        assert!(text[i].is_ascii(), "the text is ASCII");
        i += 1;
    }
    // SAFETY: ASCII is UTF-8.
    std::borrow::Cow::Borrowed(unsafe { std::str::from_utf8_unchecked(text) })
}

/// Stands for `CStr::from_ptr()`, which calls `strlen()` of libc.
#[allow(dead_code, reason = "only named by attributes")]
pub(crate) unsafe fn from_ptr<'a>(ptr: *const std::ffi::c_char) -> &'a std::ffi::CStr {
    let mut len = 0;
    // SAFETY: Kani checks that the pointers are valid, up to the NUL.
    unsafe {
        while *ptr.add(len) != 0 {
            len += 1;
        }
        std::ffi::CStr::from_bytes_with_nul_unchecked(std::slice::from_raw_parts(ptr.cast(), len + 1))
    }
}

/// A harness for functions that report errors: none of the texts is made, and a report that ends the process fails the proof.
/// Without this Kani would have to compile the catalogues and the trace, which it cannot.
macro_rules! reporting {
    ($($(#[$attr:meta])* fn $name:ident() $body:block)*) => {$(
        $(#[$attr])*
        #[kani::proof]
        #[kani::stub(crate::usage::error_fl, crate::proofs::reports::error_fl)]
        #[kani::stub(crate::usage::error_errno_fl, crate::proofs::reports::error_errno_fl)]
        #[kani::stub(crate::usage::error_msg, crate::proofs::reports::error_msg)]
        #[kani::stub(crate::usage::error_errno_msg, crate::proofs::reports::error_errno_msg)]
        #[kani::stub(crate::usage::die_fl, crate::proofs::reports::die_fl)]
        #[kani::stub(crate::usage::die_errno_fl, crate::proofs::reports::die_errno_fl)]
        #[kani::stub(crate::usage::die_msg, crate::proofs::reports::die_msg)]
        #[kani::stub(crate::usage::die_errno_msg, crate::proofs::reports::die_errno_msg)]
        #[kani::stub(crate::usage::bug_fl, crate::proofs::reports::bug_fl)]
        #[kani::stub(crate::gettext::tr_msg, crate::proofs::tr_msg)]
        fn $name() $body
    )*};
}
pub(crate) use reporting;

/// As `reporting`, for readers that may refuse a file by ending the process with a message.
macro_rules! may_die {
    ($($(#[$attr:meta])* fn $name:ident() $body:block)*) => {$(
        $(#[$attr])*
        #[kani::proof]
        #[kani::stub(crate::usage::error_fl, crate::proofs::reports::error_fl)]
        #[kani::stub(crate::usage::error_msg, crate::proofs::reports::error_msg)]
        #[kani::stub(crate::usage::warning_fl, crate::proofs::reports::warning_fl)]
        #[kani::stub(crate::usage::warning_msg, crate::proofs::reports::warning_msg)]
        #[kani::stub(crate::usage::die_msg, crate::proofs::reports::ends_msg)]
        #[kani::stub(crate::usage::bug_fl, crate::proofs::reports::bug_fl)]
        #[kani::stub(crate::gettext::tr_msg, crate::proofs::tr_msg)]
        fn $name() $body
    )*};
}
pub(crate) use may_die;
