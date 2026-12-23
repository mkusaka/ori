//! The character encoding of the locale. Ported from gettext.c; messages are
//! not translated.

use crate::utf8::is_encoding_utf8;
use crate::wrapper::getenv;

pub fn is_utf8_locale() -> bool {
    // SAFETY: the result is NUL-terminated, and only setlocale() at startup
    // would change it.
    let charset = unsafe { std::ffi::CStr::from_ptr(libc::nl_langinfo(libc::CODESET)) };
    is_encoding_utf8(Some(charset.to_bytes()))
}

/// The languages that the user prefers, like "ko:ja:en".
///
/// Upstream finds LC_MESSAGES set if its translations are installed. This port
/// has none and leaves the locale alone, so it is looked up here.
pub fn get_preferred_languages() -> Option<Vec<u8>> {
    if let Some(languages) = getenv("LANGUAGE").filter(|v| !v.is_empty()) {
        return Some(languages);
    }
    // SAFETY: the strings are NUL-terminated, and the result is copied before
    // the next call. No other thread is using the locale: the programs that use
    // libcurl ask for this before they send the first request.
    let name = unsafe {
        let name = libc::setlocale(libc::LC_MESSAGES, c"".as_ptr());
        let name = (!name.is_null()).then(|| std::ffi::CStr::from_ptr(name).to_bytes().to_vec());
        libc::setlocale(libc::LC_MESSAGES, c"C".as_ptr());
        name
    };
    name.filter(|n| !n.is_empty() && n != b"C" && n != b"POSIX")
}
