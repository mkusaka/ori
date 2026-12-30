//! F102: first rejected compact row, including competing failures on the same row.
use super::{component_check, prefix, validate, walk};
use std::cmp::Ordering;
use vstd::prelude::*;

verus! {

#[derive(Clone, Copy)]
pub(super) struct Row<'a> {
    pub(super) path: &'a [u8],
    pub(super) bits: u16,
    pub(super) extra: u16,
    pub(super) mode: u32,
}

pub(super) enum Error { Unnamed, Order, Component, Depth, Overlap, Sparse }

spec fn common(a: Seq<u8>, b: Seq<u8>, n: int) -> bool {
    0 <= n <= a.len() && n <= b.len() && a.take(n) == b.take(n)
}

spec fn less(a: Seq<u8>, b: Seq<u8>) -> bool {
    exists|k: int| #[trigger] common(a, b, k) && k < b.len() && (k == a.len() || a[k] < b[k])
}

// One witness for the native comparison, prefix reuse and starts_with queries.
fn compare(a: &[u8], b: &[u8], saved: usize) -> (r: (Ordering, bool, bool))
    requires saved <= a.len(),
    ensures (r.0 == Ordering::Less <==> less(a@, b@)),
        (r.0 == Ordering::Equal <==> a@ == b@),
        r.1 == common(a@, b@, saved as int), r.2 == common(a@, b@, a.len() as int),
{
    let mut k = 0usize;
    assert(a@.take(0) =~= b@.take(0));
    while k < a.len() && k < b.len() && a[k] == b[k]
        invariant common(a@, b@, k as int),
        decreases a.len() - k,
    {
        assert(a@.take(k+1) =~= b@.take(k+1));
        k += 1;
    }
    proof {
        assert forall|n: int| 0 <= n <= a.len() implies (common(a@, b@, n) <==> n <= k) by {
            if n <= k {
                assert(a@.take(k as int).take(n) =~= a@.take(n));
                assert(b@.take(k as int).take(n) =~= b@.take(n));
            } else if common(a@, b@, n) {
                assert(a@.take(n)[k as int] == b@.take(n)[k as int]);
            }
        }
        if less(a@, b@) {
            let i = choose|i: int| #[trigger] common(a@, b@, i) && i < b.len() && (i == a.len() || a@[i] < b@[i]);
            if i < k { assert(a@.take(k as int)[i] == b@.take(k as int)[i]); }
            assert(i == k);
        }
        if k == a.len() && k == b.len() {
            assert(a@ =~= a@.take(k as int));
            assert(b@ =~= b@.take(k as int));
        }
    }
    let order = if k == b.len() {
        if k == a.len() { Ordering::Equal } else { Ordering::Greater }
    } else if k == a.len() || a[k] < b[k] {
        assert(less(a@, b@));
        Ordering::Less
    } else { Ordering::Greater };
    (order, saved <= k, k == a.len())
}

spec fn slash(s: Seq<u8>) -> bool { s.len() > 0 && s.last() == 47 }

pub(super) closed spec fn failure(prev: Row, row: Row, sparse: bool) -> Option<Error> {
    let a = prev.path@;
    let b = row.path@;
    let old_stage = (prev.bits >> 12) & 3;
    let stage = (row.bits >> 12) & 3;
    if b.len() == 0 && a.len() > 0 { Some(Error::Unnamed) }
    else if b.len() > 0 && !(less(a, b) || (a == b && 0 < old_stage < stage)) { Some(Error::Order) }
    else if walk(b, 0, 0, 0) == Err(validate::Failure::Invalid) { Some(Error::Component) }
    else if walk(b, 0, 0, 0) == Err(validate::Failure::Depth) { Some(Error::Depth) }
    else if sparse && slash(a) && common(a, b, a.len() as int) { Some(Error::Overlap) }
    else if row.mode == 0o040000 {
        if row.extra & 0x4000 != 0 && stage == 0 && slash(b) { None } else { Some(Error::Sparse) }
    } else if slash(b) { Some(Error::Sparse) } else { None }
}

