//! F85: exact directory intervals for sorted index rows.
use super::{ancestors::{len, shared, tracks}, ranges, stack, stack::Directory};
use vstd::prelude::*;
verus! {

spec fn live(a: Seq<usize>, j: int) -> bool {
    exists|i: int| 0 <= i < a.len() && #[trigger] a[i] == j
}

pub(super) closed spec fn change(d: Seq<Directory>, a: Seq<usize>, out: Seq<Directory>, active: Seq<usize>,
    prev: Seq<u8>, path: Seq<u8>, pos: u32, count: u32, j: int) -> bool {
    if j < d.len() {
        let keep = shared(prev, path, d[j].len as int);
        &&& live(active, j) == (live(a, j) && keep)
        &&& out[j] == if live(a, j) && !keep { Directory { end: pos, ..d[j] } } else { d[j] }
    } else {
        &&& live(active, j)
        &&& out[j].first == pos && out[j].end == count
        &&& !shared(prev, path, out[j].len as int)
        &&& forall|i: int| d.len() <= i < j ==> #[trigger] out[i].len < out[j].len
    }
}

pub(super) proof fn stable(d: Seq<Directory>, a: Seq<usize>, out: Seq<Directory>, active: Seq<usize>,
    prev: Seq<u8>, path: Seq<u8>, pos: u32, count: u32, j: int)
    requires 0 <= j < d.len() <= out.len(), change(d, a, out, active, prev, path, pos, count, j),
    ensures out[j].first == d[j].first, out[j].len == d[j].len,
{}

pub(super) proof fn transition(d: Seq<Directory>, a: Seq<usize>, closed: Seq<Directory>, kept: Seq<usize>,
    out: Seq<Directory>, active: Seq<usize>, prev: Seq<u8>, path: Seq<u8>, start: usize, pos: u32, count: u32)
    requires tracks(d, a, prev, count), tracks(out, active, path, count),
        stack::closed(d, closed, a, kept, pos),
        forall|i: int| 0 <= i < a.len() ==> (i < kept.len() <==> shared(prev, path, #[trigger] len(d, a, i))),
        ranges::added(closed, kept, out, active, ranges::slashes(path.skip(start as int), path.len() - start), start, pos, count),
    ensures d.len() <= out.len(), forall|j: int| 0 <= j < out.len() ==>
        #[trigger] change(d, a, out, active, prev, path, pos, count, j),
{
    assert(d.len() <= out.len());
    assert forall|j: int| 0 <= j < d.len() implies {
        let keep = shared(prev, path, d[j].len as int);
        &&& live(active, j) == (live(a, j) && keep)
        &&& #[trigger] out[j] == if live(a, j) && !keep { Directory { end: pos, ..d[j] } } else { d[j] }
    } by {
        assert(out[j] == closed[j]);
        if live(active, j) {
            let i = choose|i: int| 0 <= i < active.len() && active[i] == j;
            if i >= kept.len() { assert(active[kept.len() + (i-kept.len())] == d.len() + (i-kept.len())); }
            assert(a[i] == kept[i] == active[i]);
            assert(shared(prev, path, len(d, a, i)));
        }
        if live(a, j) {
            let i = choose|i: int| 0 <= i < a.len() && a[i] == j;
            assert(i < kept.len() <==> shared(prev, path, len(d, a, i)));
            if i < kept.len() { assert(active[i] == kept[i] == a[i]); }
            else { assert(stack::popped(a, kept.len(), j)); }
        }
        if stack::popped(a, kept.len(), j) {
            let i = choose|i: int| kept.len() <= i < a.len() && a[i] == j;
            assert(!shared(prev, path, len(d, a, i)));
        }
    }
    assert forall|j: int| d.len() <= j < out.len() implies {
        &&& live(active, j)
        &&& #[trigger] out[j].first == pos && out[j].end == count
        &&& !shared(prev, path, out[j].len as int)
    } by {
        let k = kept.len() + (j - d.len());
        assert(active[kept.len() + (j-d.len())] == j);
        let n = len(out, active, k);
        assert(path[n - 1] == 47);
        if shared(prev, path, n) {
            assert(prev.take(n)[n-1] == path.take(n)[n-1]);
            assert(prev[n-1] == 47);
            let i = choose|i: int| 0 <= i < a.len() && len(d, a, i) == n;
            assert(i < kept.len());
            assert(active[i] == kept[i] == a[i]);
            assert(out[a[i] as int] == d[a[i] as int]);
            assert(len(out, active, i) < len(out, active, k));
        }
    }
    assert forall|j: int| 0 <= j < out.len() implies
        #[trigger] change(d, a, out, active, prev, path, pos, count, j) by {
        if j < d.len() { assert(out[j] == closed[j]); }
        else {
            assert(out[j].first == pos);
            let k = kept.len() + (j - d.len());
            assert(active[kept.len() + (j - d.len())] == j);
            assert forall|i: int| d.len() <= i < j implies #[trigger] out[i].len < out[j].len by {
                assert(active[kept.len() + (i - d.len())] == i);
                assert(len(out, active, kept.len() + (i - d.len())) < len(out, active, k));
            }
        }
    }
}

spec fn member(paths: Seq<&[u8]>, r: Directory, k: int) -> bool {
    shared(paths[r.first as int]@, paths[k]@, r.len as int)
}

// An unfinished interval ends provisionally at count. A finished interval
// records its first nonmember, not merely the last row seen so far.
pub(super) closed spec fn history(paths: Seq<&[u8]>, d: Seq<Directory>, a: Seq<usize>, i: int, j: int) -> bool {
    let r = d[j];
    &&& r.first < i && r.first < r.end <= paths.len()
    &&& 0 < r.len <= paths[r.first as int]@.len() && paths[r.first as int]@[r.len - 1] == 47
    &&& r.first > 0 ==> !member(paths, r, r.first - 1)
    &&& forall|k: int| r.first <= k < i && k < r.end ==> #[trigger] member(paths, r, k)
    &&& if live(a, j) { r.end == paths.len() } else { r.end < i && !member(paths, r, r.end as int) }
}

pub(super) proof fn current(paths: Seq<&[u8]>, d: Seq<Directory>, a: Seq<usize>, pos: u32, j: int, h: int)
    requires pos < paths.len(), 0 <= j < d.len(), history(paths, d, a, pos + 1, j),
        0 <= h < a.len(), a[h] == j,
    ensures shared(paths[d[j].first as int]@, paths[pos as int]@, d[j].len as int),
{
    assert(live(a, j));
    assert(member(paths, d[j], pos as int));
}

pub(super) proof fn advance(paths: Seq<&[u8]>, d: Seq<Directory>, a: Seq<usize>, out: Seq<Directory>,
    active: Seq<usize>, prev: Seq<u8>, pos: u32, count: u32, j: int)
    requires pos < count == paths.len(), pos > 0 ==> prev == paths[pos - 1]@,
        tracks(out, active, paths[pos as int]@, count), 0 <= j < out.len(),
        j < d.len() ==> history(paths, d, a, pos as int, j),
        change(d, a, out, active, prev, paths[pos as int]@, pos, count, j),
    ensures history(paths, out, active, pos + 1, j),
{
    let r = out[j];
    if j >= d.len() {
        let h = choose|h: int| 0 <= h < active.len() && active[h] == j;
        assert(paths[pos as int]@[len(out, active, h) - 1] == 47);
    } else {
        if live(a, j) {
            assert(member(paths, d[j], pos - 1));
            assert(member(paths, r, pos as int) == shared(prev, paths[pos as int]@, r.len as int));
        }
        assert forall|k: int| r.first <= k < pos + 1 && k < r.end implies #[trigger] member(paths, r, k) by {
            if k < pos { assert(member(paths, d[j], k)); }
        }
    }
}

