//! F59: bitmap writer bounds and EWAH marker decomposition.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/bitmap/marker.rs"]
mod marker;
#[path = "../../crates/fori/index/src/bitmap/slot.rs"]
mod slot;
#[path = "../../crates/fori/index/src/bitmap/stream.rs"]
mod stream;
use vstd::prelude::*;

verus! {
// Omitting all-clean suffixes never changes a deletion, replacement or dirty bit.
proof fn membership(input: Seq<u64>, words: Seq<u64>, pos: usize)
    requires stream::trimmed(input, words),
    ensures slot::present(input, pos) == slot::present(words, pos),
{
    let i = pos as int / 64;
    if i < words.len() {
        assert(input[i] == words[i]);
    } else if i < input.len() {
        assert(input[i] == 0);
        let k = pos % 64;
        assert(0u64 & (1u64 << k) == 0) by (bit_vector) requires k < 64;
    }
}

fn length(input: &[u64], pos: usize) {
    let words = stream::trim(input);
    proof { membership(input@, words@, pos); }
    let Some(bits) = stream::length(words) else {
        assert(stream::bits(words@) > u32::MAX);
        return;
    };
    let n = bits as usize;
    proof {
        if words.len() > 0 {
            let i = words.len() as int - 1;
            let top = n - i * 64;
            assert(stream::high(words@[i], top));
            assert((n - 1) / 64 == i);
            assert((n - 1) % 64 == top - 1);
            let k = (top - 1) as usize;
            let w = words@[i];
            assert(w & (1u64 << k) != 0) by (bit_vector) requires k < 64, (w >> k) & 1 != 0;
            assert(slot::present(words@, (n - 1) as usize));
            membership(input@, words@, (n - 1) as usize);
            assert(slot::present(input@, (n - 1) as usize));
            if n % 64 != 0 { assert(n % 64 == top); }
            if pos >= n && pos / 64 == i {
                let b = pos % 64;
                let t = top as usize;
                assert(w & (1u64 << b) == 0) by (bit_vector) requires t <= b < 64, w >> t == 0;
            }
        }
        assert(words.len() == (n + 63) / 64);
        assert(words.len() <= (u32::MAX + 63) / 64);
        assert(pos >= n ==> !slot::present(input@, pos));
    }
    let accepted = marker::complete(0, 0, words, n);
    assert(accepted);
}

// Decode the actual marker against the exact literal byte span. The encoded
// word values themselves are handled by the caller's big-endian conversion.
fn block(words: &[u64], bytes: &[u8], used: usize, capacity: usize)
    requires capacity <= (u32::MAX + 63) / 64, used + words.len() == capacity,
{
    let (control, literals, tail) = stream::next(words).unwrap();
    proof {
        let run = ((control >> 1) & 0xffff_ffff) as int;
        assert(words@.skip(run).len() == words.len() - run);
        assert(run + literals.len() + tail.len() == words.len());
    }
    let decoded = marker::decode(control, used, capacity, bytes);
    assert(decoded is Some <==> 8 * literals.len() <= bytes.len());
    let Some((end, fill, payload, rest)) = decoded else { return };
    proof {
        let run = end - used;
        assert(end + literals.len() + tail.len() == capacity);
        assert forall|i: int| 0 <= i < run implies #[trigger] words@[i] == fill by {};
        assert(words@.subrange(run, run + literals.len()) =~= literals@);
        assert forall|i: int| 0 <= i < tail.len() implies
            words@.skip(run + literals.len())[i] == #[trigger] tail@[i] by {
            assert(words@.skip(run)[literals.len() + i] == (literals@ + tail@)[literals.len() + i]);
        }
        assert(words@.skip(run + literals.len()) =~= tail@);
        assert(payload@ == bytes@.take(8 * literals.len()));
        assert(rest@ == bytes@.skip(8 * literals.len()));
        assert(words.len() == 0 || tail.len() < words.len());
    }
}
}
