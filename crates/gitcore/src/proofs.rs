//! Harnesses for Kani. The names start with the ID of the property in
//! docs/verification.md; `compat/verify/run.py` runs them.

use crate::pack_write::{MAX_PACK_OBJECT_HEADER, encode_in_pack_object_header, encode_ofs_delta};
use crate::packfile::{BadOfsDelta, parse_ofs_delta, unpack_object_header_buffer};
use crate::pkt_line::{packet_header, packet_length};
use crate::reftable::record::{get_var_int, put_var_int};
use crate::varint::{decode_varint, encode_varint};
use std::fmt;

/// Stands for `usage::error_fl()`, of which the callers use the result only.
/// The real one formats and prints the message.
#[allow(dead_code, reason = "only named by attributes")]
fn error_fl(_fmt: &str, _args: fmt::Arguments<'_>) -> i32 {
    -1
}

/// Stands for `usage::die_fl()`: a proof fails if it is reached.
#[allow(dead_code, reason = "only named by attributes")]
fn die_fl(_fmt: &str, _args: fmt::Arguments<'_>) -> ! {
    panic!("died")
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

/// The reader refuses sizes from 2^60 on, like the one of C, although the
/// writer accepts them.
#[kani::proof]
#[kani::unwind(12)]
#[kani::stub(crate::usage::die_fl, die_fl)]
#[kani::stub(crate::usage::error_fl, error_fl)]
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

#[kani::proof]
#[kani::unwind(12)]
#[kani::stub(crate::usage::error_fl, error_fl)]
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
