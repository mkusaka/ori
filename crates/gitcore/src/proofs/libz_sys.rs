//! Stands for zlib. The functions check what they are given by zlib.h, and do and return whatever it allows. They read and write one byte
//! of each buffer, which may be any, so that Kani checks all of them.

pub use ::libz_sys::*;
use std::ffi::c_char;
use std::ptr::null_mut;

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Inflate,
    Deflate,
}

/// What zlib allocates for a stream.
pub struct State {
    strm: z_streamp,
    pub kind: Kind,
    pub head: gz_headerp,
    pub gzip: bool,
}

/// How many states there are.
static mut OPEN: usize = 0;

pub fn open() -> usize {
    // SAFETY: a harness has one thread.
    unsafe { OPEN }
}

static VERSION: [u8; 4] = *b"1.x\0";
static MESSAGE: [u8; 4] = *b"why\0";

/// The state of a stream, which has to be one that zlib knows, of the right kind and at the place where it was opened. There is none before
/// the stream is opened and after its end, which zlib finds out itself.
///
/// # Safety
/// `strm` points to a stream.
pub unsafe fn state_of(strm: z_streamp) -> *mut State {
    // SAFETY: Kani checks that the pointers are valid.
    unsafe {
        let state: *mut State = (*strm).state.cast();
        assert!(state.is_null() || (*state).strm == strm, "the stream has not moved");
        state
    }
}

unsafe fn state_of_kind(strm: z_streamp, kind: Kind) -> *mut State {
    // SAFETY: as in `state_of`.
    unsafe {
        let state = state_of(strm);
        assert!(state.is_null() || (*state).kind == kind, "a stream of this kind");
        state
    }
}

/// `NULL`, or a string that is never freed.
pub fn any_msg() -> *mut c_char {
    if kani::any() { null_mut() } else { MESSAGE.as_ptr().cast_mut().cast() }
}

unsafe fn init(strm: z_streamp, kind: Kind, version: *const c_char, size: i32) -> i32 {
    assert!(version == VERSION.as_ptr().cast() && size as usize == size_of::<z_stream>(), "the stream of this version");
    // SAFETY: Kani checks that the pointer is valid.
    unsafe {
        let null = |field: *const usize| field.read() == 0;
        assert!(
            null((&raw const (*strm).zalloc).cast()) && null((&raw const (*strm).zfree).cast()),
            "the default allocator"
        );
        assert!((*strm).opaque.is_null(), "the default allocator has no data");
        (*strm).msg = any_msg();
        let status = kani::any();
        (*strm).state = null_mut();
        if status == Z_OK {
            OPEN += 1;
            (*strm).state = Box::into_raw(Box::new(State { strm, kind, head: null_mut(), gzip: false })).cast();
            (*strm).total_in = 0;
            (*strm).total_out = 0;
        }
        status
    }
}

/// Optional caller-side ranges for the two-call proofs. No buffer is dereferenced through these pointers.
pub static mut EXPECTED: Option<(*const u8, usize, *mut u8, usize)> = None;

/// `inflate()` and `deflate()`: any part of the input is used and any part of the output filled, with any result.
unsafe fn work(strm: z_streamp, kind: Kind) -> i32 {
    // SAFETY: Kani checks that the pointers are valid.
    unsafe {
        let state = state_of_kind(strm, kind);
        if state.is_null() {
            return Z_STREAM_ERROR;
        }
        let (avail_in, avail_out) = ((*strm).avail_in, (*strm).avail_out);
        if let Some((src, n, dst, m)) = EXPECTED {
            assert!((*strm).next_in.cast_const() == src && avail_in as usize == n, "current input range");
            assert!((*strm).next_out == dst && avail_out as usize == m, "current output range");
            EXPECTED = None;
        }
        assert!(!(*strm).next_in.is_null() && !(*strm).next_out.is_null(), "there are buffers");
        let (i, o): (u32, u32) = (kani::any(), kani::any());
        if i < avail_in {
            (*strm).next_in.add(i as usize).read();
        }
        if o < avail_out {
            (*strm).next_out.add(o as usize).write(kani::any());
        }
        // Read for the header of gzip.
        let head = (*state).head;
        if !head.is_null() {
            assert!(
                (*head).extra.is_null() && (*head).name.is_null() && (*head).comment.is_null(),
                "a header without texts"
            );
        }
        let (used, made): (u32, u32) = (kani::any_where(|&n| n <= avail_in), kani::any_where(|&n| n <= avail_out));
        (*strm).next_in = (*strm).next_in.add(used as usize);
        (*strm).next_out = (*strm).next_out.add(made as usize);
        (*strm).avail_in -= used;
        (*strm).avail_out -= made;
        (*strm).total_out = (*strm).total_out.wrapping_add(made.into());
        let status = kani::any();
        // It is not always counted then.
        if status != Z_NEED_DICT || kani::any() {
            (*strm).total_in = (*strm).total_in.wrapping_add(used.into());
        }
        (*strm).msg = any_msg();
        status
    }
}

