//! zlib wrappers to make sure we don't silently miss errors at init time.
//! Ported from git-zlib.c, on top of the system zlib.
//!
//! C keeps the buffer positions in `git_zstream`; here every call takes the
//! remaining input and output and reports how much of each was used.

/// In proofs, functions that stand for those of zlib.
#[cfg(kani)]
use crate::proofs::libz_sys;
use crate::usage::set_c_format;
use libz_sys as z;
use std::ffi::CStr;
use std::mem::{MaybeUninit, size_of};

pub use libz_sys::{
    Z_BEST_COMPRESSION, Z_BEST_SPEED, Z_BUF_ERROR, Z_DATA_ERROR, Z_DEFAULT_COMPRESSION, Z_FINISH, Z_FULL_FLUSH,
    Z_MEM_ERROR, Z_NEED_DICT, Z_NO_COMPRESSION, Z_NO_FLUSH, Z_OK, Z_STREAM_END, Z_STREAM_ERROR, Z_SYNC_FLUSH,
};

fn zerr_to_string(status: i32) -> &'static str {
    match status {
        Z_MEM_ERROR => "out of memory",
        z::Z_VERSION_ERROR => "wrong version",
        Z_NEED_DICT => "needs dictionary",
        Z_DATA_ERROR => "data stream error",
        Z_STREAM_ERROR => "stream consistency error",
        _ => "unknown error",
    }
}

/// avail_in and avail_out in zlib are counted in uInt, which typically
/// limits the size of the buffer we can use to 4GB when interacting
/// with zlib in a single call to inflate/deflate.
const ZLIB_BUF_MAX: usize = 1024 * 1024 * 1024; // 1GB

fn zlib_buf_cap(len: usize) -> z::uInt {
    len.min(ZLIB_BUF_MAX) as z::uInt
}

/// The result of one [`GitZstream::inflate`] or [`GitZstream::deflate`] call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub struct ZIo {
    /// The zlib status: `Z_OK`, `Z_STREAM_END`, `Z_BUF_ERROR` (more input or
    /// room for output is needed) or an error, which has been reported.
    pub status: i32,
    /// How far `next_in` advanced.
    pub consumed: usize,
    /// How far `next_out` advanced.
    pub produced: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Inflate,
    Deflate,
    Ended,
}

/// `git_zstream`: a compression or decompression stream.
pub struct GitZstream {
    /// Boxed because zlib's state points back to it. zlib's `z_stream` has
    /// nullable function pointers, which its Rust declaration does not admit,
    /// so it is only accessed through raw pointers.
    strm: Box<MaybeUninit<z::z_stream>>,
    /// Kept alive for zlib, which reads it when writing the gzip header.
    gzhead: Option<Box<MaybeUninit<z::gz_header>>>,
    mode: Mode,
    total_in: usize,
    total_out: usize,
}

// SAFETY: a zlib stream owns its state and is not tied to a thread.
unsafe impl Send for GitZstream {}

impl GitZstream {
    fn new(mode: Mode, name: &str, init: impl FnOnce(z::z_streamp, i32) -> i32) -> GitZstream {
        let mut s = GitZstream {
            strm: Box::new(MaybeUninit::zeroed()),
            gzhead: None,
            mode: Mode::Ended,
            total_in: 0,
            total_out: 0,
        };
        let status = init(s.strm.as_mut_ptr(), size_of::<z::z_stream>() as i32);
        if status != Z_OK {
            set_c_format(format_args!("{name}: %s (%s)"));
            die!("{name}: {} ({})", zerr_to_string(status), s.msg());
        }
        s.mode = mode;
        s
    }

    fn inflate_init_2(name: &str, window_bits: i32) -> GitZstream {
        GitZstream::new(Mode::Inflate, name, |strm, size| {
            // SAFETY: `strm` is a zeroed z_stream of the given size, which
            // selects the default allocator.
            unsafe { z::inflateInit2_(strm, window_bits, z::zlibVersion(), size) }
        })
    }

    /// `git_inflate_init()`: reads the zlib format.
    pub fn inflate_init() -> GitZstream {
        GitZstream::inflate_init_2("inflateInit", 15)
    }

