//! POSIX regular expressions of the C library. Covers `regcomp()`,
//! compat/regcomp_enhanced.c and `regexec_buf()` of git-compat-util.h.

/// In proofs, functions that stand for those of the system.
#[cfg(kani)]
use self::proofs::libc;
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

/// Harnesses for functions that are private here, see proofs.rs.
#[cfg(kani)]
mod proofs {
    use super::*;
    use crate::proofs::any_memory;

    /// The functions that are used here do what their documentation allows, and check what it asks for.
    pub mod libc {
        use super::super::REG_STARTEND;
        pub use ::libc::*;

        /// What the library allocates for an expression. It is only known in the place where it was compiled.
        struct State {
            place: *const regex_t,
        }

        /// Set by the harnesses that mean this. Any other one that gets here fails, as with a foreign function.
        pub static mut USED: bool = false;

        fn called() {
            // SAFETY: a harness has one thread.
            assert!(unsafe { USED }, "library call that the harness does not replace");
        }

        static mut OPEN: usize = 0;

        pub fn open() -> usize {
            // SAFETY: a harness has one thread.
            unsafe { OPEN }
        }

        unsafe fn state_of(preg: *const regex_t) -> *mut State {
            // SAFETY: Kani checks that the pointers are valid.
            unsafe {
                let state = preg.cast::<*mut State>().read();
                assert!((*state).place == preg, "a compiled expression");
                state
            }
        }

        /// Reads the pattern up to its NUL.
        pub unsafe fn regcomp(preg: *mut regex_t, pattern: *const c_char, _cflags: i32) -> i32 {
            called();
            // SAFETY: Kani checks that the pointers are valid.
            unsafe {
                let mut i = 0;
                while pattern.add(i).read() != 0 {
                    i += 1;
                }
                let result = kani::any();
                if result == 0 {
                    OPEN += 1;
                    preg.cast::<*mut State>().write(Box::into_raw(Box::new(State { place: preg })));
                }
                result
            }
        }

        pub static mut MESSAGE: ([u8; 3], usize) = ([0; 3], 0);

        /// The expression may be one that was not compiled.
        pub unsafe fn regerror(_error: i32, preg: *const regex_t, buffer: *mut c_char, length: usize) -> usize {
            called();
            // SAFETY: Kani checks that the pointers are valid.
            unsafe {
                preg.cast::<u8>().read();
                let len = crate::proofs::short_message(buffer.cast(), length);
                MESSAGE = (buffer.cast::<[u8; 3]>().read(), len);
                len + 1
            }
        }

        /// The text is from the start to the end in the first element. All elements are filled if it matches: with -1, or with a part
        /// of the text.
        pub unsafe fn regexec(
            preg: *const regex_t,
            text: *const c_char,
            count: usize,
            found: *mut regmatch_t,
            eflags: i32,
        ) -> i32 {
            called();
            // SAFETY: Kani checks that the pointers are valid.
            unsafe {
                state_of(preg);
                assert!(eflags & REG_STARTEND != 0, "the text has a length");
                let (start, end) = ((*found).rm_so, (*found).rm_eo);
                assert!(0 <= start && start <= end, "a part of the text");
                let i = kani::any();
                if start <= i && i < end {
                    text.add(i as usize).read();
                }
                let result = kani::any();
                let mut n = 0;
                while n < count {
                    let (from, to) = (kani::any(), kani::any());
                    kani::assume(from == -1 && to == -1 || start <= from && from <= to && to <= end);
                    found.add(n).write(regmatch_t { rm_so: from, rm_eo: to });
                    n += 1;
                }
                result
            }
        }

        pub unsafe fn regfree(preg: *mut regex_t) {
            called();
            // SAFETY: Kani checks that the pointers are valid and that this is the first time.
            unsafe {
                drop(Box::from_raw(state_of(preg)));
                OPEN -= 1;
            }
        }
    }

    fn no_text(_error: i32, _preg: *const libc::regex_t) -> String {
        String::new()
    }

    #[kani::proof]
    #[kani::unwind(6)]
    #[kani::stub(crate::xdiff::xutils::memchr, crate::proofs::memchr)]
    #[kani::stub(error_text, no_text)]
    fn u07_regex_pattern() {
        // SAFETY: the harness has one thread.
        unsafe { libc::USED = true };
        let pattern: [u8; 4] = kani::any();
        let len: usize = kani::any_where(|&len| len <= 4);
        let re = Regex::new(&pattern[..len], kani::any());
        assert!(libc::open() == usize::from(re.is_ok()), "there is an expression");
        kani::cover!(re.is_ok(), "compiled");
        kani::cover!(re.is_err(), "refused");
        // The value may move before it is dropped.
        drop(Box::new(re));
        assert!(libc::open() == 0, "freed once");
        kani::cover!(true, "the end is reached");
    }

    fn matches<const GROUPS: usize>() {
        let Ok(re) = Regex::new(b"x", kani::any()) else { return };
        let re = Box::new(re);
        // What fits into the smallest regoff_t.
        let text = any_memory(i32::MAX as usize);
        let mut found = [None; GROUPS];
        let result = re.try_exec_buf(text, &mut found, kani::any());
        let i: usize = kani::any_where(|&i| i < GROUPS);
        assert!(result == Ok(true) || found[i].is_none(), "only a match is told");
        assert!(found[i].is_none_or(|m| m.start <= m.end && m.end <= text.len()), "in the text");
        kani::cover!(found[i].is_some_and(|m| m.end > 1 << 30), "a match");
        kani::cover!(result == Ok(false), "none");
        kani::cover!(result.is_err(), "an error");
        drop(re);
        assert!(libc::open() == 0, "freed once");
    }

    #[kani::proof]
    #[kani::unwind(34)]
    #[kani::stub(crate::xdiff::xutils::memchr, crate::proofs::memchr)]
    #[kani::stub(error_text, no_text)]
    fn u07_regex_match() {
        // SAFETY: the harness has one thread.
        unsafe { libc::USED = true };
        matches::<1>();
        matches::<32>();
        kani::cover!(true, "the end is reached");
    }

    // U07 checks the slice passed to the safe standard-library conversion, not its implementation.
    #[allow(dead_code, reason = "only named by attributes")]
    fn conversion(text: &[u8]) -> std::borrow::Cow<'_, str> {
        // SAFETY: the harness has one thread.
        let (bytes, len) = unsafe { libc::MESSAGE };
        assert!(text == &bytes[..len], "exact message before conversion");
        std::borrow::Cow::Borrowed("ok")
    }

    #[kani::proof]
    #[kani::unwind(6)]
    #[kani::stub(crate::xdiff::xutils::memchr, crate::proofs::memchr)]
    #[kani::stub(std::string::String::from_utf8_lossy, conversion)]
    fn u07_regex_message() {
        // SAFETY: the harness has one thread.
        unsafe { libc::USED = true };
        // Of an expression that was refused, and of one that was not.
        let text = match Regex::new(b"x", kani::any()) {
            Ok(re) => re.error_text(kani::any()),
            Err(text) => text,
        };
        assert!(text == "ok", "converted message");
        // SAFETY: the harness has one thread.
        let (bytes, len) = unsafe { libc::MESSAGE };
        kani::cover!(len == 3 && bytes[2] > 127, "three bytes including a high byte");
        kani::cover!(len == 2, "two bytes");
        kani::cover!(len == 0, "empty message");
        kani::cover!(true, "the end is reached");
    }
}
