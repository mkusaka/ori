//! F88: every directory requested by a row survives in the completed table.
use super::{ancestors::{len, tracks}, directory_keys::{key, probe}, intervals, lookup, stack::Directory};
use std::cmp::Ordering;
use vstd::prelude::*;
verus! {

spec fn present(paths: Seq<&[u8]>, d: Seq<Directory>, target: Seq<u8>) -> bool {
    exists|j: int| 0 <= j < d.len() && #[trigger] key(paths, d[j]) == target
}

pub(super) closed spec fn complete(paths: Seq<&[u8]>, d: Seq<Directory>, a: Seq<usize>, n: int) -> bool {
    &&& forall|j: int| 0 <= j < d.len() ==> #[trigger] intervals::history(paths, d, a, n, j)
    &&& forall|i: int, k: int| 0 <= i < n && 0 <= k < paths[i]@.len() && #[trigger] paths[i]@[k] == 47
        ==> present(paths, d, paths[i]@.take(k + 1))
}

pub(super) proof fn empty(paths: Seq<&[u8]>, d: Seq<Directory>, a: Seq<usize>)
    requires d.len() == 0,
    ensures complete(paths, d, a, 0),
{}

pub(super) proof fn histories(paths: Seq<&[u8]>, d: Seq<Directory>, a: Seq<usize>, n: int)
    requires complete(paths, d, a, n),
    ensures forall|j: int| 0 <= j < d.len() ==> #[trigger] intervals::history(paths, d, a, n, j),
{}

pub(super) proof fn grow(paths: Seq<&[u8]>, d: Seq<Directory>, a: Seq<usize>, out: Seq<Directory>,
    active: Seq<usize>, prev: Seq<u8>, pos: u32, count: u32)
    requires pos < count == paths.len(), pos > 0 ==> prev == paths[pos - 1]@,
        complete(paths, d, a, pos as int), d.len() <= out.len(),
        tracks(out, active, paths[pos as int]@, count),
        forall|j: int| 0 <= j < out.len() ==>
            #[trigger] intervals::change(d, a, out, active, prev, paths[pos as int]@, pos, count, j),
    ensures complete(paths, out, active, pos + 1),
{
    assert forall|j: int| 0 <= j < out.len() implies
        #[trigger] intervals::history(paths, out, active, pos + 1, j) by {
        intervals::advance(paths, d, a, out, active, prev, pos, count, j);
    }
    assert forall|i: int, k: int| 0 <= i < pos + 1 && 0 <= k < paths[i]@.len() && #[trigger] paths[i]@[k] == 47
        implies present(paths, out, paths[i]@.take(k + 1)) by {
        let target = paths[i]@.take(k + 1);
        if i < pos {
            assert(present(paths, d, target));
            let j = choose|j: int| 0 <= j < d.len() && #[trigger] key(paths, d[j]) == target;
            intervals::stable(d, a, out, active, prev, paths[pos as int]@, pos, count, j);
            assert(key(paths, out[j]) == target);
        } else {
            let h = choose|h: int| 0 <= h < active.len() && len(out, active, h) == k + 1;
            let j = active[h] as int;
            assert(intervals::history(paths, out, active, pos + 1, j));
            intervals::current(paths, out, active, pos, j, h);
            assert(key(paths, out[j]) == target);
        }
    }
}

spec fn below(name: Seq<u8>, target: Seq<u8>) -> bool {
    target.len() <= name.len() && name.take(target.len() as int) == target
}

proof fn covers(paths: Seq<&[u8]>, d: Seq<Directory>, a: Seq<usize>, target: Seq<u8>)
    requires complete(paths, d, a, paths.len() as int), target.len() > 0, target.last() == 47,
    ensures present(paths, d, target) <==> exists|i: int| 0 <= i < paths.len() && #[trigger] below(paths[i]@, target),
{
    if present(paths, d, target) {
        let j = choose|j: int| 0 <= j < d.len() && #[trigger] key(paths, d[j]) == target;
        intervals::bounds(paths, d, a, j);
        assert(below(paths[d[j].first as int]@, target));
    }
    assert forall|i: int| 0 <= i < paths.len() && #[trigger] below(paths[i]@, target)
        implies present(paths, d, target) by {
        assert(paths[i]@[target.len() - 1] == 47);
    }
}

// Witness the equality part of the search contract, not the insertion index.
fn find(paths: &[&[u8]], dirs: &[Directory], active: &[usize], target: &[u8], insertion: usize)
    -> (result: Result<usize, usize>)
    requires complete(paths@, dirs@, active@, paths@.len() as int), target@.len() > 0, target@.last() == 47,
    ensures result is Ok ==> result->Ok_0 < dirs@.len() && key(paths@, dirs@[result->Ok_0 as int]) == target@,
        result is Err ==> !present(paths@, dirs@, target@),
{
    let mut j = 0usize;
    while j < dirs.len()
        invariant j <= dirs@.len(), complete(paths@, dirs@, active@, paths@.len() as int),
            target@.len() > 0, target@.last() == 47,
            forall|k: int| 0 <= k < j ==> #[trigger] key(paths@, dirs@[k]) != target@,
        decreases dirs.len() - j,
    {
        proof { intervals::bounds(paths@, dirs@, active@, j as int); }
        let r = &dirs[j];
        let (prefix, _) = paths[r.first as usize].split_at(r.len as usize);
        assert(prefix@ =~= key(paths@, *r));
        if let Ordering::Equal = probe(prefix, target) { return Ok(j); }
        j += 1;
    }
    Err(insertion)
}

fn select(paths: &[&[u8]], dirs: &[Directory], active: &[usize], target: &[u8],
    found: Result<usize, usize>, at: usize, row: usize)
    requires complete(paths@, dirs@, active@, paths@.len() as int),
        target@.len() > 0, target@.last() == 47, at <= paths@.len(),
        found is Ok ==> found->Ok_0 < dirs@.len() && key(paths@, dirs@[found->Ok_0 as int]) == target@,
        found is Err ==> !present(paths@, dirs@, target@),
{
    proof { covers(paths@, dirs@, active@, target@); }
    let range = lookup::range(dirs, found,
        || -> (p: usize) ensures p == at, { at },
        |_: usize| -> (n: usize) ensures n == 0, { 0 });
    if let Ok(j) = found {
        proof {
            intervals::bounds(paths@, dirs@, active@, j as int);
            if row < paths@.len() && intervals::sorted(paths@) { intervals::exact(paths@, dirs@, active@, j as int, row as int); }
        }
    } else {
        assert(range.start == at && range.end == at);
    }
    assert(range.start <= range.end <= paths@.len());
    assert(range.start < range.end <==> present(paths@, dirs@, target@));
    if row < paths.len() {
        let inside = range.start <= row && row < range.end;
        assert(intervals::sorted(paths@) ==> inside == below(paths@[row as int]@, target@));
    }
}

pub(super) fn check(paths: &[&[u8]], dirs: &[Directory], active: &[usize], target: &[u8],
    insertion: usize, at: usize, row: usize)
    requires complete(paths@, dirs@, active@, paths@.len() as int),
{
    if target.len() == 0 || target[target.len() - 1] != 47 { return; }
    let found = find(paths, dirs, active, target, insertion);
    if at <= paths.len() {
        select(paths, dirs, active, target, found, at, row);
    }
}
}