    /// `git_inflate_init_gzip_only()`
    pub fn inflate_init_gzip_only() -> GitZstream {
        // Use default 15 bits, +16 is to accept only gzip and to
        // yield Z_DATA_ERROR when fed zlib format.
        GitZstream::inflate_init_2("inflateInit2", 15 + 16)
    }

    fn deflate_init_2(name: &str, level: i32, window_bits: i32) -> GitZstream {
        GitZstream::new(Mode::Deflate, name, |strm, size| {
            // SAFETY: as in inflate_init_2().
            unsafe {
                z::deflateInit2_(
                    strm,
                    level,
                    z::Z_DEFLATED,
                    window_bits,
                    8,
                    z::Z_DEFAULT_STRATEGY,
                    z::zlibVersion(),
                    size,
                )
            }
        })
    }

    /// `git_deflate_init()`: writes the zlib format.
    pub fn deflate_init(level: i32) -> GitZstream {
        // deflateInit() uses the same parameters as Git's other variants.
        GitZstream::deflate_init_2("deflateInit", level, 15)
    }

    /// `git_deflate_init_gzip()`
    pub fn deflate_init_gzip(level: i32) -> GitZstream {
        // Use default 15 bits, +16 is to generate gzip header/trailer
        // instead of the zlib wrapper.
        GitZstream::deflate_init_2("deflateInit2", level, 15 + 16)
    }

    /// `git_deflate_init_raw()`
    pub fn deflate_init_raw(level: i32) -> GitZstream {
        // Use default 15 bits, negate the value to get raw compressed
        // data without zlib header and trailer.
        GitZstream::deflate_init_2("deflateInit2", level, -15)
    }

    /// `deflateSetHeader()` with only the OS field set, as archive-tar.c does
    /// for reproducible output. Must precede the first [`Self::deflate`] call
    /// of a gzip stream.
    pub fn set_gzip_header_os(&mut self, os: i32) {
        let mut head = Box::new(MaybeUninit::<z::gz_header>::zeroed());
        let strm = self.strm.as_mut_ptr();
        // SAFETY: zero is valid for all fields of a gz_header, it stays alive
        // in `self` as long as the stream, and `strm` is an open stream or
        // has a NULL state, which zlib rejects.
        let status = unsafe {
            (*head.as_mut_ptr()).os = os;
            z::deflateSetHeader(strm, head.as_mut_ptr())
        };
        if status != Z_OK {
            BUG!("deflateSetHeader() called too late");
        }
        self.gzhead = Some(head);
    }

    /// Number of bytes read since the initialization or the last reset.
    pub fn total_in(&self) -> usize {
        self.total_in
    }

    /// Number of bytes written since the initialization or the last reset.
    pub fn total_out(&self) -> usize {
        self.total_out
    }

    fn msg(&self) -> String {
        // SAFETY: zlib sets `msg` to NULL or to a NUL-terminated string.
        unsafe {
            let msg = (*self.strm.as_ptr()).msg;
            if msg.is_null() { "no message".into() } else { CStr::from_ptr(msg).to_string_lossy().into_owned() }
        }
    }

