//! Safe wrapper around the C library's POSIX regular expressions.

use crate::wrapper::cstr;
use std::mem::MaybeUninit;

pub const EXTENDED: i32 = libc::REG_EXTENDED;
pub const ICASE: i32 = libc::REG_ICASE;
pub const NEWLINE: i32 = libc::REG_NEWLINE;
pub const NOTBOL: i32 = libc::REG_NOTBOL;
/// Same value in glibc, musl-compatible BSD code and macOS.
const REG_STARTEND: i32 = 4;

pub struct Regex(libc::regex_t);

impl std::fmt::Debug for Regex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Regex")
    }
}

/// Start and end offsets; `None` if the group did not participate.
pub type Match = Option<(usize, usize)>;

impl Regex {
    /// `regcomp()`; the error is the text from `regerror()`.
    pub fn new(pattern: &[u8], flags: i32) -> Result<Regex, String> {
        let pattern = cstr(pattern);
        let mut re = MaybeUninit::<libc::regex_t>::zeroed();
        // Upstream enables the enhanced basic syntax on macOS.
        #[cfg(target_os = "macos")]
        let flags = if flags & EXTENDED == 0 { flags | 0o400 } else { flags };
        // SAFETY: `re` is valid for writes and `pattern` is NUL-terminated.
        let err = unsafe { libc::regcomp(re.as_mut_ptr(), pattern.as_ptr(), flags) };
        if err != 0 {
            let mut msg = [0u8; 1024];
            // SAFETY: `re` was passed to regcomp(); `msg` has the given size.
            let n = unsafe { libc::regerror(err, re.as_ptr(), msg.as_mut_ptr().cast(), msg.len()) };
            let n = n.saturating_sub(1).min(msg.len() - 1);
            return Err(String::from_utf8_lossy(&msg[..n]).into_owned());
        }
        // SAFETY: regcomp() succeeded, so `re` is initialized.
        Ok(Regex(unsafe { re.assume_init() }))
    }

    /// `regexec_buf()`: fills `groups` and tells whether `text` matched.
    pub fn exec(&self, text: &[u8], groups: &mut [Match], flags: i32) -> bool {
        let mut pm = vec![libc::regmatch_t { rm_so: -1, rm_eo: -1 }; groups.len().max(1)];
        pm[0].rm_so = 0;
        pm[0].rm_eo = text.len() as libc::regoff_t;
        // An empty slice's pointer may dangle, but no byte of it is read.
        // SAFETY: REG_STARTEND limits the scan to `text`; `pm` has the
        // advertised number of elements.
        let r = unsafe {
            libc::regexec(&self.0, text.as_ptr().cast(), groups.len().max(1), pm.as_mut_ptr(), flags | REG_STARTEND)
        };
        if r != 0 {
            return false;
        }
        for (g, m) in groups.iter_mut().zip(&pm) {
            *g = (m.rm_so >= 0).then_some((m.rm_so as usize, m.rm_eo as usize));
        }
        true
    }

    pub fn is_match(&self, text: &[u8]) -> bool {
        self.exec(text, &mut [], 0)
    }
}

impl Drop for Regex {
    fn drop(&mut self) {
        // SAFETY: initialized by a successful regcomp() and freed only here.
        unsafe { libc::regfree(&mut self.0) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_and_flags() {
        let re = Regex::new(b"(a+)(x)?b", EXTENDED | ICASE).unwrap();
        let mut g = [None; 3];
        assert!(re.exec(b"..AAb..", &mut g, 0));
        assert_eq!(g, [Some((2, 5)), Some((2, 4)), None]);
        assert!(!re.is_match(b""));
        assert!(Regex::new(b"(", EXTENDED).is_err());
    }
}
