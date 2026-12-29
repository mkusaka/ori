//! Perl-compatible regular expressions, through PCRE2 like upstream.

/// In proofs, functions that stand for those of PCRE2.
#[cfg(kani)]
use crate::proofs::pcre2_sys;
use crate::regex::RegMatch;
use pcre2_sys::*;
use std::ptr::{NonNull, null, null_mut};
use std::sync::{Arc, OnceLock};

fn error_message(error: i32) -> Vec<u8> {
    let mut buf = [0u8; 256];
    // SAFETY: the buffer is writable for the given length.
    unsafe { pcre2_get_error_message_8(error, buf.as_mut_ptr(), buf.len()) };
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    buf[..len].to_vec()
}

/// The handles that PCRE2 allocates for a compiled pattern. They are not
/// modified while matching.
struct Code {
    code: NonNull<pcre2_code_8>,
    compile_context: *mut pcre2_compile_context_8,
    tables: *const u8,
}

// SAFETY: compiled patterns, their tables and contexts are read-only after
// creation, and PCRE2 allows any number of threads to use them.
unsafe impl Send for Code {}
// SAFETY: as above.
unsafe impl Sync for Code {}

impl Drop for Code {
    fn drop(&mut self) {
        // SAFETY: each handle was allocated by PCRE2 with its default memory
        // functions or is null, and is freed once.
        unsafe {
            pcre2_compile_context_free_8(self.compile_context);
            pcre2_code_free_8(self.code.as_ptr());
            pcre2_maketables_free_8(null_mut(), self.tables);
        }
    }
}

struct MatchData(NonNull<pcre2_match_data_8>);

// SAFETY: the block has no ties to the thread that allocated it.
unsafe impl Send for MatchData {}

impl MatchData {
    fn new(code: &Code) -> MatchData {
        // SAFETY: the pattern is compiled.
        let data = unsafe { pcre2_match_data_create_from_pattern_8(code.code.as_ptr(), null_mut()) };
        MatchData(NonNull::new(data).unwrap_or_else(|| die!("Couldn't allocate PCRE2 match data")))
    }
}

impl Drop for MatchData {
    fn drop(&mut self) {
        // SAFETY: allocated by PCRE2 and freed once.
        unsafe { pcre2_match_data_free_8(self.0.as_ptr()) };
    }
}

/// A compiled pattern. Clones share the code, but not the memory for matches.
pub(super) struct Pcre2 {
    code: Arc<Code>,
    match_data: MatchData,
    jit_on: bool,
}

impl Clone for Pcre2 {
    fn clone(&self) -> Pcre2 {
        Pcre2 { code: self.code.clone(), match_data: MatchData::new(&self.code), jit_on: self.jit_on }
    }
}

fn jit_functional() -> bool {
    static JIT_WORKING: OnceLock<bool> = OnceLock::new();
    *JIT_WORKING.get_or_init(try_jit)
}

fn try_jit() -> bool {
    // Try to JIT compile a simple pattern to probe if the JIT is
    // working in general. It might fail for systems where creating
    // memory mappings for runtime code generation is restricted.
    let (mut err, mut off) = (0, 0);
    // SAFETY: the pattern has the given length, and the result is checked
    // before use and freed once.
    unsafe {
        let code = pcre2_compile_8(b".".as_ptr(), 1, 0, &mut err, &mut off, null_mut());
        if code.is_null() {
            return false;
        }
        let working = pcre2_jit_compile_8(code, PCRE2_JIT_COMPLETE) == 0;
        pcre2_code_free_8(code);
        working
    }
}

impl Pcre2 {
    /// Returns the message if the pattern is invalid. `locale_tables` makes case
    /// folding of single bytes follow the locale.
    pub(super) fn new(pattern: &[u8], ignore_case: bool, locale_tables: bool, utf: bool) -> Result<Pcre2, Vec<u8>> {
        let mut options = PCRE2_MULTILINE;
        let mut tables = null();
        let mut compile_context = null_mut();
        if ignore_case {
            if locale_tables {
                // SAFETY: null selects the default memory functions; the
                // tables stay alive as long as the pattern.
                unsafe {
                    tables = pcre2_maketables_8(null_mut());
                    compile_context = pcre2_compile_context_create_8(null_mut());
                    pcre2_set_character_tables_8(compile_context, tables);
                }
            }
            options |= PCRE2_CASELESS;
        }
        if utf {
            options |= PCRE2_UTF | PCRE2_UCP | PCRE2_MATCH_INVALID_UTF;
        }

        let (mut error, mut offset) = (0, 0);
        // SAFETY: the pattern has the given length; the context is valid or null.
        let code = unsafe {
            pcre2_compile_8(pattern.as_ptr(), pattern.len(), options, &mut error, &mut offset, compile_context)
        };
        let code = NonNull::new(code).ok_or_else(|| error_message(error))?;
        let code = Code { code, compile_context, tables };
        let match_data = MatchData::new(&code);
        let jit_on = jit_compile(&code, pattern);
        Ok(Pcre2 { code: Arc::new(code), match_data, jit_on })
    }