    /// The loop of `git_inflate()` and `git_deflate()`.
    fn run(
        &mut self,
        name: &str,
        func: unsafe extern "C" fn(z::z_streamp, i32) -> i32,
        input: &[u8],
        output: &mut [u8],
        flush: i32,
    ) -> ZIo {
        let strm = self.strm.as_mut_ptr();
        let (mut consumed, mut produced) = (0, 0);
        let status = loop {
            let (next_in, next_out) = (&input[consumed..], &mut output[produced..]);
            let (avail_in, avail_out) = (zlib_buf_cap(next_in.len()), zlib_buf_cap(next_out.len()));
            // Never say Z_FINISH unless we are feeding everything
            let flush = if avail_in as usize != next_in.len() { Z_NO_FLUSH } else { flush };

            // SAFETY: `strm` is initialized or has a NULL state, which zlib
            // rejects. zlib does not write to `next_in`, and the lengths are
            // within the slices.
            let (status, in_left, out_left, z_total_in, z_total_out) = unsafe {
                (*strm).next_in = next_in.as_ptr().cast_mut();
                (*strm).next_out = next_out.as_mut_ptr();
                (*strm).total_in = self.total_in as z::uLong;
                (*strm).total_out = self.total_out as z::uLong;
                (*strm).avail_in = avail_in;
                (*strm).avail_out = avail_out;
                let status = func(strm, flush);
                (status, (*strm).avail_in, (*strm).avail_out, (*strm).total_in, (*strm).total_out)
            };
            if status == Z_MEM_ERROR {
                set_c_format(format_args!("{name}: out of memory"));
                die!("{name}: out of memory");
            }

            let (bytes_in, bytes_out) = ((avail_in - in_left) as usize, (avail_out - out_left) as usize);
            consumed += bytes_in;
            produced += bytes_out;
            self.total_in += bytes_in;
            self.total_out += bytes_out;
            // zlib's total_out/total_in are uLong which may wrap for >4GB.
            // We track our own totals and verify only the low bits match.
            if z_total_out != self.total_out as z::uLong {
                BUG!("total_out mismatch");
            }
            // zlib does not update total_in when it returns Z_NEED_DICT,
            // causing a mismatch here. Skip the sanity check in that case.
            if status != Z_NEED_DICT && z_total_in != self.total_in as z::uLong {
                BUG!("total_in mismatch");
            }

            // Let zlib work another round, while we can still
            // make progress.
            if produced < output.len() && out_left == 0 && (status == Z_OK || status == Z_BUF_ERROR) {
                continue;
            }
            break status;
        };

        // Z_BUF_ERROR: normal, needs more space in the output buffer
        if !matches!(status, Z_BUF_ERROR | Z_OK | Z_STREAM_END) {
            set_c_format(format_args!("{name}: %s (%s)"));
            error!("{name}: {} ({})", zerr_to_string(status), self.msg());
        }
        ZIo { status, consumed, produced }
    }

    /// `git_inflate()`
    pub fn inflate(&mut self, input: &[u8], output: &mut [u8], flush: i32) -> ZIo {
        assert!(self.mode != Mode::Deflate, "inflate() on a compression stream");
        self.run("inflate", z::inflate, input, output, flush)
    }

    /// `git_deflate()`
    pub fn deflate(&mut self, input: &[u8], output: &mut [u8], flush: i32) -> ZIo {
        assert!(self.mode != Mode::Inflate, "deflate() on a decompression stream");
        self.run("deflate", z::deflate, input, output, flush)
    }

    /// `git_deflate_bound()`
    pub fn deflate_bound(&mut self, size: usize) -> usize {
        assert!(self.mode != Mode::Inflate, "deflate_bound() on a decompression stream");
        // SAFETY: `strm` is a compression stream or has a NULL state, for
        // which zlib returns a conservative value.
        unsafe { z::deflateBound(self.strm.as_mut_ptr(), size as z::uLong) as usize }
    }

    fn end(&mut self) -> i32 {
        let strm = self.strm.as_mut_ptr();
        // SAFETY: the mode tells which kind of state there is to free.
        let status = unsafe {
            match self.mode {
                Mode::Inflate => z::inflateEnd(strm),
                Mode::Deflate => z::deflateEnd(strm),
                Mode::Ended => Z_STREAM_ERROR,
            }
        };
        self.mode = Mode::Ended;
        status
    }

    /// `git_inflate_end()`. Dropping the stream frees it as well.
    pub fn inflate_end(&mut self) {
        assert!(self.mode != Mode::Deflate, "inflate_end() on a compression stream");
        let status = self.end();
        if status != Z_OK {
            error!("inflateEnd: {} ({})", zerr_to_string(status), self.msg());
        }
    }

    /// `git_deflate_end_gently()`, which is the same as `git_deflate_abort()`:
    /// returns the zlib status. `Z_DATA_ERROR` tells that the stream was not
    /// complete.
    pub fn deflate_end_gently(&mut self) -> i32 {
        assert!(self.mode != Mode::Inflate, "deflate_end() on a decompression stream");
        self.end()
    }

    /// `git_deflate_abort()`
    pub fn deflate_abort(&mut self) -> i32 {
        self.deflate_end_gently()
    }

    /// `git_deflate_end()`: reports an error if the stream was not complete.
    pub fn deflate_end(&mut self) {
        let status = self.deflate_end_gently();
        if status != Z_OK {
            error!("deflateEnd: {} ({})", zerr_to_string(status), self.msg());
        }
    }

