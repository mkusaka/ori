//! F19: index bitmap control words and payload boundaries.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/bitmap/marker.rs"]
mod marker;
use vstd::prelude::*;

verus! {
// write checks that the significant bit count fits its 32-bit header.
fn writer(run: usize, literals: usize, ones: bool, words: usize, leading: usize)
    requires run + literals <= words, leading <= 64, words * 64 - leading <= u32::MAX,
{
    let word = marker::pack(run, literals, ones);
    assert((word >> 1) & 0xffff_ffff == run as u64);
    assert(word >> 33 == literals as u64);
}

fn round_trip(run: usize, literals: usize, ones: bool, used: usize, capacity: usize, input: &[u8])
    requires run <= 0xffff_ffff, literals <= 0x7fff_ffff,
{
    let word = marker::pack(run, literals, ones);
    let decoded = marker::decode(word, used, capacity, input);
    assert(decoded is Some <==> used + run + literals <= capacity && literals * 8 <= input@.len());
    if let Some((end, fill, bytes, rest)) = decoded {
        assert(end == used + run && end + literals <= capacity);
        assert(fill == if ones { u64::MAX } else { 0u64 });
        assert(bytes@.len() == literals * 8);
        assert(bytes@ + rest@ == input@);
    }
}

fn consecutive(a: u64, b: u64, used: usize, bits: usize, input: &[u8]) {
    let capacity = marker::capacity(bits);
    if let Some((end, _, first, rest)) = marker::decode(a, used, capacity, input) {
        let written = end + first.len() / 8;
        assert(used <= end <= written <= capacity);
        let Some((control, payload)) = rest.split_at_checked(8) else { return };
        if let Some((next, _, second, tail)) = marker::decode(b, written, capacity, payload) {
            assert(written <= next <= next + second@.len() / 8 <= capacity);
            assert(first@ + control@ + second@ + tail@ == input@);
        }
    }
}

fn boundary(bits: usize, at: usize, last: usize, words: &[u64]) {
    if marker::complete(at, last, words, bits) {
        assert(at == last);
        assert(bits <= 64 * words@.len() < bits + 64);
        assert(bits == 0 <==> words@.len() == 0);
        assert(bits % 64 != 0 ==> words@.last() >> (bits % 64) == 0);
    }
}
}
