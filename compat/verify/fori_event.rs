//! F23: event boundaries and conservative fallback.
#![feature(proc_macro_hygiene)]
extern crate self as bitmap;
#[path = "../../crates/fori/index/src/bitmap/marker.rs"]
mod marker;
#[path = "../../crates/fori/index/src/changes/event.rs"]
mod event;
#[path = "../../crates/fori/index/src/bitmap/slot.rs"]
mod slot;
#[path = "../../crates/fori/work/src/watch_scope.rs"]
mod watch_scope;
#[path = "../../crates/fori/watch/src/suffix.rs"]
mod suffix;
use vstd::prelude::*;

verus! {
// Bridge the journal's delivered suffix to the client. The caller must
// include the root of every event, prior exception, and index difference.
fn watch_skip(plan: &[Vec<u8>], root: &[u8],
    covered: bool, journal_changed: bool, prior_dirty: bool, changed_entry: bool) -> (ret: bool)
    requires
        covered && (journal_changed || prior_dirty || changed_entry)
            ==> watch_scope::reports(plan@, root@),
    ensures
        !covered || journal_changed || prior_dirty || changed_entry ==> ret,
{
    !covered || watch_scope::watch_reports(plan, root)
}

fn add_candidate(plan: &mut Vec<Vec<u8>>, candidate: &[u8], path: &[u8]) -> (scan: bool)
    requires candidate@ == path@,
    ensures scan,
{
    // Capacity exhaustion discards the plan; it cannot omit just one path.
    !watch_scope::watch_include(plan, candidate, 64) || watch_scope::watch_reports(plan.as_slice(), path)
}

fn fallback(words: &[u64], count: usize, pos: usize)
    requires event::all_dirty(words@, count),
{
    let dirty = slot::set(words, pos);
    proof {
        let i = (pos % 64) as u64;
        let n = (count % 64) as u64;
        assert(u64::MAX & (1u64 << i) != 0) by (bit_vector) requires i < 64u64;
        if n != 0 {
            assert(((u64::MAX >> ((64u64 - n) as u64)) & (1u64 << i) != 0) == (i < n))
                by (bit_vector) requires i < 64u64, 0u64 < n, n < 64u64;
        }
        if pos / 64 < words@.len() {
            assert(words@[pos as int / 64] == if pos / 64 * 64 + 64 <= count {
                u64::MAX
            } else { u64::MAX >> ((64 - n) as u64) });
        }
        assert(dirty == (pos < count));
    }
}

fn events(words: &mut Vec<u64>, count: usize, budget: usize, a: usize, b: usize, c: usize, d: usize, pos: usize) {
    let ghost original = words@;
    let mut left = budget;
    if !event::charge(words, count, &mut left, a, b) {
        assert(a + b > budget);
        fallback(words.as_slice(), count, pos);
        return;
    }
    if !event::charge(words, count, &mut left, c, d) {
        assert(a + b + c + d > budget);
        fallback(words.as_slice(), count, pos);
        return;
    }
    assert(words@ == original && left + a + b + c + d == budget);
}

fn aliases(words: &mut Vec<u64>, count: usize, remaining: usize, pos: usize) {
    let mut left = remaining;
    let scan = event::charge(words, count, &mut left, count, 0);
    assert(scan == (count <= remaining));
    if !scan { fallback(words.as_slice(), count, pos); }
}

fn component(name: &[u8], path: &[u8]) {
    let candidate = event::prefix(name, path.len());
    if let Some(prefix) = candidate {
        assert(prefix@.len() == path@.len());
        assert(prefix@ + name@.skip(path@.len() as int) == name@);
        assert(path@.len() < name@.len() ==> name@[path@.len() as int] == 47);
    }
    assert(name@.len() == path@.len() ==> candidate is Some);
    assert(name@.len() < path@.len() ==> candidate is None);
}
}
