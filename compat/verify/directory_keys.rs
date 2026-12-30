//! F86: compare directory table keys, including the trailing separator.
use super::{ancestors::shared, bounds, intervals::{self, split}, stack::Directory};
use std::cmp::Ordering;
use vstd::prelude::*;
verus! {

pub(super) open spec fn less(a: Seq<u8>, b: Seq<u8>) -> bool {
    exists|k: int| split(a, b, k) && k < b.len()
}

// The later key cannot already cover the earlier record's opening row.
proof fn truncate(a: Seq<u8>, b: Seq<u8>, m: int, n: int)
    requires 0 < m <= a.len(), 0 < n <= b.len(), intervals::le(a, b), !shared(b, a, n),
    ensures less(a.take(m), b.take(n)),
{
    let k = choose|k: int| split(a, b, k);
    if n <= k {
        assert(a.take(k).take(n) =~= a.take(n));
        assert(b.take(k).take(n) =~= b.take(n));
        assert(false);
    }
    let cut = if m <= k { m } else { k };
    assert(a.take(m).take(cut) =~= a.take(k).take(cut));
    assert(b.take(n).take(cut) =~= b.take(k).take(cut));
    assert(split(a.take(m), b.take(n), cut));
}

pub(super) open spec fn key(paths: Seq<&[u8]>, r: Directory) -> Seq<u8> {
    paths[r.first as int]@.take(r.len as int)
}

proof fn ordered(paths: Seq<&[u8]>, d: Seq<Directory>, a: Seq<usize>, i: int, j: int)
    requires intervals::sorted(paths), 0 <= i < j < d.len(), intervals::earlier(d[i], d[j]),
        intervals::history(paths, d, a, paths.len() as int, i),
        intervals::history(paths, d, a, paths.len() as int, j),
    ensures less(key(paths, d[i]), key(paths, d[j])),
{
    intervals::bounds(paths, d, a, i);
    intervals::bounds(paths, d, a, j);
    let x = d[i].first as int;
    let y = d[j].first as int;
    let m = d[i].len as int;
    let n = d[j].len as int;
    if x == y {
        assert(key(paths, d[j]).take(m) =~= key(paths, d[i]));
        assert(key(paths, d[i]).take(m) =~= key(paths, d[i]));
        assert(split(key(paths, d[i]), key(paths, d[j]), m));
    } else {
        intervals::exact(paths, d, a, j, x);
        truncate(paths[x]@, paths[y]@, m, n);
    }
}

pub(super) fn compare(a: &[u8], b: &[u8]) -> (order: Ordering)
    ensures order == Ordering::Equal ==> a@ == b@,
        order == Ordering::Less ==> less(a@, b@),
        order == Ordering::Greater ==> less(b@, a@),
{
    let mut k = 0usize;
    assert(a@.take(0) =~= b@.take(0));
    while k < a.len() && k < b.len()
        invariant shared(a@, b@, k as int),
        decreases a.len() - k,
    {
        if a[k] < b[k] {
            assert(split(a@, b@, k as int));
            return Ordering::Less;
        }
        if a[k] > b[k] {
            assert(split(b@, a@, k as int));
            return Ordering::Greater;
        }
        assert(a@.take(k+1) =~= a@.take(k as int).push(a@[k as int]));
        assert(b@.take(k+1) =~= b@.take(k as int).push(b@[k as int]));
        k += 1;
    }
    if k < b.len() { assert(split(a@, b@, k as int)); return Ordering::Less; }
    if k < a.len() { assert(split(b@, a@, k as int)); return Ordering::Greater; }
    assert(a@ =~= a@.take(k as int));
    assert(b@ =~= b@.take(k as int));
    Ordering::Equal
}

pub(super) proof fn strict(a: Seq<u8>, b: Seq<u8>)
    requires less(a, b),
    ensures a != b, !less(b, a),
{
    let i = choose|i: int| split(a, b, i) && i < b.len();
    if less(b, a) {
        let j = choose|j: int| split(b, a, j) && j < a.len();
        if j < i { assert(a.take(i)[j] == b.take(i)[j]); }
        if i < j { assert(b.take(j)[i] == a.take(j)[i]); }
    }
}

pub(super) fn probe(name: &[u8], target: &[u8]) -> (result: Ordering)
    requires target@.len() > 0, target@.last() == 47,
    ensures result == Ordering::Equal <==> name@ == target@,
        result == Ordering::Less <==> less(name@, target@),
        result == Ordering::Greater <==> less(target@, name@),
{
    let n = target.len() - 1;
    let (dir, _) = target.split_at(n);
    let ghost m = if n < name@.len() { n as int } else { name@.len() as int };
    let ghost head = name@.take(m);
    let result = bounds::directory(name, n, |p: &[u8]| -> (o: Ordering)
        requires p@ == head,
        ensures o == Ordering::Equal ==> head == dir@,
            o == Ordering::Less ==> less(head, dir@),
            o == Ordering::Greater ==> less(dir@, head),
        { compare(p, dir) });
    proof {
        if head == dir@ {
            assert(m == n);
            if name@.len() > n && name@[n as int] == 47 {
                assert(name@.take(n+1) =~= target@);
                assert(target@.take(n+1) =~= target@);
                if name@.len() == n+1 { assert(name@ =~= target@); }
                else { assert(split(target@, name@, n+1)); }
            } else if name@.len() == n || name@[n as int] < 47 {
                assert(split(name@, target@, n as int));
            } else { assert(split(target@, name@, n as int)); }
            if less(head, dir@) { strict(head, dir@); }
        } else if result == Ordering::Less {
            let k = choose|k: int| split(head, dir@, k) && k < dir@.len();
            assert(name@.take(k) =~= head.take(k));
            assert(target@.take(k) =~= dir@.take(k));
            assert(split(name@, target@, k));
        } else {
            let k = choose|k: int| split(dir@, head, k) && k < head.len();
            assert(name@.take(k) =~= head.take(k));
            assert(target@.take(k) =~= dir@.take(k));
            assert(split(target@, name@, k));
        }
        if less(name@, target@) { strict(name@, target@); }
        if less(target@, name@) { strict(target@, name@); }
    }
    result
}

pub(super) fn check(paths: &[&[u8]], d: &[Directory], active: &[usize], i: usize, j: usize)
    requires i < d@.len(), j < d@.len(),
        intervals::history(paths@, d@, active@, paths@.len() as int, i as int),
        intervals::history(paths@, d@, active@, paths@.len() as int, j as int),
        i < j ==> intervals::earlier(d@[i as int], d@[j as int]),
        j < i ==> intervals::earlier(d@[j as int], d@[i as int]),
{
    proof {
        intervals::bounds(paths@, d@, active@, i as int);
        intervals::bounds(paths@, d@, active@, j as int);
        if intervals::sorted(paths@) {
            if i < j { ordered(paths@, d@, active@, i as int, j as int); }
            if j < i { ordered(paths@, d@, active@, j as int, i as int); }
        }
    }
    let (name, _) = paths[d[i].first as usize].split_at(d[i].len as usize);
    let (target, _) = paths[d[j].first as usize].split_at(d[j].len as usize);
    let answer = probe(name, target);
    assert(intervals::sorted(paths@) ==> (answer == Ordering::Less <==> i < j));
    assert(intervals::sorted(paths@) ==> (answer == Ordering::Equal <==> i == j));
    assert(intervals::sorted(paths@) ==> (answer == Ordering::Greater <==> i > j));
}
}
