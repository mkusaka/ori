//! The character encoding of the locale. Ported from gettext.c; messages are
//! not translated.

use crate::utf8::is_encoding_utf8;

pub fn is_utf8_locale() -> bool {
    // SAFETY: the result is NUL-terminated, and only setlocale() at startup
    // would change it.
    let charset = unsafe { std::ffi::CStr::from_ptr(libc::nl_langinfo(libc::CODESET)) };
    is_encoding_utf8(Some(charset.to_bytes()))
}
