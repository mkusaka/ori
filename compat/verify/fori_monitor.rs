//! F22: filesystem-monitor image binding and evidence updates.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/bitmap/evidence.rs"]
mod evidence;
#[path = "../../crates/fori/index/src/bitmap/slot.rs"]
mod slot;
use vstd::prelude::*;
use slot::present;

verus! {
fn inherited(words: &mut [u64], before: &[u64], pos: usize)
    requires pos / 64 < old(words)@.len(),
    ensures present(final(words)@, pos) == present(before@, pos),
        final(words)@.len() == old(words)@.len(),
{
    evidence::inherit(words, before);
    assert(0u64 & (1u64 << (pos % 64)) == 0) by (bit_vector);
}

proof fn isolate(word: u64, target: u64, probe: u64)
    requires target < 64, probe < 64,
    ensures
        ((word | (1u64 << target)) & (1u64 << probe) != 0) ==
            (target == probe || word & (1u64 << probe) != 0),
        ((word & !(1u64 << target)) & (1u64 << probe) != 0) ==
            (target != probe && word & (1u64 << probe) != 0),
{
    assert({
        let mask = 1u64 << target;
        let bit = 1u64 << probe;
        &&& ((word | mask) & bit != 0) == (target == probe || word & bit != 0)
        &&& ((word & !mask) & bit != 0) == (target != probe && word & bit != 0)
    }) by (bit_vector) requires target < 64u64, probe < 64u64;
}

fn change(words: &mut [u64], pos: usize, dirty: bool, probe: usize)
    requires pos / 64 < old(words)@.len(),
    ensures final(words)@.len() == old(words)@.len(),
        present(final(words)@, pos) == dirty,
        probe != pos ==> present(final(words)@, probe) == present(old(words)@, probe),
{
    let ghost prior = words@[pos as int / 64];
    let result = evidence::update(words, pos, dirty);
    assert(result is Some);
    proof {
        isolate(prior, (pos % 64) as u64, (pos % 64) as u64);
        if pos / 64 == probe / 64 {
            isolate(prior, (pos % 64) as u64, (probe % 64) as u64);
            assert(pos == probe <==> pos % 64 == probe % 64);
        }
    }
}

fn delta(words: &mut [u64], before: &[u64], event: usize, checked: usize, probe: usize)
    requires event / 64 < old(words)@.len(), checked / 64 < old(words)@.len(), probe / 64 < old(words)@.len(),
{
    inherited(words, before, probe);
    change(words, event, true, probe);
    let invalidated = slot::set(words, probe);
    assert(invalidated == (probe == event || present(before@, probe)));
    change(words, checked, false, probe);
    let after = slot::set(words, probe);
    assert(after == (probe != checked && (probe == event || present(before@, probe))));
}

fn binding(owner: u32, count: usize, image: u32, rows: usize, issuer: u32, pos: usize) {
    let applies = evidence::applies(owner, count, image, rows);
    let allowed = evidence::owns(image, rows, issuer, pos);
    assert(applies && allowed <==> owner == image && count == rows && issuer == owner && pos < count);
}
}
