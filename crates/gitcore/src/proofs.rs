//! Harnesses for Kani. The names start with the ID of the property in
//! docs/verification.md; `compat/verify/run.py` runs them.

use crate::ewah::EwahBitmap;
use crate::gettext::{Msg, Translated};
use crate::hash::{HashAlgo, ObjectId};
use crate::hex::{get_oid_hex, hexval, to_hex};
use crate::object::ObjectType;
use crate::object_file::parse_loose_header;
use crate::pack_write::{MAX_PACK_OBJECT_HEADER, encode_in_pack_object_header, encode_ofs_delta};
use crate::packfile::{BadOfsDelta, parse_ofs_delta, unpack_object_header_buffer};
use crate::patch_delta::patch_delta;
use crate::pkt_line::{packet_header, packet_length};
use crate::reftable::record::{get_var_int, put_var_int};
use crate::tree_walk::{TREE_DESC_RAW_MODES, TreeDesc};
use crate::varint::{decode_varint, encode_varint};
use std::fmt;

/// What stands for the functions of `usage` that report something, of which the callers use the result only: the real ones format,
/// translate and trace the message. What ends the process fails the proof.
#[allow(dead_code, reason = "only named by attributes")]
pub(crate) mod reports {
    use crate::gettext::Msg;
    use std::fmt::Arguments;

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
    pub fn bug_fl(_file: &str, _line: u32, _fmt: &str, _args: Arguments<'_>) -> ! {
        panic!("BUG")
    }
}