pub(super) fn step(prev: Row, row: Row, saved: usize, level: usize, sparse: bool)
    -> (ret: Result<(usize, usize, bool), Error>)
    requires walk(prev.path@, 0, 0, 0) == Ok((saved, level)),
    ensures match ret {
        Err(e) => failure(prev, row, sparse) == Some(e),
        Ok((end, depth, seen)) => failure(prev, row, sparse) is None &&
            walk(row.path@, 0, 0, 0) == Ok((end, depth)) && seen == (sparse || row.mode == 0o040000),
    },
{
    proof { component_check::replay(prev.path@, 0, 0, 0, saved, level, Seq::empty()); }
    let (order, shared, starts) = compare(prev.path, row.path, saved);
    if row.path.is_empty() {
        if !prev.path.is_empty() { return Err(Error::Unnamed); }
    } else if !validate::ordered(order, Some(prev.bits), row.bits) {
        return Err(Error::Order);
    }
    let (end, depth) = match component_check::check(prev.path, row.path, saved, level, shared) {
        Ok(pair) => pair,
        Err(validate::Failure::Depth) => return Err(Error::Depth),
        Err(validate::Failure::Invalid) => return Err(Error::Component),
    };
    if prefix::overlap(sparse, prev.path, || -> (b: bool) ensures b == starts, { starts }) {
        return Err(Error::Overlap);
    }
    let stage = validate::stage(row.bits);
    let slash = row.path.len() > 0 && row.path[row.path.len()-1] == 47;
    let Some(tree) = validate::sparse(row.mode, row.extra, stage, slash) else { return Err(Error::Sparse); };
    Ok((end, depth, sparse || tree))
}

spec fn previous<'a>(rows: Seq<Row<'a>>, initial: Row<'a>, i: int) -> Row<'a> {
    if i == 0 { initial } else { rows[i-1] }
}

pub(super) closed spec fn trees(rows: Seq<Row>, n: int) -> bool {
    exists|k: int| 0 <= k < n && #[trigger] rows[k].mode == 0o040000
}

pub(super) closed spec fn issue(rows: Seq<Row>, initial: Row, i: int) -> Option<Error> {
    failure(previous(rows, initial, i), rows[i], trees(rows, i))
}

pub(super) fn scan<'a>(rows: &[Row<'a>], initial: Row<'a>) -> (ret: Result<bool, (usize, Error)>)
    requires initial.path.len() == 0,
    ensures match ret {
        Err((i, e)) => i < rows.len() && issue(rows@, initial, i as int) == Some(e) &&
            forall|k: int| 0 <= k < i ==> #[trigger] issue(rows@, initial, k) is None,
        Ok(sparse) => sparse == trees(rows@, rows.len() as int) &&
            forall|k: int| 0 <= k < rows.len() ==> #[trigger] issue(rows@, initial, k) is None,
    },
{
    let mut prev = initial;
    let mut saved = 0usize;
    let mut level = 0usize;
    let mut sparse = false;
    let mut i = 0usize;
    while i < rows.len()
        invariant i <= rows.len(), prev == previous(rows@, initial, i as int),
            walk(prev.path@, 0, 0, 0) == Ok((saved, level)), sparse == trees(rows@, i as int),
            forall|k: int| 0 <= k < i ==> #[trigger] issue(rows@, initial, k) is None,
        decreases rows.len() - i,
    {
        let row = rows[i];
        match step(prev, row, saved, level, sparse) {
            Err(e) => return Err((i, e)),
            Ok((end, depth, seen)) => {
                assert(issue(rows@, initial, i as int) is None);
                assert(seen == trees(rows@, i+1));
                saved = end;
                level = depth;
                sparse = seen;
            },
        }
        prev = row;
        i += 1;
    }
    Ok(sparse)
}
}
