//! F21: relocation of filesystem-monitor evidence.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/bitmap/dirty.rs"]
mod dirty;
use vstd::prelude::*;
use dirty::bit;

verus! {
fn clean_tail(input: &[u64], words: &mut Vec<u64>, src: usize, dst: usize, len: usize)
    requires old(words)@.len() <= dst / 64 + 1,
        src + len <= usize::MAX, dst + len <= usize::MAX,
        forall|i: int| i >= dst ==> !#[trigger] bit(old(words)@, i),
    ensures forall|i: int| i >= 0 ==> #[trigger] bit(final(words)@, i) ==
        if i < dst { bit(old(words)@, i) } else { i < dst + len && bit(input@, src + i - dst) },
{
    dirty::copy(input, words, src, dst, len);
}

// Two retained pieces separated by a deletion in the source image.
fn remove(input: &[u64], first: usize, past: usize, total: usize) -> (out: Vec<u64>)
    requires first <= past <= total,
    ensures forall|i: int| i >= 0 ==> #[trigger] bit(out@, i) ==
        if i < first { bit(input@, i) } else { i < first + total - past && bit(input@, past + i - first) },
{
    let mut words = Vec::<u64>::new();
    assert forall|i: int| i >= 0 implies !#[trigger] bit(words@, i) by {
        let shift = (i % 64) as u64;
        assert(0u64 & (1u64 << shift) == 0) by (bit_vector);
    }
    dirty::copy(input, &mut words, 0, 0, first);
    clean_tail(input, &mut words, past, first, total - past);
    words
}
}