    pub(super) fn exec(&self, line: &[u8], notbol: bool) -> Option<RegMatch> {
        let flags = if notbol { PCRE2_NOTBOL } else { 0 };
        let (code, data) = (self.code.code.as_ptr(), self.match_data.0.as_ptr());
        let matcher = if self.jit_on { pcre2_jit_match_8 } else { pcre2_match_8 };
        // SAFETY: the subject has the given length, and the match data was
        // created for this pattern. It is not shared: `Pcre2` is not `Sync`.
        let ret = unsafe { matcher(code, line.as_ptr(), line.len(), 0, flags, data, null_mut()) };
        if ret == PCRE2_ERROR_NOMATCH {
            return None;
        }
        if ret < 0 {
            die!(
                "{} failed with error code {}: {}",
                if self.jit_on { "pcre2_jit_match" } else { "pcre2_match" },
                ret,
                crate::usage::b(&error_message(ret))
            );
        }
        // SAFETY: after a match the vector has at least one pair.
        let (start, end) = unsafe {
            let ovector = pcre2_get_ovector_pointer_8(data);
            (*ovector, *ovector.add(1))
        };
        Some(RegMatch { start, end })
    }
}

/// Returns whether to match with the JIT.
fn jit_compile(code: &Code, pattern: &[u8]) -> bool {
    let mut jit_on = 0u32;
    // SAFETY: PCRE2_CONFIG_JIT stores a uint32_t.
    unsafe { pcre2_config_8(PCRE2_CONFIG_JIT, (&raw mut jit_on).cast()) };
    if jit_on == 0 {
        return false;
    }
    // SAFETY: the pattern is compiled and not shared yet.
    let ret = unsafe { pcre2_jit_compile_8(code.code.as_ptr(), PCRE2_JIT_COMPLETE) };
    if ret == PCRE2_ERROR_NOMEMORY && !jit_functional() {
        // Even though pcre2_config(PCRE2_CONFIG_JIT, ...)
        // indicated JIT support, the library might still
        // fail to generate JIT code for various reasons,
        // e.g. when SELinux's 'deny_execmem' or PaX's
        // MPROTECT prevent creating W|X memory mappings.
        //
        // Instead of faling hard, fall back to interpreter
        // mode, just as if the pattern was prefixed with
        // '(*NO_JIT)'.
        return false;
    }
    if ret != 0 {
        let clip = &pattern[..pattern.len().min(64)];
        die!(
            "Couldn't JIT the PCRE2 pattern '{}'{}, got '{}'{}",
            crate::usage::b(crate::cstdlib::c_str(clip)),
            if pattern.len() > 64 { "..." } else { "" },
            ret,
            if jit_functional() { "\nPerhaps prefix (*NO_JIT) to your pattern?" } else { "" }
        );
    }

    // The pcre2_config(PCRE2_CONFIG_JIT, ...) call just
    // tells us whether the library itself supports JIT,
    // but to see whether we're going to be actually using
    // JIT we need to extract PCRE2_INFO_JITSIZE from the
    // pattern *after* we do pcre2_jit_compile() above.
    //
    // This is because if the pattern contains the
    // (*NO_JIT) verb (see pcre2syntax(3))
    // pcre2_jit_compile() will exit early with 0. If we
    // then proceed to call pcre2_jit_match() further down
    // the line instead of pcre2_match() we'll either
    // segfault (pre PCRE 10.31) or run into a fatal error
    // (post PCRE2 10.31)
    let mut jitsize = 0usize;
    // SAFETY: PCRE2_INFO_JITSIZE stores a size_t.
    let ret = unsafe { pcre2_pattern_info_8(code.code.as_ptr(), PCRE2_INFO_JITSIZE, (&raw mut jitsize).cast()) };
    if ret != 0 {
        BUG!("pcre2_pattern_info() failed: {}", ret);
    }
    jitsize != 0
}

/// Harnesses for functions that are private here, see proofs.rs.
#[cfg(kani)]
mod proofs {
    use super::*;
    use crate::proofs::any_memory;
    use crate::proofs::pcre2_sys::open;

    fn no_text(_error: i32) -> Vec<u8> {
        Vec::new()
    }

    fn any_jit() -> bool {
        kani::any()
    }