    /// `inflateReset()` or `deflateReset()`: starts over with the same
    /// parameters. Returns the zlib status.
    pub fn reset(&mut self) -> i32 {
        let strm = self.strm.as_mut_ptr();
        // SAFETY: the mode tells which kind of state there is to reset.
        let status = unsafe {
            match self.mode {
                Mode::Inflate => z::inflateReset(strm),
                Mode::Deflate => z::deflateReset(strm),
                Mode::Ended => Z_STREAM_ERROR,
            }
        };
        if status == Z_OK {
            self.total_in = 0;
            self.total_out = 0;
        }
        status
    }
}

impl Drop for GitZstream {
    fn drop(&mut self) {
        self.end();
    }
}

fn checksum(mut sum: u32, data: &[u8], func: unsafe extern "C" fn(z::uLong, *const u8, z::uInt) -> z::uLong) -> u32 {
    for chunk in data.chunks(ZLIB_BUF_MAX) {
        // SAFETY: the pointer and length describe the readable chunk.
        sum = unsafe { func(z::uLong::from(sum), chunk.as_ptr(), chunk.len() as z::uInt) } as u32;
    }
    sum
}

/// Compresses a buffer at once; `deflate_it()` of diff.c.
pub fn deflate_buffer(data: &[u8], level: i32) -> Vec<u8> {
    let mut stream = GitZstream::deflate_init(level);
    let mut deflated = vec![0; stream.deflate_bound(data.len())];
    let (mut consumed, mut produced) = (0, 0);
    loop {
        let io = stream.deflate(&data[consumed..], &mut deflated[produced..], Z_FINISH);
        consumed += io.consumed;
        produced += io.produced;
        if io.status != Z_OK {
            break;
        }
    }
    stream.deflate_end();
    deflated.truncate(produced);
    deflated
}

/// `crc32()`; start with 0.
pub fn crc32(crc: u32, data: &[u8]) -> u32 {
    checksum(crc, data, z::crc32)
}

/// `adler32()`; start with 1.
pub fn adler32(adler: u32, data: &[u8]) -> u32 {
    checksum(adler, data, z::adler32)
}

/// The version of the zlib library.
pub fn version() -> String {
    // SAFETY: returns a static NUL-terminated string.
    unsafe { std::ffi::CStr::from_ptr(libz_sys::zlibVersion()) }.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text() -> Vec<u8> {
        (0..20_000u32).flat_map(|i| format!("{} ", i * i % 977).into_bytes()).collect()
    }

    /// Runs a stream to its end, with small buffers on both sides.
    fn pump(s: &mut GitZstream, input: &[u8], deflate: bool) -> (Vec<u8>, i32) {
        let (mut out, mut pos) = (Vec::new(), 0);
        loop {
            let end = (pos + 1000).min(input.len());
            let flush = if end == input.len() { Z_FINISH } else { Z_NO_FLUSH };
            let mut buf = [0; 777];
            let io = if deflate {
                s.deflate(&input[pos..end], &mut buf, flush)
            } else {
                s.inflate(&input[pos..end], &mut buf, flush)
            };
            pos += io.consumed;
            out.extend_from_slice(&buf[..io.produced]);
            if io.status != Z_OK && (io.status != Z_BUF_ERROR || (io.consumed == 0 && io.produced == 0)) {
                return (out, io.status);
            }
        }
    }

    #[test]
    fn formats_round_trip() {
        let text = text();
        for (mut deflate, mut inflate, magic) in [
            (GitZstream::deflate_init(Z_BEST_SPEED), GitZstream::inflate_init(), &b"\x78\x01"[..]),
            (GitZstream::deflate_init_gzip(9), GitZstream::inflate_init_gzip_only(), b"\x1f\x8b"),
        ] {
            let bound = deflate.deflate_bound(text.len());
            let (packed, status) = pump(&mut deflate, &text, true);
            assert_eq!(status, Z_STREAM_END);
            assert_eq!((deflate.total_in(), deflate.total_out()), (text.len(), packed.len()));
            assert!(packed.starts_with(magic) && packed.len() <= bound);
            assert_eq!(deflate.deflate_end_gently(), Z_OK);
            assert_eq!(pump(&mut inflate, &packed, false), (text.clone(), Z_STREAM_END));
            assert_eq!(inflate.reset(), Z_OK);
            assert_eq!(pump(&mut inflate, &packed, false), (text.clone(), Z_STREAM_END));
            inflate.inflate_end();
        }
    }

    #[test]
    fn raw_streams_have_no_wrapper() {
        let mut raw = GitZstream::deflate_init_raw(Z_DEFAULT_COMPRESSION);
        let mut wrapped = GitZstream::deflate_init(Z_DEFAULT_COMPRESSION);
        let (raw, _) = pump(&mut raw, &text(), true);
        let (wrapped, _) = pump(&mut wrapped, &text(), true);
        assert_eq!(raw, wrapped[2..wrapped.len() - 4]);
        assert_eq!(wrapped[wrapped.len() - 4..], adler32(1, &text()).to_be_bytes());
    }

    #[test]
    fn gzip_header_os_can_be_set() {
        let mut s = GitZstream::deflate_init_gzip(6);
        s.set_gzip_header_os(3);
        let (out, _) = pump(&mut s, b"x", true);
        assert_eq!(out[..10], *b"\x1f\x8b\x08\0\0\0\0\0\0\x03");
        assert_eq!(out[out.len() - 8..out.len() - 4], crc32(0, b"x").to_le_bytes());
    }

    #[test]
    fn unfinished_and_corrupt_streams_are_detected() {
        let mut s = GitZstream::deflate_init(1);
        let _ = s.deflate(b"abc", &mut [0; 100], Z_NO_FLUSH);
        assert_eq!(s.deflate_abort(), Z_DATA_ERROR);
        assert_eq!(GitZstream::inflate_init().inflate(b"garbage", &mut [0; 9], 0).status, Z_DATA_ERROR);
    }
}

