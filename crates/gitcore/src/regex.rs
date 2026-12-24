//! POSIX regular expressions of the C library. Covers `regcomp()`,
//! compat/regcomp_enhanced.c and `regexec_buf()` of git-compat-util.h.

use std::ffi::CString;
use std::mem::MaybeUninit;

pub use libc::{REG_EXTENDED, REG_ICASE, REG_NEWLINE, REG_NOTBOL, REG_NOTEOL};

/// The matched buffer is delimited by `pmatch[0]`. Git requires this
/// extension; it has the same value on glibc and the BSDs.
const REG_STARTEND: i32 = 4;

#[cfg(target_env = "musl")]
compile_error!("musl has no REG_STARTEND; upstream uses compat/regex there, which is not ported");

/// Enables features such as `\|` in basic expressions on macOS.
#[cfg(target_os = "macos")]
const REG_ENHANCED: i32 = 0o400;

/// Byte offsets of a match or a group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegMatch {
    pub start: usize,
    pub end: usize,
}

/// A compiled expression.
pub struct Regex {
    preg: Box<libc::regex_t>,
}

// SAFETY: POSIX requires regexec() to be thread-safe for a shared expression,
// which it does not modify, and nothing ties one to the thread that compiled it.
unsafe impl Send for Regex {}
// SAFETY: as above.
unsafe impl Sync for Regex {}

fn error_text(err: i32, preg: *const libc::regex_t) -> String {
    let mut buf = [0u8; 1024];
    // SAFETY: `buf` is writable for the given length, and regerror()
    // accepts the structure of a failed regcomp().
    unsafe { libc::regerror(err, preg, buf.as_mut_ptr().cast(), buf.len()) };
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..len]).into_owned()
}

impl Regex {
    /// `regerror()` for an error of [`Regex::try_exec_buf`]
    pub fn error_text(&self, err: i32) -> String {
        error_text(err, &*self.preg)
    }

    /// `regcomp()`. Like in C, the pattern ends at its first NUL. Errors are
    /// returned as `regerror()` text.
    pub fn new(pattern: &[u8], cflags: i32) -> Result<Regex, String> {
        let end = crate::xdiff::xutils::memchr(0, pattern).unwrap_or(pattern.len());
        let pattern = CString::new(&pattern[..end]).expect("the pattern was cut at its first NUL");
        #[cfg(target_os = "macos")]
        let cflags = if cflags & REG_EXTENDED == 0 { cflags | REG_ENHANCED } else { cflags };

        let mut preg = Box::new(MaybeUninit::<libc::regex_t>::zeroed());
        // SAFETY: `preg` is writable and the pattern is NUL-terminated.
        let err = unsafe { libc::regcomp(preg.as_mut_ptr(), pattern.as_ptr(), cflags) };
        if err != 0 {
            return Err(error_text(err, preg.as_ptr()));
        }
        // SAFETY: regcomp() succeeded, so the structure is initialized.
        Ok(Regex { preg: unsafe { preg.assume_init() } })
    }

    /// `regexec_buf()`. Fills `pmatch`, which must not be empty, with the
    /// match and its groups, and returns whether there was a match.
    pub fn exec_buf(&self, buf: &[u8], pmatch: &mut [Option<RegMatch>], eflags: i32) -> bool {
        self.try_exec_buf(buf, pmatch, eflags) == Ok(true)
    }

    /// Like [`Regex::exec_buf`], but tells errors, such as text that is not
    /// valid in the locale, from missing matches.
    pub fn try_exec_buf(&self, buf: &[u8], pmatch: &mut [Option<RegMatch>], eflags: i32) -> Result<bool, i32> {
        const MAX_GROUPS: usize = 32;
        assert!(!pmatch.is_empty() && pmatch.len() <= MAX_GROUPS);
        // SAFETY: regmatch_t consists of integers, for which zero is valid.
        let mut raw: [libc::regmatch_t; MAX_GROUPS] = unsafe { std::mem::zeroed() };
        raw[0].rm_eo = buf.len() as libc::regoff_t;
        // SAFETY: the expression is compiled, REG_STARTEND limits the access
        // to `buf`, and `raw` has room for `pmatch.len()` entries.
        let ret = unsafe {
            libc::regexec(&*self.preg, buf.as_ptr().cast(), pmatch.len(), raw.as_mut_ptr(), eflags | REG_STARTEND)
        };
        match ret {
            0 => {}
            libc::REG_NOMATCH => return Ok(false),
            err => return Err(err),
        }
        for (dst, src) in pmatch.iter_mut().zip(&raw) {
            *dst = (src.rm_so >= 0).then_some(RegMatch { start: src.rm_so as usize, end: src.rm_eo as usize });
        }
        Ok(true)
    }

    pub fn is_match(&self, buf: &[u8]) -> bool {
        self.exec_buf(buf, &mut [None], 0)
    }
}

impl Drop for Regex {
    fn drop(&mut self) {
        // SAFETY: the structure was initialized by regcomp() and is freed once.
        unsafe { libc::regfree(&mut *self.preg) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_are_limited_to_the_buffer() {
        let re = Regex::new(b"a(b)?(c*)$", REG_EXTENDED).unwrap();
        let mut m = [None; 3];
        assert!(re.exec_buf(&b"xaccZZ"[..4], &mut m, 0));
        assert_eq!(m, [Some(RegMatch { start: 1, end: 4 }), None, Some(RegMatch { start: 2, end: 4 })]);
        assert!(!re.is_match(b"xacZ"));
        assert!(Regex::new(b"(", REG_EXTENDED).is_err());
    }

    #[test]
    fn basic_expressions_support_alternation() {
        assert!(Regex::new(br"^\(foo\|bar\)$", 0).unwrap().is_match(b"bar"));
    }
}
