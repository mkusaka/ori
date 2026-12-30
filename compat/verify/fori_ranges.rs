//! F83: full layout directory creation and compact scan agreement.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/layout/components.rs"]
mod components;
#[path = "../../crates/fori/index/src/layout/ranges.rs"]
mod ranges;
#[path = "../../crates/fori/index/src/layout/stack.rs"]
mod stack;
#[path = "../../crates/fori/index/src/layout/validate.rs"]
mod validate;
#[path = "../../crates/fori/index/src/layout/bounds.rs"]
mod bounds;
#[path = "../../crates/fori/index/src/layout/lookup.rs"]
mod lookup;
#[path = "../../crates/fori/index/src/layout/prefix.rs"]
mod prefix;
#[path = "../../crates/fori/index/src/extension.rs"]
mod extension;
mod sparse_rows;
mod ancestors;
mod row_order;
mod coverage;
mod intervals;
mod directory_keys;
use stack::Directory;
use vstd::prelude::*;
verus! {
use ranges::slashes;

spec fn ordered(hits: Seq<int>, s: Seq<u8>, n: int) -> bool {
    &&& forall|j: int| 0 <= j < hits.len() ==> 0 <= #[trigger] hits[j] < n && s[hits[j]] == 47
    &&& forall|i: int, j: int| 0 <= i < j < hits.len() ==> #[trigger] hits[i] < #[trigger] hits[j]
    &&& forall|i: int| 0 <= i < n && #[trigger] s[i] == 47 ==> hits.contains(i)
}

proof fn positions(s: Seq<u8>, n: int)
    requires 0 <= n <= s.len(),
    ensures ordered(slashes(s, n), s, n),
    decreases n,
{
    reveal_with_fuel(slashes, 2);
    if n == 0 { return; }
    positions(s, n - 1);
    let prev = slashes(s, n - 1);
    let hits = slashes(s, n);
    assert forall|j: int| 0 <= j < hits.len() implies
        0 <= #[trigger] hits[j] < n && s[hits[j]] == 47 by {
        if j < prev.len() { assert(hits[j] == prev[j]); }
    }
    assert forall|i: int, j: int| 0 <= i < j < hits.len() implies
        #[trigger] hits[i] < #[trigger] hits[j] by {
        assert(hits[i] == prev[i]);
        if j < prev.len() { assert(hits[j] == prev[j]); }
    }
    assert forall|i: int| 0 <= i < n && #[trigger] s[i] == 47 implies hits.contains(i) by {
        if i == n - 1 { assert(hits[prev.len() as int] == i); }
        else {
            let j = choose|j: int| 0 <= j < prev.len() && prev[j] == i;
            assert(hits[j] == i);
        }
    }
}

fn check(mut dirs: Vec<Directory>, mut active: Vec<usize>, tail: &[u8], start: usize,
    pos: u32, count: u32, find: impl Fn(&[u8]) -> Option<usize>)
    requires stack::valid(dirs@, active@), active@.len() <= 128, pos < count,
        start + tail@.len() <= u32::MAX,
        forall|s: &[u8]| #[trigger] find.requires((s,)),
        forall|s: &[u8], n: Option<usize>| #[trigger] find.ensures((s,), n) ==> components::first(s@, n),
{
    let depth = active.len();
    let ghost before = dirs@;
    let ghost stack = active@;
    let compact = components::scan(tail, start, depth, find);
    let full = ranges::scan(&mut dirs, &mut active, tail, start, pos, count);
    proof {
        assert(full is Err <==> compact is Err);
        if full is Err {
            assert(full->Err_0 == compact->Err_0);
        } else {
            assert(compact->Ok_0.1 == active@.len());
            let hits = slashes(tail@, tail@.len() as int);
            positions(tail@, tail@.len() as int);
            assert forall|k: int| 0 <= k < active@.len() implies #[trigger] active@[k] < dirs@.len() by {
                if k < depth { assert(active@[k] == stack[k]); }
                else { assert(active@[depth + (k - depth)] == before.len() + (k - depth)); }
            }
            assert(stack::valid(dirs@, active@));
            if active@.len() > depth {
                let j = hits.len() - 1;
                assert(active@[depth + j] == before.len() + j);
                assert(dirs@[active@.last() as int].len == compact->Ok_0.0);
            } else { assert(compact->Ok_0.0 == start); }
            assert forall|i: int| 0 <= i < tail@.len() && #[trigger] tail@[i] == 47 implies
                exists|k: int| depth <= k < active@.len() &&
                    #[trigger] dirs@[active@[k] as int] == Directory { first: pos, end: count, len: (start+i+1) as u32 } by {
                let j = choose|j: int| 0 <= j < hits.len() && hits[j] == i;
                assert(active@[depth + j] == before.len() + j);
                assert(dirs@[active@[depth + j] as int] == Directory { first: pos, end: count, len: (start+i+1) as u32 });
            }
            assert forall|i: int, j: int| depth <= i < j < active@.len() implies
                dirs@[#[trigger] active@[i] as int].len < dirs@[#[trigger] active@[j] as int].len by {
                assert(active@[depth + (i-depth)] == before.len() + (i-depth));
                assert(active@[depth + (j-depth)] == before.len() + (j-depth));
                assert(hits[i-depth] < hits[j-depth]);
            }
        }
    }
}
}