/// Harnesses for functions that are private here, see proofs.rs.
#[cfg(kani)]
mod proofs {
    use super::*;
    use crate::proofs::libz_sys::{Kind, SUMMED, any_msg, open, state_of};
    use crate::proofs::{any_memory, may_die};
    use std::ptr::{null, without_provenance_mut};

    fn no_text(_stream: &GitZstream) -> String {
        String::new()
    }

    /// What holds between two calls: the mode tells which state there is, and a header that zlib refers to is there.
    fn sound(s: &GitZstream) -> bool {
        // SAFETY: Kani checks that the pointers are valid.
        unsafe {
            let state = state_of(s.strm.as_ptr().cast_mut());
            if state.is_null() {
                return s.mode == Mode::Ended;
            }
            let mode = if (*state).kind == Kind::Inflate { Mode::Inflate } else { Mode::Deflate };
            let head = s.gzhead.as_ref().map_or(null(), |head| head.as_ptr());
            // The first byte of a header that is gone could not be read.
            s.mode == mode && (*state).head.cast_const() == head && (head.is_null() || (*head).extra.is_null())
        }
    }

    /// Any stream for which `sound()` holds, whatever was done with it before.
    fn any_stream(mode: Mode) -> GitZstream {
        let gzip = mode != Mode::Inflate && kani::any();
        let mut s = match mode {
            Mode::Inflate => GitZstream::inflate_init(),
            _ if gzip => GitZstream::deflate_init_gzip(1),
            _ => GitZstream::deflate_init(1),
        };
        let strm = s.strm.as_mut_ptr();
        if gzip && kani::any() {
            // As set_gzip_header_os() leaves it, see u06_gzip_header().
            let mut head = Box::new(MaybeUninit::<z::gz_header>::zeroed());
            // SAFETY: the stream was opened just now.
            unsafe { (*state_of(strm)).head = head.as_mut_ptr() };
            s.gzhead = Some(head);
        }
        if mode == Mode::Ended {
            s.end();
        }
        // SAFETY: the stream is there.
        unsafe {
            // They are left from the last call, whose buffers may be gone.
            (*strm).next_in = without_provenance_mut(kani::any());
            (*strm).next_out = without_provenance_mut(kani::any());
            (*strm).avail_in = kani::any();
            (*strm).avail_out = kani::any();
            (*strm).msg = any_msg();
        }
        // Bound the totals at entry, not over an arbitrary sequence of calls.
        s.total_in = kani::any_where(|&n| n < 1 << 62);
        s.total_out = kani::any_where(|&n| n < 1 << 62);
        assert!(sound(&s), "between two calls");
        s
    }