unsafe fn end(strm: z_streamp, kind: Kind) -> i32 {
    // SAFETY: Kani checks that the pointers are valid. The state comes from `init`.
    unsafe {
        let state = state_of_kind(strm, kind);
        if state.is_null() {
            return Z_STREAM_ERROR;
        }
        drop(Box::from_raw(state));
        (*strm).state = null_mut();
        OPEN -= 1;
    }
    // It was not complete; the state is gone all the same.
    if kind == Kind::Deflate && kani::any() { Z_DATA_ERROR } else { Z_OK }
}

unsafe fn reset(strm: z_streamp, kind: Kind) -> i32 {
    // SAFETY: Kani checks that the pointers are valid.
    unsafe {
        if state_of_kind(strm, kind).is_null() {
            return Z_STREAM_ERROR;
        }
        (*strm).total_in = 0;
        (*strm).total_out = 0;
        (*strm).msg = null_mut();
    }
    Z_OK
}

pub unsafe extern "C" fn zlibVersion() -> *const c_char {
    VERSION.as_ptr().cast()
}

pub unsafe extern "C" fn inflateInit2_(strm: z_streamp, _bits: i32, version: *const c_char, size: i32) -> i32 {
    // SAFETY: as for the caller.
    unsafe { init(strm, Kind::Inflate, version, size) }
}

pub unsafe extern "C" fn inflateInit_(strm: z_streamp, version: *const c_char, size: i32) -> i32 {
    // SAFETY: as for the caller.
    unsafe { init(strm, Kind::Inflate, version, size) }
}

#[allow(clippy::too_many_arguments, reason = "as in zlib.h")]
pub unsafe extern "C" fn deflateInit2_(
    strm: z_streamp,
    _level: i32,
    _method: i32,
    bits: i32,
    _memory: i32,
    _strategy: i32,
    version: *const c_char,
    size: i32,
) -> i32 {
    // SAFETY: as for the caller.
    unsafe {
        let status = init(strm, Kind::Deflate, version, size);
        if status == Z_OK {
            (*state_of(strm)).gzip = bits == 31;
        }
        status
    }
}

pub unsafe extern "C" fn deflateInit_(strm: z_streamp, _level: i32, version: *const c_char, size: i32) -> i32 {
    // SAFETY: as for the caller.
    unsafe { init(strm, Kind::Deflate, version, size) }
}

pub unsafe extern "C" fn inflate(strm: z_streamp, _flush: i32) -> i32 {
    // SAFETY: as for the caller.
    unsafe { work(strm, Kind::Inflate) }
}

pub unsafe extern "C" fn deflate(strm: z_streamp, _flush: i32) -> i32 {
    // SAFETY: as for the caller.
    unsafe { work(strm, Kind::Deflate) }
}

pub unsafe extern "C" fn inflateEnd(strm: z_streamp) -> i32 {
    // SAFETY: as for the caller.
    unsafe { end(strm, Kind::Inflate) }
}

pub unsafe extern "C" fn deflateEnd(strm: z_streamp) -> i32 {
    // SAFETY: as for the caller.
    unsafe { end(strm, Kind::Deflate) }
}

pub unsafe extern "C" fn inflateReset(strm: z_streamp) -> i32 {
    // SAFETY: as for the caller.
    unsafe { reset(strm, Kind::Inflate) }
}

pub unsafe extern "C" fn deflateReset(strm: z_streamp) -> i32 {
    // SAFETY: as for the caller.
    unsafe { reset(strm, Kind::Deflate) }
}

pub unsafe extern "C" fn deflateBound(strm: z_streamp, _length: uLong) -> uLong {
    // SAFETY: as for the caller. Without a state, the bound is one for any parameters.
    unsafe { state_of_kind(strm, Kind::Deflate) };
    kani::any()
}

pub unsafe extern "C" fn deflateSetHeader(strm: z_streamp, head: gz_headerp) -> i32 {
    // SAFETY: Kani checks that the pointers are valid.
    unsafe {
        let state = state_of_kind(strm, Kind::Deflate);
        // It is no stream for gzip, or has none at all.
        if state.is_null() || !(*state).gzip {
            return Z_STREAM_ERROR;
        }
        (*state).head = head;
    }
    Z_OK
}

/// The end of the data that came last; it has to come without gaps.
pub static mut SUMMED: *const u8 = std::ptr::null();

unsafe fn sum(data: *const u8, length: uInt) -> uLong {
    let i: uInt = kani::any();
    // SAFETY: Kani checks that the pointers are valid. A harness has one thread.
    unsafe {
        assert!(data == SUMMED, "the next bytes");
        if i < length {
            data.add(i as usize).read();
        }
        SUMMED = data.add(length as usize);
    }
    kani::any::<u32>().into()
}

pub unsafe extern "C" fn crc32(_crc: uLong, data: *const u8, length: uInt) -> uLong {
    // SAFETY: as for the caller.
    unsafe { sum(data, length) }
}

pub unsafe extern "C" fn adler32(_adler: uLong, data: *const u8, length: uInt) -> uLong {
    // SAFETY: as for the caller.
    unsafe { sum(data, length) }
}
