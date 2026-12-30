//! F20: split-index slot decisions.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/bitmap/slot.rs"]
mod slot;
use vstd::prelude::*;
use slot::{Action, present};

verus! {
proof fn isolate(word: u64, bit: u64, other: u64)
    requires bit < 64, other < 64,
    ensures ((word | (1u64 << bit)) & (1u64 << other) != 0) ==
        (other == bit || word & (1u64 << other) != 0),
{
    assert(((word | (1u64 << bit)) & (1u64 << other) != 0) ==
        (other == bit || word & (1u64 << other) != 0)) by (bit_vector)
        requires bit < 64u64, other < 64u64;
}

// Include the zero-filled gap and all positions beyond the new last word.
fn single(words: &mut Vec<u64>, pos: usize, other: usize)
    requires old(words)@.len() <= pos / 64 + 1,
    ensures present(final(words)@, pos),
        present(final(words)@, other) == (other == pos || present(old(words)@, other)),
{
    let ghost before = words@;
    let result = slot::mark(words, pos);
    assert(result is Some);
    proof {
        let prior = if pos / 64 < before.len() { before.last() } else { 0u64 };
        isolate(prior, (pos % 64) as u64, (pos % 64) as u64);
        assert(0u64 & (1u64 << (other % 64)) == 0) by (bit_vector);
        if other / 64 == pos / 64 {
            isolate(prior, (pos % 64) as u64, (other % 64) as u64);
            assert(other == pos <==> other % 64 == pos % 64);
            assert(words@[other as int / 64] == words@.last());
            assert(other / 64 < before.len() ==> before[other as int / 64] == prior);
            assert(present(words@, other) == (other == pos || present(before, other)));
        } else if other / 64 < pos / 64 {
            assert(words@[other as int / 64] == if other / 64 < before.len() {
                before[other as int / 64]
            } else { 0u64 });
            assert(present(words@, other) == present(before, other));
        }
    }
}

fn added_bit(deleted: &mut Vec<u64>, replaced: &[u64], pos: usize, other: usize)
    requires old(deleted)@.len() <= pos / 64 + 1, other != pos,
{
    let previous = slot::action(deleted.as_slice(), replaced, other);
    single(deleted, pos, other);
    let current = slot::action(deleted.as_slice(), replaced, other);
    assert(current == previous);
    let selected = slot::action(deleted.as_slice(), replaced, pos);
    assert(selected == if present(replaced@, pos) { None } else { Some(Action::Delete) });
}

fn replacement(deleted: &[u64], replaced: &mut Vec<u64>, pos: usize, base: &[u8], update: &[u8])
    requires old(replaced)@.len() <= pos / 64 + 1,
{
    single(replaced, pos, pos);
    let selected = slot::action(deleted, replaced.as_slice(), pos);
    assert(selected is None <==> present(deleted@, pos));
    if let Some(action) = selected {
        assert(action is Replace);
        let name = slot::inherited(base, update);
        assert(name is None <==> update@.len() != 0);
        if let Some(path) = name { assert(path@ == base@); }
    }
}
}
