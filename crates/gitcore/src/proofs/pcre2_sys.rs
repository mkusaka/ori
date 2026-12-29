//! Stands for PCRE2. The functions check what they are given by pcre2api(3), and do and return whatever it allows. They read and write one
//! byte of each buffer, which may be any, so that Kani checks all of them.

pub use ::pcre2_sys::*;
use std::ffi::c_void;
use std::ptr::null_mut;

/// The tables are read by the functions that use the pattern.
struct Code {
    tables: *const u8,
    /// Any subject may be given to `pcre2_jit_match()`.
    checked: bool,
    jit: bool,
}

struct Context {
    tables: *const u8,
}

struct MatchData {
    code: *const Code,
    ovector: [usize; 2],
}

/// How many patterns, contexts, tables and blocks for matches there are.
static mut OPEN: [usize; 4] = [0; 4];

pub fn open() -> (usize, usize, usize, usize) {
    // SAFETY: a harness has one thread.
    let open = unsafe { OPEN };
    (open[0], open[1], open[2], open[3])
}

fn allocate<T>(kind: usize, value: T) -> *mut T {
    // SAFETY: a harness has one thread.
    unsafe { OPEN[kind] += 1 };
    Box::into_raw(Box::new(value))
}

/// Does nothing for `NULL`, as documented for each of them.
unsafe fn free<T>(kind: usize, value: *mut T) {
    if !value.is_null() {
        // SAFETY: Kani checks that the pointer is one of `allocate` and was not freed before.
        unsafe {
            drop(Box::from_raw(value));
            OPEN[kind] -= 1;
        }
    }
}

unsafe fn read_any(data: *const u8, length: usize) {
    let i: usize = kani::any();
    if i < length {
        // SAFETY: Kani checks that the pointer is valid.
        unsafe { data.add(i).read() };
    }
}

pub unsafe extern "C" fn pcre2_config_8(what: u32, place: *mut c_void) -> i32 {
    assert!(what == PCRE2_CONFIG_JIT, "a number of 32 bits");
    if kani::any() {
        return PCRE2_ERROR_BADOPTION;
    }
    // SAFETY: Kani checks that the pointer is valid.
    unsafe { place.cast::<u32>().write(kani::any_where(|&jit| jit <= 1)) };
    0
}

pub static mut MADE_TABLES: bool = false;

pub unsafe extern "C" fn pcre2_maketables_8(general: *mut pcre2_general_context_8) -> *const u8 {
    assert!(general.is_null(), "the default memory functions");
    if kani::any() {
        return null_mut();
    }
    // SAFETY: one thread per harness.
    unsafe { MADE_TABLES = true };
    allocate(2, kani::any::<u8>())
}

pub unsafe extern "C" fn pcre2_maketables_free_8(general: *mut pcre2_general_context_8, tables: *const u8) {
    assert!(general.is_null(), "the default memory functions");
    // SAFETY: as for the caller.
    unsafe { free(2, tables.cast_mut()) };
}

/// There is memory for a context.
pub unsafe extern "C" fn pcre2_compile_context_create_8(
    general: *mut pcre2_general_context_8,
) -> *mut pcre2_compile_context_8 {
    assert!(general.is_null(), "the default memory functions");
    allocate(1, Context { tables: null_mut() }).cast()
}

pub unsafe extern "C" fn pcre2_compile_context_free_8(context: *mut pcre2_compile_context_8) {
    // SAFETY: as for the caller.
    unsafe { free(1, context.cast::<Context>()) };
}

pub unsafe extern "C" fn pcre2_set_character_tables_8(context: *mut pcre2_compile_context_8, tables: *const u8) -> i32 {
    // SAFETY: Kani checks that the pointer is valid.
    unsafe { (*context.cast::<Context>()).tables = tables };
    0
}

/// A pattern that turns on UTF by itself is not part of this.
pub unsafe extern "C" fn pcre2_compile_8(
    pattern: PCRE2_SPTR8,
    length: usize,
    options: u32,
    error: *mut i32,
    offset: *mut usize,
    context: *mut pcre2_compile_context_8,
) -> *mut pcre2_code_8 {
    // SAFETY: Kani checks that the pointers are valid.
    unsafe {
        read_any(pattern, length);
        let tables = if context.is_null() { null_mut() } else { (*context.cast::<Context>()).tables };
        read_any(tables, usize::from(!tables.is_null()));
        error.write(kani::any());
        offset.write(kani::any());
        if kani::any() {
            return null_mut();
        }
        let checked = options & PCRE2_UTF == 0 || options & PCRE2_MATCH_INVALID_UTF != 0;
        allocate(0, Code { tables, checked, jit: false }).cast()
    }
}