/// Stands for `gettext::tr_msg()`, which looks the message up in a catalogue.
#[allow(dead_code, reason = "only named by attributes")]
pub(crate) fn tr_msg(_msg: &Msg<'_>) -> Translated {
    Translated(Vec::new())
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

/// Stands for `memchr()` of the C library, by its documentation (T4).
#[allow(dead_code, reason = "only named by attributes")]
fn memchr(c: u8, s: &[u8]) -> Option<usize> {
    let mut i = 0;
    while i < s.len() {
        if s[i] == c {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Stands for `str::from_utf8()`, whose loops over words are slow to follow: text in ASCII is valid (T2), and that it is ASCII is
/// shown here.
#[allow(dead_code, reason = "only named by attributes")]
fn from_utf8(text: &[u8]) -> Result<&str, std::str::Utf8Error> {
    let i: usize = kani::any();
    assert!(i >= text.len() || text[i].is_ascii(), "ASCII");
    // SAFETY: each byte is ASCII, as `i` stands for every position.
    Ok(unsafe { std::str::from_utf8_unchecked(text) })
}

/// More than the longest integer or header, so that each reader stops within it.
const ROOM: usize = 24;

/// The first `n` bytes are `encoded`, and the others are arbitrary.
fn followed_by_anything(encoded: &[u8]) -> [u8; ROOM] {
    let mut buf: [u8; ROOM] = kani::any();
    buf[..encoded.len()].copy_from_slice(encoded);
    buf
}

#[kani::proof]
#[kani::unwind(12)]
fn e01_varint_round_trip() {
    let value: u64 = kani::any();
    let mut encoded = Vec::with_capacity(16);
    let n = encode_varint(value, Some(&mut encoded));
    assert!(n == encoded.len(), "returned length");
    assert!(encode_varint(value, None) == n, "length without a buffer");

    let buf = followed_by_anything(&encoded);
    let end: usize = kani::any_where(|&end| n <= end && end <= ROOM);
    let mut rest = &buf[..end];
    assert!(decode_varint(&mut rest) == value, "value");
    assert!(rest.len() == end - n, "consumed length");
}

#[kani::proof]
#[kani::unwind(12)]
fn e02_varint_decode_is_total() {
    let buf: [u8; ROOM] = kani::any();
    let end: usize = kani::any_where(|&end| end <= ROOM);
    let mut rest = &buf[..end];
    let value = decode_varint(&mut rest);
    let used = end - rest.len();
    assert!(rest.as_ptr() == buf[used..].as_ptr(), "the rest is the end of the input");
    assert!(used <= 10, "longest integer");
    assert!(used > 0 || value == 0, "failure");
    kani::cover!((used == 0) & (end > 10), "overflow");
    kani::cover!((used == 0) & (end == 8), "truncation");
    kani::cover!(used == 10, "longest");
}

reporting! {
    /// The reader refuses sizes from 2^60 on, like the one of C, although the
    /// writer accepts them.
    #[kani::unwind(12)]
    fn e03_pack_object_header_round_trip() {
        let ty: i32 = kani::any_where(|ty| (1..=7).contains(ty));
        let size: u64 = kani::any();
        let mut hdr = [0; MAX_PACK_OBJECT_HEADER];
        let n = encode_in_pack_object_header(&mut hdr, ty, size);

        let buf = followed_by_anything(&hdr[..n]);
        let end: usize = kani::any_where(|&end| n <= end && end <= ROOM);
        let got = unpack_object_header_buffer(&buf[..end]);
        if size < 1 << 60 {
            assert!(got == (ty, size as usize, n), "type, size and length");
        } else {
            assert!(got == (ty, 0, 0), "refused");
        }
    }
}

reporting! {
    #[kani::unwind(12)]
    fn e04_pack_object_header_is_total() {
        let buf: [u8; ROOM] = kani::any();
        let end: usize = kani::any_where(|&end| 1 <= end && end <= ROOM);
        let (ty, size, used) = unpack_object_header_buffer(&buf[..end]);
        assert!((0..=7).contains(&ty), "type");
        assert!(used <= end, "consumed length");
        assert!(used <= 9, "longest header");
        if used == 0 {
            assert!(size == 0, "size after a failure");
        } else {
            assert!(buf[..used - 1].iter().all(|c| c & 0x80 != 0) && buf[used - 1] & 0x80 == 0, "end of the header");
        }
        kani::cover!((used == 0) & (end > 10), "too large");
        kani::cover!((used == 0) & (end < 9), "truncated");
    }
}

#[kani::proof]
#[kani::unwind(12)]
fn e05_ofs_delta_round_trip() {
    let delta: i64 = kani::any_where(|&delta| delta > 0);
    let base: i64 = kani::any_where(|&base| 0 < base && base < delta);
    let mut buf = [0; MAX_PACK_OBJECT_HEADER];
    let encoded = encode_ofs_delta(delta - base, &mut buf);
    let mut used = 0;
    let got = parse_ofs_delta(delta, || {
        used += 1;
        encoded[used - 1]
    });
    assert!(got == Ok(base), "base");
    assert!(used == encoded.len(), "consumed length");
}

/// There is no 11th byte, so that asking for it would fail.
#[kani::proof]
#[kani::unwind(12)]
fn e06_ofs_delta_is_total() {
    let delta: i64 = kani::any_where(|&delta| delta >= 0);
    let buf: [u8; 10] = kani::any();
    let mut used = 0;
    let got = parse_ofs_delta(delta, || {
        used += 1;
        buf[used - 1]
    });
    if let Ok(base) = got {
        assert!(0 < base && base < delta, "the base precedes the delta");
    }
    kani::cover!(got == Err(BadOfsDelta::Overflow), "overflow");
    kani::cover!(got == Err(BadOfsDelta::OutOfBound), "out of bound");
    kani::cover!(got.is_ok(), "valid");
}

#[kani::proof]
#[kani::unwind(26)]
fn e07_reftable_varint_round_trip() {
    let value: u64 = kani::any();
    let before: [u8; ROOM] = kani::any();
    let mut buf = before;
    let room: usize = kani::any_where(|&room| room <= ROOM);
    match put_var_int(&mut buf[..room], value) {
        Ok(n) => {
            let end: usize = kani::any_where(|&end| n <= end && end <= ROOM);
            assert!(matches!(get_var_int(&buf[..end]), Ok(got) if got == (value, n)), "value and length");
            assert!(buf[n..] == before[n..], "the bytes behind the integer");
        }
        Err(_) => assert!(room < 10 && buf == before, "nothing is written"),
    }
}

#[kani::proof]
#[kani::unwind(12)]
fn e08_reftable_varint_is_total() {
    let buf: [u8; ROOM] = kani::any();
    let end: usize = kani::any_where(|&end| end <= ROOM);
    let got = get_var_int(&buf[..end]);
    if let Ok((_, n)) = got {
        assert!(1 <= n && n <= end && n <= 10, "consumed length");
    }
    kani::cover!(got.is_err() & (end > 10), "overflow");
    kani::cover!(got.is_err() & (end == 8), "truncation");
}

#[kani::proof]
#[kani::unwind(6)]
fn e17_packet_length() {
    let size: usize = kani::any_where(|&size| size <= 0xffff);
    assert!(packet_length(&packet_header(size)) == Some(size), "round trip");

    let any: [u8; 4] = kani::any();
    let digits = any.iter().all(u8::is_ascii_hexdigit);
    assert!(packet_length(&any).is_some() == digits, "accepts hex digits only");
    assert!(packet_length(&any).is_none_or(|size| size <= 0xffff), "range");
}

/// The largest input for a tree entry: a mode, a name and a hash.
const TREE_ROOM: usize = 48;

/// An entry is returned only if it lies in the buffer, with a name that is not empty and has no NUL.
fn tree_entry(algo: HashAlgo) {
    let buf: [u8; TREE_ROOM] = kani::any();
    let end: usize = kani::any_where(|&end| end <= TREE_ROOM);
    let flags = if kani::any() { TREE_DESC_RAW_MODES } else { 0 };
    let desc = TreeDesc::new_gently(algo, &buf[..end], flags);
    if let Some(entry) = desc.as_ref().and_then(|desc| desc.entry()) {
        let start = entry.path.as_ptr() as usize - buf.as_ptr() as usize;
        let len = entry.path.len();
        assert!(len > 0, "a name");
        assert!(start >= 2 && buf[start - 1] == b' ', "the name follows the mode");
        assert!(buf[start + len] == 0, "the name ends with a NUL");
        assert!(start + len + 1 + algo.rawsz() <= end, "the hash is in the buffer");
        let i: usize = kani::any_where(|&i| i < len);
        assert!(buf[start + i] != 0, "no NUL within the name");
        let i: usize = kani::any_where(|&i| i < algo.rawsz());
        assert!(entry.oid.raw()[i] == buf[start + len + 1 + i], "the hash");
    }
    kani::cover!(desc.is_none(), "refused");
    kani::cover!(desc.is_some_and(|desc| desc.entry().is_some_and(|entry| entry.path.len() > 1)), "an entry");
}

reporting! {
    #[kani::unwind(50)]
    #[kani::stub(crate::xdiff::xutils::memchr, memchr)]
    fn e09_tree_entry_sha1() {
        tree_entry(HashAlgo::Sha1);
    }
}

reporting! {
    #[kani::unwind(50)]
    #[kani::stub(crate::xdiff::xutils::memchr, memchr)]
    fn e09_tree_entry_sha256() {
        tree_entry(HashAlgo::Sha256);
    }
}

fn hex(algo: HashAlgo) {
    let raw: [u8; 32] = kani::any();
    let mut text = [0; 64];
    let size = algo.hexsz();
    assert!(to_hex(&raw[..algo.rawsz()], &mut text).len() == size, "length of the text");
    let oid = get_oid_hex(&text[..size], algo);
    let i: usize = kani::any_where(|&i| i < algo.rawsz());
    assert!(oid.is_some_and(|oid: ObjectId| oid.raw()[i] == raw[i] && oid.algo() == algo), "round trip");
}

fn not_hex(algo: HashAlgo) {
    let size = algo.hexsz();
    let any: [u8; 64] = kani::any();
    let end: usize = kani::any_where(|&end| end <= 64);
    let accepted = get_oid_hex(&any[..end], algo).is_some();
    if accepted {
        let i: usize = kani::any_where(|&i| i < size);
        assert!(end >= size && any[i].is_ascii_hexdigit(), "refuses anything else than hex digits");
    }
    kani::cover!(accepted, "accepted");
    kani::cover!(!accepted & (end == 64), "refused");
}

#[kani::proof]
#[kani::unwind(34)]
#[kani::stub(std::str::from_utf8, from_utf8)]
fn e27_hex_sha1() {
    hex(HashAlgo::Sha1);
}

#[kani::proof]
#[kani::unwind(34)]
#[kani::stub(std::str::from_utf8, from_utf8)]
fn e27_hex_sha256() {
    hex(HashAlgo::Sha256);
}

#[kani::proof]
#[kani::unwind(34)]
fn e27_not_hex_sha1() {
    not_hex(HashAlgo::Sha1);
}

#[kani::proof]
#[kani::unwind(34)]
fn e27_not_hex_sha256() {
    not_hex(HashAlgo::Sha256);
}

/// All values of a digit.
#[kani::proof]
fn e27_hexval() {
    let c: u8 = kani::any();
    let want = (c as char).to_digit(16).map(|v| v as u8);
    assert!(hexval(c) == want, "value of a digit");
}

/// A header of at most 26 bytes: "commit" and the 20 digits of 2^64 take 27, which stand in `large_header()`.
fn loose_header(large: bool) -> (Option<(Option<ObjectType>, usize)>, [u8; 28], usize) {
    let buf: [u8; 28] = kani::any();
    let end: usize = kani::any_where(|&end| end <= 27);
    // The number behind the first space, computed in another way.
    let (mut space, mut digits, mut value) = (false, true, 0u128);
    let mut i = 0;
    while i < end {
        if !space {
            space = buf[i] == b' ';
        } else if buf[i].is_ascii_digit() {
            value = value * 10 + u128::from(buf[i] - b'0');
        } else {
            digits = false;
        }
        i += 1;
    }
    let first = buf[..end].iter().position(|&c| c == b' ').map_or(0, |space| buf[space + 1]);
    kani::assume((space && digits && first != b'0' && value > u128::from(u64::MAX)) == large);
    (parse_loose_header(&buf[..end]), buf, end)
}

reporting! {
    #[kani::unwind(34)]
    fn e28_loose_header_is_total() {
        let (got, buf, end) = loose_header(false);
        if let Some((ty, _)) = got {
            assert!(ty.is_none_or(|ty| matches!(ty, ObjectType::Commit | ObjectType::Tree | ObjectType::Blob | ObjectType::Tag)), "type");
            assert!(buf[end - 1].is_ascii_digit(), "the number is at the end");
        }
        kani::cover!(got.is_none(), "refused");
        kani::cover!(got.is_some_and(|(ty, size)| ty.is_some() && size > 1 << 40), "a large size");
    }

    /// Like C, which dies in st_mult() and st_add().
    #[kani::should_panic]
    #[kani::unwind(34)]
    fn e28_loose_header_too_large() {
        loose_header(true);
        kani::cover!(true, "UNREACHABLE");
    }
}

/// Words of a compressed bitmap, and its serialized form: the number of bits, that of the words, the words, a position.
const WORDS: usize = 3;
const EWAH_ROOM: usize = 12 + 8 * WORDS;

/// Every bitmap of at most `WORDS` words with any contents, as it is read from a file.
fn any_ewah() -> Option<(EwahBitmap, [u8; EWAH_ROOM], usize)> {
    let map: [u8; EWAH_ROOM] = kani::any();
    let end: usize = kani::any_where(|&end| end <= EWAH_ROOM);
    let mut ewah = EwahBitmap::new();
    let used = ewah.read_mmap(&map[..end])?;
    assert!(used <= end, "consumed length");
    Some((ewah, map, used))
}

/// The serialized form of any bitmap with `N` words, which has `SIZE` bytes. Each number of words has a run of its own, so that the
/// sizes of the buffers are known to the solver.
fn ewah_with<const N: usize, const SIZE: usize>() -> (EwahBitmap, [u8; SIZE]) {
    let mut map: [u8; SIZE] = kani::any();
    map[4..8].copy_from_slice(&(N as u32).to_be_bytes());
    let mut ewah = EwahBitmap::new();
    assert!(ewah.read_mmap(&map) == Some(SIZE), "all of it is read");
    (ewah, map)
}

fn ewah_round_trip<const N: usize, const SIZE: usize>() {
    let (ewah, map) = ewah_with::<N, SIZE>();
    let (mut out, mut at) = ([0; SIZE], 0);
    let written = ewah.serialize_to(|data| {
        for &c in data {
            out[at] = c;
            at += 1;
        }
        true
    });
    assert!(written == Some(SIZE) && at == SIZE, "length");
    let i: usize = kani::any_where(|&i| i < SIZE);
    assert!(out[i] == map[i], "the same bytes");
}

fn ewah_iterates<const N: usize, const SIZE: usize>() {
    let (ewah, map) = ewah_with::<N, SIZE>();
    for i in 0..N {
        let word = u64::from_be_bytes(*map[8 + 8 * i..].first_chunk::<8>().unwrap());
        kani::assume((word >> 1) & 0xffff_ffff <= 2);
    }
    if let Some(bits) = ewah.checked_len() {
        let mut n = 0;
        for _ in ewah.iter() {
            n += 1;
        }
        assert!(64 * n == bits, "as many words as promised");
        kani::cover!(N < 3 || n > 3, "runs and literal words");
    }
    kani::cover!(N == 0 || ewah.checked_len().is_none(), "words are missing");
}

reporting! {
    /// The reader takes each bitmap for one of these forms, so that these are all values that there are.
    #[kani::unwind(30)]
    fn e24_ewah_round_trip() {
        ewah_round_trip::<0, 12>();
        ewah_round_trip::<1, 20>();
        ewah_round_trip::<2, 28>();
    }

    /// Runs of at most two words, since a run has up to 2^32; whether the words fit does not depend on it.
    #[kani::unwind(9)]
    fn e26_ewah_iterates_in_bounds() {
        ewah_iterates::<0, 12>();
        ewah_iterates::<1, 20>();
        ewah_iterates::<2, 28>();
        ewah_iterates::<3, 36>();
    }

    /// Any run lengths: the sum cannot overflow without being noticed.
    #[kani::unwind(6)]
    fn e26_ewah_length_is_total() {
        if let Some((ewah, ..)) = any_ewah() {
            let _ = ewah.checked_len();
        }
    }
}

const DELTA_ROOM: usize = 9;
const SOURCE_ROOM: usize = 4;

/// Stands for `wrapper::xmallocz()`, which dies if there is not enough memory: the size has no limit here.
#[allow(dead_code, reason = "only named by attributes")]
fn xmallocz(_size: usize) -> Vec<u8> {
    Vec::with_capacity(16)
}

reporting! {
    /// Two sizes of one byte each, and then any instructions. Longer sizes die or are those of `get_delta_hdr_size()`.
    #[kani::unwind(11)]
    #[kani::stub(crate::wrapper::xmallocz, xmallocz)]
    fn e30_patch_delta_is_total() {
        let src: [u8; SOURCE_ROOM] = kani::any();
        let delta: [u8; DELTA_ROOM] = kani::any();
        let src_len: usize = kani::any_where(|&len| len <= SOURCE_ROOM);
        let end: usize = kani::any_where(|&end| end <= DELTA_ROOM);
        kani::assume(delta[0] < 0x80 && delta[1] < 0x80);
        let got = patch_delta(&src[..src_len], &delta[..end]);
        if let Some(out) = &got {
            assert!(usize::from(delta[0]) == src_len, "size of the source");
            assert!(usize::from(delta[1]) == out.len(), "announced size");
        }
        kani::cover!(got.as_ref().is_some_and(|out| out.len() > 5), "copies and new data");
        kani::cover!(got.is_none(), "refused");
    }
}
