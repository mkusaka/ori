//! F33–F34: EWAH expansion over a bounded index frame and exact acceptance.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/bitmap/expand.rs"]
mod expand;
#[path = "../../crates/fori/index/src/bitmap/frame.rs"]
mod frame;
#[path = "../../crates/fori/index/src/bitmap/marker.rs"]
mod marker;
use vstd::prelude::*;

verus! {
fn bounded(mut data: &[u8], limit: usize, last: usize, read: impl Fn(&[u8]) -> Option<u64>)
    requires data@.len() <= usize::MAX,
        forall|s: &[u8]| s@.len() == 8 ==> #[trigger] read.requires((s,)),
{
    let Some(f) = frame::read(&mut data, limit) else { return };
    let Some(out) = expand::expand(f.encoded, f.words, f.bits, last, read) else { return };
    assert(last < f.words);
    assert(out@.len() <= (limit as int + 63) / 64);
    assert(f.bits == 0 ==> out@.len() == 0);
    assert(expand::stream(read, f.encoded@, f.encoded@.len() as int, out@, last as int));
}

// Zero-length runs still consume a marker and move the final marker index.
fn empty(input: &[u8], words: usize)
    requires words > 0, input@.len() == words * 8,
{
    let result = expand::expand(input, words, 0, words - 1, |s: &[u8]| -> (r: Option<u64>)
        requires s@.len() == 8,
        ensures r == Some(0u64),
    { Some(0u64) });
    assert(result is Some && (result->Some_0)@.len() == 0);
}

// Exercise the exact-reader premise with a concrete eight-byte decoder.
fn big_endian(s: &[u8]) -> (r: Option<u64>)
    requires s@.len() == 8,
    ensures r == Some(expand::value(s@)),
{
    let hi = (s[0] as u64) * 0x1000000 + (s[1] as u64) * 0x10000 + (s[2] as u64) * 0x100 + s[3] as u64;
    let lo = (s[4] as u64) * 0x1000000 + (s[5] as u64) * 0x10000 + (s[6] as u64) * 0x100 + s[7] as u64;
    Some(hi * 0x100000000 + lo)
}

fn accept(input: &[u8], words: usize, bits: usize, last: usize) -> (r: Option<Vec<u64>>)
    requires words > 0, input@.len() == 8 * words,
    ensures r is Some <==> expand::fits(input@, Seq::empty(), 0, 0, bits, last),
{
    let read = |s: &[u8]| -> (r: Option<u64>)
        requires s@.len() == 8,
        ensures r == Some(expand::value(s@)),
    { big_endian(s) };
    assert(expand::exact(read));
    expand::expand(input, words, bits, last, read)
}

// A marker with one literal consumes two encoded words. The literal's high
// bits are padding only when the declared logical length is below 64.
fn literal(input: &[u8], bits: usize, last: usize)
    requires input@.len() == 16, expand::value(input@.take(8)) == 0x200000000u64, 1 <= bits <= 64,
{
    let result = accept(input, 2, bits, last);
    proof {
        let data = expand::value(input@.subrange(8, 16));
        assert((0x200000000u64 >> 33) == 1 && ((0x200000000u64 >> 1) & 0xffff_ffff) == 0) by (compute);
        reveal_with_fuel(expand::fits, 2);
        assert(result is Some <==> last == 0 && (bits == 64 || data >> bits == 0));
    }
}

// One control plus a proper prefix of its literals cannot be accepted even
// if the caller supplies enough space for all of the declared output.
fn missing_literal(input: &[u8], words: usize, bits: usize, last: usize)
    requires words > 0, input@.len() == 8 * words,
        (expand::value(input@.take(8)) >> 33) >= words,
{
    let result = accept(input, words, bits, last);
    assert(result is None);
}

// A full one-run followed by a zero-run permits a partial final word.
fn runs(input: &[u8], bits: usize, last: usize)
    requires input@.len() == 16, expand::value(input@.take(8)) == 3,
        expand::value(input@.skip(8).take(8)) == 2,
{
    let result = accept(input, 2, bits, last);
    proof {
        assert((3u64 >> 33) == 0 && ((3u64 >> 1) & 0xffff_ffff) == 1 &&
            (2u64 >> 33) == 0 && ((2u64 >> 1) & 0xffff_ffff) == 1 && (2u64 & 1) == 0) by (compute);
        assert(0u64 >> (bits % 64) == 0) by (bit_vector);
        reveal_with_fuel(expand::fits, 3);
        assert(result is Some <==> last == 1 && 64 < bits <= 128);
    }
}
}