    /// The value may move before it is dropped.
    fn ends(s: GitZstream) {
        assert!(sound(&s), "after the call");
        assert!(open() == usize::from(s.mode != Mode::Ended), "one state at most");
        drop(Box::new(s));
        assert!(open() == 0, "ended once");
    }

    fn run(mode: Mode, deflate: bool) {
        let mut s = any_stream(mode);
        let (input, output) = (any_memory(1 << 40), any_memory(5 << 29));
        let flush = kani::any();
        kani::assume(s.total_in + input.len() < 1 << 62 && s.total_out + output.len() < 1 << 62);
        let io = if deflate { s.deflate(input, output, flush) } else { s.inflate(input, output, flush) };
        assert!(io.consumed <= input.len() && io.produced <= output.len(), "within the buffers");
        assert!(s.total_in < 1 << 62 && s.total_out < 1 << 62, "totals stay in range");
        kani::cover!(io.produced > 2 << 30 || mode == Mode::Ended, "three rounds");
        ends(s);
    }

    fn step(s: &mut GitZstream, input: &[u8], output: &mut [u8]) -> ZIo {
        let (before_in, before_out) = (s.total_in, s.total_out);
        // SAFETY: a single harness thread; the stub checks the ranges before touching them.
        unsafe { z::EXPECTED = Some((input.as_ptr(), input.len(), output.as_mut_ptr(), output.len())) };
        let io = if s.mode == Mode::Inflate {
            s.inflate(input, output, Z_NO_FLUSH)
        } else {
            s.deflate(input, output, Z_NO_FLUSH)
        };
        // SAFETY: one thread, the stream has not been ended.
        unsafe {
            let expected = z::EXPECTED;
            assert!(expected.is_none());
            let raw = s.strm.as_ptr();
            assert!(io.consumed + (*raw).avail_in as usize == input.len());
            assert!(io.produced + (*raw).avail_out as usize == output.len());
            assert!(s.total_in == before_in + io.consumed && s.total_out == before_out + io.produced);
            if io.status != Z_NEED_DICT {
                assert!((*raw).total_in == s.total_in as z::uLong);
            }
        }
        io
    }

    fn sequence(deflate: bool) {
        let mut s = if deflate { GitZstream::deflate_init(1) } else { GitZstream::inflate_init() };
        let second = [0u8; 3];
        let mut out = [0u8; 2];
        let first = {
            let input = Box::new([0u8; 2]);
            let mut output = Box::new([0u8; 3]);
            step(&mut s, &*input, &mut *output)
        };
        let last = step(&mut s, &second, &mut out);
        kani::cover!(
            first.status == Z_OK && last.status == Z_OK && first.produced == 1 && last.consumed == 1,
            "two partial runs"
        );
        // SAFETY: the raw stream is still live, before reset or teardown.
        let counted = unsafe { (*s.strm.as_ptr()).total_in };
        kani::cover!(
            if deflate {
                last.status == Z_BUF_ERROR
            } else {
                last.status == Z_NEED_DICT && counted != s.total_in as z::uLong
            },
            "buffer error on deflate or uncounted dictionary input on inflate"
        );
        let reset: bool = kani::any();
        if !reset {
            s.end();
        }
        let totals = (s.total_in, s.total_out);
        let status = s.reset();
        assert!((status == Z_OK) == reset);
        assert!((s.total_in, s.total_out) == if reset { (0, 0) } else { totals });
        kani::cover!(reset, "reset before drop");
        kani::cover!(!reset, "reset rejected after end");
        ends(s);
    }

