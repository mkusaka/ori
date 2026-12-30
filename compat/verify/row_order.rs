//! F89: adjacent tail comparisons imply the global order needed by directory lookups.
use super::ancestors::{same, shared};
use super::directory_keys::{compare, less, strict};
use super::intervals::{le, sorted, split};
use super::{prefix, validate};
use std::cmp::Ordering;
use vstd::prelude::*;
verus! {

spec fn stage(bits: u16) -> u16 { (bits >> 12) & 3 }

// Split replacements may repeat the empty name, but only before all named rows.
pub(super) closed spec fn before(a: Seq<u8>, x: u16, b: Seq<u8>, y: u16) -> bool {
    less(a, b) || (a == b && (a.len() == 0 || 0 < stage(x) < stage(y)))
}

proof fn lift(a: Seq<u8>, b: Seq<u8>, n: int)
    requires shared(a, b, n), less(a.skip(n), b.skip(n)),
    ensures less(a, b),
{
    let i = choose|i: int| split(a.skip(n), b.skip(n), i) && i < b.skip(n).len();
    assert(a.take(n + i) =~= a.take(n) + a.skip(n).take(i));
    assert(b.take(n + i) =~= b.take(n) + b.skip(n).take(i));
    assert(split(a, b, n + i));
}

fn pair(prev: &[u8], old_bits: u16, path: &[u8], bits: u16, saved: usize) -> (ok: bool)
    requires saved <= prev@.len(),
    ensures ok == before(prev@, old_bits, path@, bits),
{
    let mut depth = 0usize;
    let start = prefix::reuse(saved, &mut depth, |n: usize| -> (yes: bool)
        ensures yes == shared(prev@, path@, n as int),
        { same(prev, path, n) });
    assert(prev@.take(0) =~= path@.take(0));
    assert(shared(prev@, path@, start as int));
    if path.is_empty() {
        assert(prev@.len() == 0 ==> prev@ =~= path@);
        return prev.is_empty();
    }
    let (_, left) = prev.split_at(start);
    let (_, right) = path.split_at(start);
    let order = compare(left, right);
    proof {
        let n = start as int;
        if order == Ordering::Less {
            lift(prev@, path@, n);
        } else if order == Ordering::Greater {
            lift(path@, prev@, n);
            strict(path@, prev@);
        } else {
            assert(prev@ =~= prev@.take(n) + left@);
            assert(path@ =~= path@.take(n) + right@);
            if less(prev@, path@) { strict(prev@, path@); }
        }
    }
    validate::ordered(order, Some(old_bits), bits)
}

proof fn transitive(a: Seq<u8>, b: Seq<u8>, c: Seq<u8>)
    requires less(a, b), less(b, c),
    ensures less(a, c),
{
    let i = choose|i: int| split(a, b, i) && i < b.len();
    let j = choose|j: int| split(b, c, j) && j < c.len();
    if i < j {
        assert(c.take(j).take(i) =~= c.take(i));
        assert(b.take(j).take(i) =~= b.take(i));
        assert(b.take(j)[i] == c.take(j)[i]);
        assert(split(a, c, i));
    } else {
        if j < i {
            assert(a.take(i).take(j) =~= a.take(j));
            assert(b.take(i).take(j) =~= b.take(j));
            assert(a.take(i)[j] == b.take(i)[j]);
        }
        assert(split(a, c, j));
    }
}

pub(super) closed spec fn ordered(paths: Seq<&[u8]>, flags: Seq<u16>, n: int) -> bool {
    forall|i: int, j: int| 0 <= i < j < n ==>
        #[trigger] before(paths[i]@, flags[i], paths[j]@, flags[j])
}

proof fn extend(paths: Seq<&[u8]>, flags: Seq<u16>, n: int)
    requires 0 < n < paths.len() == flags.len(), ordered(paths, flags, n),
        before(paths[n-1]@, flags[n-1], paths[n]@, flags[n]),
    ensures ordered(paths, flags, n + 1),
{
    assert forall|i: int, j: int| 0 <= i < j < n + 1 implies
        #[trigger] before(paths[i]@, flags[i], paths[j]@, flags[j]) by {
        if j == n && i < n-1 {
            let a = paths[i]@;
            let b = paths[n-1]@;
            let c = paths[n]@;
            assert(before(a, flags[i], b, flags[n-1]));
            if less(a, b) && less(b, c) { transitive(a, b, c); }
        }
    }
}

proof fn global(paths: Seq<&[u8]>, flags: Seq<u16>)
    requires paths.len() == flags.len(), ordered(paths, flags, paths.len() as int),
    ensures sorted(paths),
{
    assert forall|i: int, j: int| 0 <= i < j < paths.len() implies le(#[trigger] paths[i]@, #[trigger] paths[j]@) by {
        assert(before(paths[i]@, flags[i], paths[j]@, flags[j]));
        if paths[i]@ == paths[j]@ { assert(split(paths[i]@, paths[j]@, paths[i]@.len() as int)); }
    }
}

// Zero saved lengths model the full scan. Compact lengths need only fit the preceding path.
pub(super) fn scan(paths: &[&[u8]], flags: &[u16], saved: &[usize]) -> (bad: Option<usize>)
    requires paths@.len() == flags@.len() == saved@.len(),
        forall|i: int| 0 < i < paths@.len() ==> #[trigger] saved@[i] <= paths@[i-1]@.len(),
    ensures bad is None <==> ordered(paths@, flags@, paths@.len() as int),
        bad is None ==> sorted(paths@),
        bad is Some ==> {
            let i = bad->Some_0 as int;
            &&& 0 < i < paths@.len() && ordered(paths@, flags@, i)
            &&& !before(paths@[i-1]@, flags@[i-1], paths@[i]@, flags@[i])
        },
{
    let mut i = 0usize;
    while i < paths.len()
        invariant i <= paths@.len() == flags@.len() == saved@.len(),
            ordered(paths@, flags@, i as int),
            forall|k: int| 0 < k < paths@.len() ==> #[trigger] saved@[k] <= paths@[k-1]@.len(),
        decreases paths.len() - i,
    {
        if i > 0 {
            if !pair(paths[i-1], flags[i-1], paths[i], flags[i], saved[i]) { return Some(i); }
            proof { extend(paths@, flags@, i as int); }
        }
        i += 1;
    }
    proof { global(paths@, flags@); }
    None
}

// Any two admissible prefix histories must agree even on the first rejected ordinal.
fn agree(paths: &[&[u8]], flags: &[u16], full: &[usize], compact: &[usize], i: usize, j: usize)
    requires paths@.len() == flags@.len() == full@.len() == compact@.len(),
        forall|k: int| 0 < k < paths@.len() ==> #[trigger] full@[k] == 0,
        forall|k: int| 0 < k < paths@.len() ==> #[trigger] compact@[k] <= paths@[k-1]@.len(),
{
    let a = scan(paths, flags, full);
    let b = scan(paths, flags, compact);
    if let Some(x) = a {
        let y = b.unwrap();
        assert(x == y);
    } else if i < j && j < paths.len() {
        assert(before(paths@[i as int]@, flags@[i as int], paths@[j as int]@, flags@[j as int]));
        let first = validate::stage(flags[i]);
        let last = validate::stage(flags[j]);
        proof {
            let name = paths@[i as int]@;
            if less(name, name) { strict(name, name); }
            assert(name.len() > 0 && name == paths@[j as int]@ ==> 0 < first < last <= 3);
        }
    }
}
}