pub unsafe extern "C" fn pcre2_code_free_8(code: *mut pcre2_code_8) {
    // SAFETY: as for the caller.
    unsafe { free(0, code.cast::<Code>()) };
}

pub unsafe extern "C" fn pcre2_jit_compile_8(code: *mut pcre2_code_8, options: u32) -> i32 {
    assert!(options == PCRE2_JIT_COMPLETE, "for whole matches");
    // SAFETY: Kani checks that the pointers are valid.
    unsafe {
        let code: *mut Code = code.cast();
        read_any((*code).tables, usize::from(!(*code).tables.is_null()));
        let result = kani::any();
        // It is also 0 if the pattern does not want it.
        (*code).jit = result == 0 && kani::any();
        result
    }
}

pub unsafe extern "C" fn pcre2_pattern_info_8(code: *const pcre2_code_8, what: u32, place: *mut c_void) -> i32 {
    assert!(what == PCRE2_INFO_JITSIZE, "a size");
    // SAFETY: Kani checks that the pointers are valid.
    unsafe {
        let jit = (*code.cast::<Code>()).jit;
        if kani::any() {
            return PCRE2_ERROR_BADOPTION;
        }
        place.cast::<usize>().write(kani::any_where(|&size| (size != 0) == jit));
    }
    0
}

pub unsafe extern "C" fn pcre2_match_data_create_from_pattern_8(
    code: *const pcre2_code_8,
    general: *mut pcre2_general_context_8,
) -> *mut pcre2_match_data_8 {
    assert!(general.is_null(), "the memory functions of the pattern");
    let code: *const Code = code.cast();
    // SAFETY: Kani checks that the pointer is valid.
    unsafe { (&raw const (*code).jit).read() };
    if kani::any() { null_mut() } else { allocate(3, MatchData { code, ovector: kani::any() }).cast() }
}

/// It does not look at the pattern, which may be gone.
pub unsafe extern "C" fn pcre2_match_data_free_8(data: *mut pcre2_match_data_8) {
    // SAFETY: as for the caller.
    unsafe { free(3, data.cast::<MatchData>()) };
}

/// Identities only; observers never dereference pointers from a previous call.
pub static mut LAST_MATCH: Option<(*const pcre2_code_8, *mut pcre2_match_data_8, PCRE2_SPTR8, usize)> = None;

unsafe fn any_match(
    code: *const Code,
    subject: PCRE2_SPTR8,
    length: usize,
    start: usize,
    options: u32,
    data: *mut MatchData,
) -> i32 {
    assert!(start <= length && options & !PCRE2_NOTBOL == 0, "a start and options for matches");
    // SAFETY: Kani checks that the pointers are valid.
    unsafe {
        LAST_MATCH = Some((code.cast(), data.cast(), subject, length));
        assert!((*data).code == code, "a block for this pattern");
        read_any((*code).tables, usize::from(!(*code).tables.is_null()));
        read_any(subject, length);
        let result = kani::any();
        if result >= 0 {
            (*data).ovector = [kani::any_where(|&n| n <= length), kani::any_where(|&n| n <= length)];
        }
        result
    }
}

pub unsafe extern "C" fn pcre2_match_8(
    code: *const pcre2_code_8,
    subject: PCRE2_SPTR8,
    length: usize,
    start: usize,
    options: u32,
    data: *mut pcre2_match_data_8,
    context: *mut pcre2_match_context_8,
) -> i32 {
    assert!(context.is_null(), "no context");
    // SAFETY: as for the caller.
    unsafe { any_match(code.cast(), subject, length, start, options, data.cast()) }
}

pub unsafe extern "C" fn pcre2_jit_match_8(
    code: *const pcre2_code_8,
    subject: PCRE2_SPTR8,
    length: usize,
    start: usize,
    options: u32,
    data: *mut pcre2_match_data_8,
    context: *mut pcre2_match_context_8,
) -> i32 {
    assert!(context.is_null(), "no context");
    // SAFETY: Kani checks that the pointers are valid.
    unsafe {
        let code: *const Code = code.cast();
        assert!((*code).jit, "there is machine code");
        assert!((*code).checked, "any subject is allowed");
        any_match(code, subject, length, start, options, data.cast())
    }
}

pub unsafe extern "C" fn pcre2_get_ovector_pointer_8(data: *mut pcre2_match_data_8) -> *mut usize {
    // SAFETY: Kani checks that the pointers are valid.
    unsafe { (&raw mut (*data.cast::<MatchData>()).ovector).cast() }
}

/// A text of any length below 4, or what fits of it. What is behind the NUL is any.
pub unsafe extern "C" fn pcre2_get_error_message_8(_error: i32, buffer: *mut PCRE2_UCHAR8, length: usize) -> i32 {
    // SAFETY: the caller supplies the buffer and length.
    unsafe { crate::proofs::short_message(buffer, length) as i32 }
}