pub(super) open spec fn split(a: Seq<u8>, b: Seq<u8>, k: int) -> bool {
    shared(a, b, k) && (k == a.len() || (k < b.len() && a[k] < b[k]))
}

pub(super) open spec fn le(a: Seq<u8>, b: Seq<u8>) -> bool {
    exists|k: int| split(a, b, k)
}

pub(super) open spec fn sorted(paths: Seq<&[u8]>) -> bool {
    forall|i: int, j: int| 0 <= i < j < paths.len() ==> le(#[trigger] paths[i]@, #[trigger] paths[j]@)
}

pub(super) proof fn convex(a: Seq<u8>, b: Seq<u8>, c: Seq<u8>, n: int)
    requires le(a, b), le(b, c), shared(a, c, n),
    ensures shared(a, b, n), shared(b, c, n),
{
    let i = choose|i: int| split(a, b, i);
    let j = choose|j: int| split(b, c, j);
    if i < n {
        if j < i {
            assert(a.take(i)[j] == b.take(i)[j]);
            assert(a.take(n)[j] == c.take(n)[j]);
        } else {
            assert(a.take(n)[i] == c.take(n)[i]);
            if i < j { assert(b.take(j)[i] == c.take(j)[i]); }
        }
        assert(false);
    }
    assert(a.take(i).take(n) =~= a.take(n));
    assert(b.take(i).take(n) =~= b.take(n));
}

pub(super) open spec fn earlier(a: Directory, b: Directory) -> bool {
    a.first < b.first || (a.first == b.first && a.len < b.len)
}

pub(super) proof fn chronology(paths: Seq<&[u8]>, d: Seq<Directory>, a: Seq<usize>, out: Seq<Directory>,
    active: Seq<usize>, prev: Seq<u8>, pos: u32, count: u32, i: int, j: int)
    requires pos < count == paths.len(), 0 <= i < j < out.len(),
        i < d.len() ==> history(paths, d, a, pos as int, i),
        j < d.len() ==> earlier(d[i], d[j]),
        change(d, a, out, active, prev, paths[pos as int]@, pos, count, i),
        change(d, a, out, active, prev, paths[pos as int]@, pos, count, j),
    ensures earlier(out[i], out[j]),
{
    if d.len() <= i { assert(out[i].len < out[j].len); }
}

pub(super) proof fn bounds(paths: Seq<&[u8]>, d: Seq<Directory>, a: Seq<usize>, j: int)
    requires 0 <= j < d.len(), history(paths, d, a, paths.len() as int, j),
    ensures d[j].first < d[j].end <= paths.len(),
        0 < d[j].len <= paths[d[j].first as int]@.len() && paths[d[j].first as int]@[d[j].len - 1] == 47,
{}

pub(super) proof fn exact(paths: Seq<&[u8]>, d: Seq<Directory>, a: Seq<usize>, j: int, k: int)
    requires sorted(paths), 0 <= j < d.len(), 0 <= k < paths.len(),
        history(paths, d, a, paths.len() as int, j),
    ensures ({
        let r = d[j];
        &&& r.first < r.end <= paths.len()
        &&& 0 < r.len <= paths[r.first as int]@.len() && paths[r.first as int]@[r.len - 1] == 47
        &&& (r.first <= k < r.end <==> shared(paths[r.first as int]@, paths[k]@, r.len as int))
    }),
{
    let r = d[j];
    let first = r.first as int;
    let end = r.end as int;
    if first <= k < end { assert(member(paths, r, k)); }
    else if member(paths, r, k) {
        if k < first - 1 { convex(paths[k]@, paths[first - 1]@, paths[first]@, r.len as int); }
        if k > end { convex(paths[first]@, paths[end]@, paths[k]@, r.len as int); }
    }
}
}