    /// What the wrapper does to report an error or to end the process is not part of these.
    macro_rules! streams {
        ($($(#[$attr:meta])* fn $name:ident() $body:block)*) => {may_die! {$(
            #[kani::unwind(4)]
            #[kani::stub(set_c_format, crate::proofs::reports::no_format)]
            #[kani::stub(GitZstream::msg, no_text)]
            $(#[$attr])*
            fn $name() $body
        )*}};
    }

    streams! {
        fn u06_stream_begins() {
            let level = kani::any();
            ends(GitZstream::inflate_init());
            ends(GitZstream::inflate_init_gzip_only());
            ends(GitZstream::deflate_init(level));
            ends(GitZstream::deflate_init_gzip(level));
            ends(GitZstream::deflate_init_raw(level));
            kani::cover!(true, "the end is reached");
        }

        fn u06_inflate() {
            run(Mode::Inflate, false);
            kani::cover!(true, "the end is reached");
        }

        fn u06_deflate() {
            run(Mode::Deflate, true);
            kani::cover!(true, "the end is reached");
        }

        fn u06_inflate_pair() {
            sequence(false);
            kani::cover!(true, "the end is reached");
        }

        fn u06_deflate_pair() {
            sequence(true);
            kani::cover!(true, "the end is reached");
        }

        fn u06_run_after_the_end() {
            run(Mode::Ended, kani::any());
            kani::cover!(true, "the end is reached");
        }

        fn u06_reset_and_end() {
            let mode = if kani::any() { Mode::Inflate } else if kani::any() { Mode::Deflate } else { Mode::Ended };
            let mut s = any_stream(mode);
            let status = s.reset();
            assert!((status == Z_OK) == (mode != Mode::Ended), "nothing is left to reset");
            assert!(sound(&s), "after the call");
            if mode != Mode::Inflate {
                let _ = s.deflate_bound(kani::any());
                assert!(sound(&s), "after the call");
            }
            if kani::any() {
                // The second one finds nothing.
                if mode == Mode::Inflate { s.inflate_end() } else { s.deflate_end() }
                if mode == Mode::Inflate { s.inflate_end() } else { s.deflate_end() }
                assert!(open() == 0, "ended");
            }
            ends(s);
            kani::cover!(true, "the end is reached");
        }
    }

    #[kani::proof]
    #[kani::stub(crate::usage::die_msg, crate::proofs::reports::ends_msg)]
    #[kani::stub(crate::usage::bug_fl, crate::proofs::reports::ends_bug)]
    #[kani::stub(set_c_format, crate::proofs::reports::no_format)]
    #[kani::stub(GitZstream::msg, no_text)]
    fn u06_gzip_header() {
        // It has a header already, or not.
        let mut s = GitZstream::deflate_init_gzip(kani::any());
        // SAFETY: initialization succeeded.
        assert!(unsafe { (*state_of(s.strm.as_mut_ptr())).gzip }, "gzip window bits");
        let again = kani::any();
        if again {
            s.set_gzip_header_os(kani::any());
        }
        let os = kani::any();
        s.set_gzip_header_os(os);
        // SAFETY: Kani checks that the pointers are valid.
        let known = unsafe { (*(*state_of(s.strm.as_mut_ptr())).head).os };
        assert!(known == os, "zlib has the header");
        kani::cover!(again, "replaced header");
        ends(s);
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(12)]
    #[kani::stub(std::ffi::CStr::from_ptr, crate::proofs::from_ptr)]
    #[kani::stub(std::string::String::from_utf8_lossy, crate::proofs::from_ascii)]
    #[kani::stub(crate::usage::die_msg, crate::proofs::reports::ends_msg)]
    #[kani::stub(crate::usage::bug_fl, crate::proofs::reports::ends_bug)]
    #[kani::stub(set_c_format, crate::proofs::reports::no_format)]
    fn u06_message_and_version() {
        let s = any_stream(Mode::Inflate);
        let msg = s.msg();
        assert!(msg == "why" || msg == "no message", "the text");
        assert!(version() == "1.x", "the version");
        kani::cover!(msg == "why", "a message");
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(4)]
    fn u06_checksums() {
        let data = any_memory(5 << 29);
        // SAFETY: a harness has one thread.
        unsafe { SUMMED = data.as_ptr() };
        if kani::any() {
            crc32(kani::any(), data)
        } else {
            adler32(kani::any(), data)
        };
        // SAFETY: as above.
        assert!(unsafe { SUMMED } == data.as_ptr_range().end, "each byte once");
        kani::cover!(data.len() > 2 << 30, "three parts");
        kani::cover!(true, "the end is reached");
    }
}
