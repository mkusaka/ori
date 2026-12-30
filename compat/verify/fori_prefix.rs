//! F28: shared directory prefixes and collapsed subtrees.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/layout/prefix.rs"]
mod prefix;
#[path = "../../crates/fori/index/src/layout/validate.rs"]
mod validate;
use vstd::prelude::*;

verus! {
spec fn begins(path: Seq<u8>, head: Seq<u8>) -> bool {
    head.len() <= path.len() && path.take(head.len() as int) == head
}

fn resume(prev: &[u8], path: &[u8], saved: usize, depth: usize, equal: bool)
    requires
        saved <= prev@.len(), depth <= 128, saved == 0 <==> depth == 0,
        saved > 0 ==> prev@[saved - 1] == 47,
        equal == begins(path@, prev@.take(saved as int)),
{
    let mut levels = depth;
    let start = prefix::reuse(saved, &mut levels, |n: usize| -> (yes: bool)
        requires n == saved && n > 0,
        ensures yes == equal,
    { equal });
    proof {
        assert(start <= path@.len());
        assert(path@.take(start as int) =~= prev@.take(start as int));
        assert(start == 0 <==> levels == 0);
        if start > 0 {
            assert(path@.take(start as int)[start - 1] == prev@.take(start as int)[start - 1]);
            assert(path@[start - 1] == 47);
        }
        assert(equal ==> start == saved && levels == depth);
        assert(!equal ==> start == 0 && levels == 0);
    }
}

fn component(saved: usize, depth: usize, same: bool, at: usize)
    requires 0 < saved <= at < usize::MAX, 0 < depth <= 128,
{
    let mut levels = depth;
    let start = prefix::reuse(saved, &mut levels, |_: usize| -> (yes: bool) ensures yes == same { same });
    let result = validate::separator(start, at, 47, levels);
    assert(!same ==> result == Ok((at + 1) as usize));
    assert(same && at == saved ==> result == Err(validate::Failure::Invalid));
    assert(same && at > saved && depth == 128 ==> result == Err(validate::Failure::Depth));
}

fn adjacent(prev: &[u8], path: &[u8], mode: u32, flags: u16, stage: u8, slash: bool, seen: bool, starts: bool)
    requires slash == (prev@.len() > 0 && prev@.last() == 47), starts == begins(path@, prev@),
{
    let Some(tree) = validate::sparse(mode, flags, stage, slash) else { return };
    let bad = prefix::overlap(seen || tree, prev, || -> (yes: bool)
        requires tree,
        ensures yes == starts,
    { starts });
    assert(bad == (tree && begins(path@, prev@)));
}

// If a later row is below dir, an intervening sorted row cannot escape dir.
// Each witness is the first unequal byte or the end of the shorter key.
spec fn le(a: Seq<u8>, b: Seq<u8>, k: int) -> bool {
    0 <= k <= a.len() && k <= b.len() && a.take(k) == b.take(k) &&
        (k == a.len() || (k < b.len() && a[k] < b[k]))
}

fn interval(dir: &[u8], next: &[u8], later: &[u8], i: usize, j: usize, starts: bool)
    requires
        dir@.len() > 0, dir@.last() == 47, begins(later@, dir@),
        le(dir@, next@, i as int), le(next@, later@, j as int), starts == begins(next@, dir@),
{
    let bad = prefix::overlap(true, dir, || -> (yes: bool) ensures yes == starts { starts });
    proof {
        if i < dir@.len() {
            if j < i {
                assert(dir@.take(i as int)[j as int] == next@.take(i as int)[j as int]);
                assert(dir@[j as int] == next@[j as int]);
                assert(later@[j as int] == dir@[j as int]);
            } else {
                assert(later@[i as int] == dir@[i as int]);
                if j > i {
                    assert(next@.take(j as int)[i as int] == later@.take(j as int)[i as int]);
                    assert(next@[i as int] == later@[i as int]);
                }
            }
            assert(false);
        }
        assert(dir@.take(i as int) =~= dir@);
        assert(bad);
    }
}
}
