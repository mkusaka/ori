//! F84: an active directory for each slash, across successive rows.
use super::{intervals, positions, ranges, stack, stack::Directory};
use vstd::prelude::*;
verus! {

pub(super) open spec fn len(d: Seq<Directory>, a: Seq<usize>, i: int) -> int {
    d[a[i] as int].len as int
}

pub(super) open spec fn tracks(d: Seq<Directory>, a: Seq<usize>, s: Seq<u8>, count: u32) -> bool {
    &&& stack::valid(d, a)
    &&& a.len() <= 128
    &&& forall|i: int| 0 <= i < a.len() ==> {
        &&& 0 < #[trigger] len(d, a, i) <= s.len()
        &&& s[len(d, a, i) - 1] == 47
        &&& d[a[i] as int].end == count
    }
    &&& forall|i: int, j: int| 0 <= i < j < a.len() ==>
        #[trigger] len(d, a, i) < #[trigger] len(d, a, j)
    &&& forall|k: int| 0 <= k < s.len() && #[trigger] s[k] == 47 ==>
        exists|i: int| 0 <= i < a.len() && #[trigger] len(d, a, i) == k + 1
}

pub(super) open spec fn shared(prev: Seq<u8>, path: Seq<u8>, n: int) -> bool {
    0 <= n <= prev.len() && n <= path.len() && prev.take(n) == path.take(n)
}

fn same(prev: &[u8], path: &[u8], n: usize) -> (result: bool)
    ensures result == shared(prev@, path@, n as int),
{
    if n > prev.len() || n > path.len() { return false; }
    let mut i = 0;
    while i < n
        invariant i <= n <= prev@.len(), n <= path@.len(),
            forall|k: int| 0 <= k < i ==> #[trigger] prev@[k] == path@[k],
        decreases n - i,
    {
        if prev[i] != path[i] {
            assert(prev@.take(n as int)[i as int] != path@.take(n as int)[i as int]);
            return false;
        }
        i += 1;
    }
    assert(prev@.take(n as int) =~= path@.take(n as int));
    true
}

proof fn shorter(prev: Seq<u8>, path: Seq<u8>, n: int, m: int)
    requires shared(prev, path, n), 0 <= m <= n,
    ensures shared(prev, path, m),
{
    assert(prev.take(n).take(m) =~= prev.take(m));
    assert(path.take(n).take(m) =~= path.take(m));
}

proof fn retained(old_d: Seq<Directory>, old_a: Seq<usize>, d: Seq<Directory>, a: Seq<usize>,
    prev: Seq<u8>, path: Seq<u8>, start: int, pos: u32, count: u32)
    requires tracks(old_d, old_a, prev, count), stack::closed(old_d, d, old_a, a, pos),
        shared(prev, path, start),
        a.len() == 0 ==> start == 0,
        a.len() > 0 ==> start == len(old_d, old_a, a.len() - 1),
        forall|i: int| a.len() <= i < old_a.len() ==> !shared(prev, path, #[trigger] len(old_d, old_a, i)),
    ensures tracks(d, a, path.take(start), count),
        forall|i: int| 0 <= i < old_a.len() ==> {
            &&& (i < a.len() <==> shared(prev, path, #[trigger] len(old_d, old_a, i)))
            &&& i < a.len() ==> d[old_a[i] as int] == old_d[old_a[i] as int]
            &&& i >= a.len() ==> d[old_a[i] as int].end == pos
        },
{
    assert forall|i: int| 0 <= i < old_a.len() implies {
        &&& (i < a.len() <==> shared(prev, path, #[trigger] len(old_d, old_a, i)))
        &&& i < a.len() ==> d[old_a[i] as int] == old_d[old_a[i] as int]
        &&& i >= a.len() ==> d[old_a[i] as int].end == pos
    } by {
        if i < a.len() {
            shorter(prev, path, start, len(old_d, old_a, i));
            if stack::popped(old_a, a.len(), old_a[i] as int) {
                let j = choose|j: int| a.len() <= j < old_a.len() && old_a[j] == old_a[i];
                assert(len(old_d, old_a, i) < len(old_d, old_a, j));
            }
        } else { assert(stack::popped(old_a, a.len(), old_a[i] as int)); }
    }
    assert forall|i: int| 0 <= i < a.len() implies {
        &&& #[trigger] a[i] < d.len()
        &&& len(d, a, i) == len(old_d, old_a, i)
        &&& 0 < len(d, a, i) <= start
        &&& path.take(start)[len(d, a, i) - 1] == 47
        &&& d[a[i] as int].end == count
    } by {
        assert(a[i] == old_a[i]);
        let n = len(old_d, old_a, i);
        assert(d[a[i] as int] == old_d[old_a[i] as int]);
        assert(prev.take(start)[n - 1] == prev[n - 1]);
    }
    assert forall|k: int| 0 <= k < start && #[trigger] path.take(start)[k] == 47 implies
        exists|i: int| 0 <= i < a.len() && #[trigger] len(d, a, i) == k + 1 by {
        assert(prev[k] == 47);
        let i = choose|i: int| 0 <= i < old_a.len() && len(old_d, old_a, i) == k + 1;
        shorter(prev, path, start, k + 1);
        assert(i < a.len());
        assert(a[i] == old_a[i]);
    }
}

proof fn extended(d: Seq<Directory>, a: Seq<usize>, out: Seq<Directory>, active: Seq<usize>,
    path: Seq<u8>, start: usize, pos: u32, count: u32)
    requires start <= path.len(), tracks(d, a, path.take(start as int), count), active.len() <= 128,
        ranges::added(d, a, out, active, ranges::slashes(path.skip(start as int), path.len() - start), start, pos, count),
    ensures tracks(out, active, path, count),
{
    let tail = path.skip(start as int);
    let hits = ranges::slashes(tail, path.len() - start);
    positions(tail, path.len() - start);
    assert forall|i: int| 0 <= i < active.len() implies #[trigger] active[i] < out.len() by {
        if i < a.len() { assert(active[i] == a[i]); }
        else { assert(active[a.len() + (i - a.len())] == d.len() + (i - a.len())); }
    }
    assert forall|i: int| 0 <= i < active.len() implies {
        &&& 0 < #[trigger] len(out, active, i) <= path.len()
        &&& path[len(out, active, i) - 1] == 47
        &&& out[active[i] as int].end == count
        &&& i < a.len() ==> len(out, active, i) == len(d, a, i) <= start
        &&& i >= a.len() ==> len(out, active, i) == start + hits[i - a.len()] + 1 > start
    } by {
        if i < a.len() {
            assert(active[i] == a[i]);
            assert(out[a[i] as int] == d[a[i] as int]);
            assert(path.take(start as int)[len(d, a, i) - 1] == 47);
        } else {
            let j = i - a.len();
            assert(active[a.len() + j] == d.len() + j);
            assert(path[start + hits[j]] == tail[hits[j]]);
        }
    }
    assert forall|i: int, j: int| 0 <= i < j < active.len() implies
        #[trigger] len(out, active, i) < #[trigger] len(out, active, j) by {
        if i >= a.len() { assert(hits[i - a.len()] < hits[j - a.len()]); }
    }
    assert forall|k: int| 0 <= k < path.len() && #[trigger] path[k] == 47 implies
        exists|i: int| 0 <= i < active.len() && #[trigger] len(out, active, i) == k + 1 by {
        if k < start {
            assert(path.take(start as int)[k] == 47);
            let i = choose|i: int| 0 <= i < a.len() && len(d, a, i) == k + 1;
            assert(len(out, active, i) == k + 1);
        } else {
            assert(tail[k - start] == 47);
            let j = choose|j: int| 0 <= j < hits.len() && hits[j] == k - start;
            assert(len(out, active, a.len() + j) == k + 1);
        }
    }
}

fn step(dirs: &mut Vec<Directory>, active: &mut Vec<usize>, prev: &[u8], path: &[u8], pos: u32, count: u32)
    -> (ok: bool)
    requires tracks(old(dirs)@, old(active)@, prev@, count), pos < count, path@.len() <= u32::MAX,
    ensures ok ==> tracks(final(dirs)@, final(active)@, path@, count),
        ok ==> old(dirs)@.len() <= final(dirs)@.len(),
        ok ==> forall|j: int| 0 <= j < final(dirs)@.len() ==>
            #[trigger] intervals::change(old(dirs)@, old(active)@, final(dirs)@, final(active)@, prev@, path@, pos, count, j),
        !ok ==> exists|n: int, depth: int| shared(prev@, path@, n) && 0 <= depth <= 128 &&
            #[trigger] super::components::walk(path@.skip(n), n, depth, 0) is Err,
        ok ==> forall|i: int| 0 <= i < old(active)@.len() ==>
            (if shared(prev@, path@, #[trigger] len(old(dirs)@, old(active)@, i)) {
                i < final(active)@.len() && final(active)@[i] == old(active)@[i] &&
                final(dirs)@[old(active)@[i] as int] == old(dirs)@[old(active)@[i] as int]
            } else { final(dirs)@[old(active)@[i] as int].end == pos }),
{
    let ghost d = dirs@;
    let ghost a = active@;
    let matches = |n: usize| -> (r: bool) ensures r == shared(prev@, path@, n as int), { same(prev, path, n) };
    let start = stack::close(dirs.as_mut_slice(), active, pos, matches).unwrap();
    proof {
        if active@.len() == 0 {
            assert(prev@.take(0) =~= path@.take(0));
        } else {
            assert(active@.last() == a[active@.len() - 1]);
            assert(matches.ensures((start,), true));
        }
        assert forall|i: int| active@.len() <= i < a.len() implies
            !shared(prev@, path@, #[trigger] len(d, a, i)) by {
            assert(matches.ensures((d[a[i] as int].len as usize,), false));
        }
        retained(d, a, dirs@, active@, prev@, path@, start as int, pos, count);
    }
    let ghost closed = dirs@;
    let ghost kept = active@;
    let (_, tail) = path.split_at(start);
    if ranges::scan(dirs, active, tail, start, pos, count).is_err() {
        assert(super::components::walk(path@.skip(start as int), start as int, kept.len() as int, 0) is Err);
        return false;
    }
    proof {
        extended(closed, kept, dirs@, active@, path@, start, pos, count);
        intervals::transition(d, a, closed, kept, dirs@, active@, prev@, path@, start, pos, count);
        assert forall|i: int| 0 <= i < a.len() implies
            (if shared(prev@, path@, #[trigger] len(d, a, i)) {
                i < active@.len() && active@[i] == a[i] && dirs@[a[i] as int] == d[a[i] as int]
            } else { dirs@[a[i] as int].end == pos }) by {
            assert(dirs@[a[i] as int] == closed[a[i] as int]);
            if i < kept.len() { assert(active@[i] == kept[i]); }
        }
    }
    true
}

fn rows(paths: &[&[u8]], record: usize, row: usize, other: usize)
    requires paths@.len() <= u32::MAX,
        forall|i: int| 0 <= i < paths@.len() ==> #[trigger] paths@[i]@.len() <= u32::MAX,
{
    let mut dirs = Vec::<Directory>::new();
    let mut active = Vec::<usize>::new();
    let mut prev: &[u8] = &[];
    let count = paths.len() as u32;
    let mut i = 0usize;
    while i < paths.len()
        invariant i <= paths@.len() == count,
            forall|j: int| 0 <= j < paths@.len() ==> #[trigger] paths@[j]@.len() <= u32::MAX,
            i > 0 ==> prev == paths@[i - 1],
            tracks(dirs@, active@, prev@, count),
            record < dirs@.len() ==> intervals::history(paths@, dirs@, active@, i as int, record as int),
            other < dirs@.len() ==> intervals::history(paths@, dirs@, active@, i as int, other as int),
            record < other < dirs@.len() ==> intervals::earlier(dirs@[record as int], dirs@[other as int]),
            other < record < dirs@.len() ==> intervals::earlier(dirs@[other as int], dirs@[record as int]),
        decreases paths.len() - i,
    {
        let path = paths[i];
        let ghost d = dirs@;
        let ghost a = active@;
        if !step(&mut dirs, &mut active, prev, path, i as u32, count) { return; }
        proof {
            if record < dirs@.len() {
                intervals::advance(paths@, d, a, dirs@, active@, prev@, i as u32, count, record as int);
            }
            if other < dirs@.len() {
                intervals::advance(paths@, d, a, dirs@, active@, prev@, i as u32, count, other as int);
            }
            if record < other < dirs@.len() {
                intervals::chronology(paths@, d, a, dirs@, active@, prev@, i as u32, count, record as int, other as int);
            }
            if other < record < dirs@.len() {
                intervals::chronology(paths@, d, a, dirs@, active@, prev@, i as u32, count, other as int, record as int);
            }
        }
        prev = path;
        i += 1;
    }
    assert(paths@.len() > 0 ==> tracks(dirs@, active@, paths@.last()@, count));
    if record < dirs.len() && other < dirs.len() {
        super::directory_keys::check(paths, &dirs, &active, record, other);
    }
    if record < dirs.len() && row < paths.len() {
        let r = &dirs[record];
        let first = r.first as usize;
        let end = r.end as usize;
        proof {
            intervals::bounds(paths@, dirs@, active@, record as int);
            if intervals::sorted(paths@) {
                intervals::exact(paths@, dirs@, active@, record as int, row as int);
            }
        }
        let matches = same(paths[first], paths[row], r.len as usize);
        let inside = first <= row && row < end;
        assert(intervals::sorted(paths@) ==> inside == matches);
    }
}
}