    /// Of a match that was found, the start and the end are in the line. A line may be of any length.
    fn exec(re: &Pcre2) {
        let line = any_memory(1 << 40);
        let found = re.exec(line, kani::any());
        assert!(found.is_none_or(|m| m.start <= line.len() && m.end <= line.len()), "in the line");
        kani::cover!(found.is_some_and(|m| m.end > 1 << 30), "a match");
        kani::cover!(found.is_none(), "none");
    }

    /// Only for a message.
    fn not_cut(text: &[u8]) -> &[u8] {
        text
    }

    /// For what ends the process, nothing is shown behind it.
    macro_rules! patterns {
        ($($(#[$attr:meta])* fn $name:ident() $body:block)*) => {$(
            #[kani::proof]
            #[kani::stub(crate::usage::die_msg, crate::proofs::reports::ends_msg)]
            #[kani::stub(crate::usage::bug_fl, crate::proofs::reports::ends_bug)]
            #[kani::stub(error_message, no_text)]
            #[kani::stub(jit_functional, any_jit)]
            #[kani::stub(crate::cstdlib::c_str, not_cut)]
            #[kani::unwind(6)]
            $(#[$attr])*
            fn $name() $body
        )*};
    }

    patterns! {
        fn u07_pcre2_pattern() {
            let (ignore_case, locale) = (kani::any(), kani::any());
            if let Ok(re) = Pcre2::new(any_memory(1 << 40), ignore_case, locale, kani::any()) {
                assert!(open().0 == 1 && open().3 == 1, "a pattern with a block for matches");
                kani::cover!(open().2 == 1, "with tables");
                drop(Box::new(re));
                assert!(open() == (0, 0, 0, 0), "all is freed once");
            } else {
                // The only caller terminates here. No Code took ownership on this path.
                // SAFETY: one thread per harness.
                let tables = unsafe { crate::proofs::pcre2_sys::MADE_TABLES };
                assert!(open() == (0, usize::from(ignore_case && locale), usize::from(tables), 0), "handles on failure");
                kani::cover!(open() == (0, 1, 1, 0), "context and tables on failure");
                kani::cover!(true, "refused");
            }
            kani::cover!(true, "the end is reached");
        }

        fn u07_alternate() {
            if let Ok(re) = Pcre2::new(b"x", false, false, false) {
                let other = re.clone();
                assert!(re.match_data.0 != other.match_data.0, "distinct live match blocks");
                assert!(Arc::ptr_eq(&re.code, &other.code));
                let check = |pattern: &Pcre2, line: &[u8]| {
                    let found = pattern.exec(line, kani::any());
                    // SAFETY: only this harness thread writes the observation.
                    let call = unsafe { crate::proofs::pcre2_sys::LAST_MATCH };
                    assert!(call == Some((re.code.code.as_ptr().cast_const(), pattern.match_data.0.as_ptr(), line.as_ptr(), line.len())));
                    assert!(found.is_none_or(|m| m.start <= line.len() && m.end <= line.len()));
                    found.is_some()
                };
                let a = check(&re, b"a");
                let b = check(&other, b"bx");
                let c = check(&re, b"xxx");
                kani::cover!(!a && b && c, "independent results");
                kani::cover!(re.jit_on, "compiled");
                kani::cover!(!re.jit_on, "ordinary");
                if kani::any() {
                    drop(re);
                    assert!(open().0 == 1 && open().3 == 1);
                    drop(other);
                } else {
                    drop(other);
                    assert!(open().0 == 1 && open().3 == 1);
                    drop(re);
                }
                assert!(open() == (0, 0, 0, 0));
            }
            kani::cover!(true, "the end is reached");
        }

        fn u07_pcre2_match() {
            let re = Pcre2::new(b"x", kani::any(), kani::any(), kani::any());
            if let Ok(re) = re {
                exec(&re);
                // The code and the tables stay as long as one of them is there.
                let other = re.clone();
                if kani::any() {
                    drop(re);
                    exec(&other);
                    drop(other);
                } else {
                    drop(other);
                    exec(&re);
                    drop(re);
                }
                assert!(open() == (0, 0, 0, 0), "all is freed once");
            }
            kani::cover!(true, "the end is reached");
        }
    }

    #[kani::proof]
    fn u07_pcre2_jit_is_tried() {
        let works = try_jit();
        assert!(open() == (0, 0, 0, 0), "all is freed once");
        kani::cover!(works, "it works");
        kani::cover!(!works, "it does not");
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(6)]
    fn u07_pcre2_message() {
        let text = error_message(kani::any());
        assert!(text.len() < 4, "up to the NUL");
        kani::cover!(text.len() == 3 && text[2] > 127, "three bytes including a high byte");
        kani::cover!(text.len() == 2, "two bytes");
        kani::cover!(text.is_empty(), "empty message");
        kani::cover!(true, "the end is reached");
    }
}
