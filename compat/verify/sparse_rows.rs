//! F90: an adjacent overlap guard suffices for the whole sorted index.
use super::ancestors::{same, shared};
use super::intervals::{convex, sorted, split};
use super::{extension, prefix, row_order, validate};
use vstd::prelude::*;
verus! {

struct Metadata { mode: u32, extra: u16 }

spec fn tree(m: Metadata) -> bool { m.mode == 0o040000 }

spec fn slash(path: Seq<u8>) -> bool { path.len() > 0 && path.last() == 47 }

spec fn legal(path: Seq<u8>, bits: u16, m: Metadata) -> bool {
    &&& tree(m) == slash(path)
    &&& tree(m) ==> m.extra & 0x4000 != 0 && (bits >> 12) & 3 == 0
}

spec fn under(dir: Seq<u8>, path: Seq<u8>) -> bool {
    shared(dir, path, dir.len() as int)
}

spec fn valid(p: Seq<&[u8]>, f: Seq<u16>, m: Seq<Metadata>, n: int) -> bool {
    &&& forall|i: int| 0 <= i < n ==> #[trigger] legal(p[i]@, f[i], m[i])
    &&& forall|i: int, j: int| 0 <= i < j < n && tree(m[i]) ==> !#[trigger] under(p[i]@, p[j]@)
}

spec fn sparse(m: Seq<Metadata>, n: int) -> bool {
    exists|i: int| 0 <= i < n && #[trigger] tree(m[i])
}

spec fn unnamed(p: Seq<&[u8]>, n: int) -> bool {
    exists|i: int| 0 <= i < n && #[trigger] p[i]@.len() == 0
}

proof fn append(p: Seq<&[u8]>, f: Seq<u16>, m: Seq<Metadata>, n: int)
    requires 0 <= n < p.len() == f.len() == m.len(), sorted(p), valid(p, f, m, n),
        legal(p[n]@, f[n], m[n]), n > 0 && tree(m[n-1]) ==> !under(p[n-1]@, p[n]@),
    ensures valid(p, f, m, n+1),
        sparse(m, n+1) == (sparse(m, n) || tree(m[n])),
        unnamed(p, n+1) == (unnamed(p, n) || p[n]@.len() == 0),
{
    assert forall|i: int, j: int| 0 <= i < j < n+1 && tree(m[i]) implies !#[trigger] under(p[i]@, p[j]@) by {
        if j == n && i < n-1 && under(p[i]@, p[j]@) {
            convex(p[i]@, p[n-1]@, p[j]@, p[i]@.len() as int);
            assert(!under(p[i]@, p[n-1]@));
        }
    }
}

fn overlaps(prev: &[u8], path: &[u8], seen: bool) -> (bad: bool)
    requires slash(prev@) ==> seen,
    ensures bad == (slash(prev@) && under(prev@, path@)),
{
    prefix::overlap(seen, prev, || -> (hit: bool)
        requires slash(prev@),
        ensures hit == under(prev@, path@),
        { same(prev, path, prev.len()) })
}

fn scan(paths: &[&[u8]], flags: &[u16], meta: &[Metadata]) -> (result: Result<(bool, bool), usize>)
    requires paths@.len() == flags@.len() == meta@.len(), sorted(paths@),
    ensures result is Ok <==> valid(paths@, flags@, meta@, paths@.len() as int),
        result is Ok ==> result->Ok_0 == (unnamed(paths@, paths@.len() as int), sparse(meta@, paths@.len() as int)),
        result is Err ==> {
            let i = result->Err_0 as int;
            &&& 0 <= i < paths@.len() && valid(paths@, flags@, meta@, i)
            &&& !valid(paths@, flags@, meta@, i+1)
        },
{
    let mut seen = false;
    let mut empty = false;
    let mut i = 0usize;
    while i < paths.len()
        invariant i <= paths@.len() == flags@.len() == meta@.len(), sorted(paths@),
            valid(paths@, flags@, meta@, i as int),
            seen == sparse(meta@, i as int), empty == unnamed(paths@, i as int),
        decreases paths.len() - i,
    {
        let path = paths[i];
        if i > 0 {
            let prev = paths[i-1];
            assert(legal(prev@, flags@[i-1], meta@[i-1]));
            if overlaps(prev, path, seen) { return Err(i); }
        }
        let m = &meta[i];
        let stage = validate::stage(flags[i]);
        let slash = path.len() > 0 && path[path.len()-1] == b'/';
        let Some(dir) = validate::sparse(m.mode, m.extra, stage, slash) else {
            assert(!legal(path@, flags@[i as int], *m));
            return Err(i);
        };
        proof { append(paths@, flags@, meta@, i as int); }
        seen = seen || dir;
        empty = empty || path.is_empty();
        i += 1;
    }
    Ok((empty, seen))
}

// A collapsed directory is its own only matching row, even before expansion.
proof fn singleton(p: Seq<&[u8]>, f: Seq<u16>, m: Seq<Metadata>, i: int, j: int)
    requires sorted(p), valid(p, f, m, p.len() as int), p.len() == f.len() == m.len(),
        0 <= i < p.len(), 0 <= j < p.len(), tree(m[i]),
    ensures under(p[i]@, p[j]@) <==> i == j,
{
    if j < i && under(p[i]@, p[j]@) {
        let a = p[j]@;
        let b = p[i]@;
        let k = choose|k: int| split(a, b, k);
        if k < b.len() { assert(a.take(b.len() as int)[k] == b.take(b.len() as int)[k]); }
        assert(a.len() == b.len());
        assert(a =~= a.take(k));
        assert(b =~= b.take(k));
        assert(legal(b, f[i], m[i]));
        assert(legal(a, f[j], m[j]));
        assert(!under(a, b));
    }
}

// Separate passes isolate sparse validation from unrelated parse errors.
fn check(paths: &[&[u8]], flags: &[u16], saved: &[usize], meta: &[Metadata],
    link: Option<&[u8]>, sdir: Option<&[u8]>, width: usize)
    requires paths@.len() == flags@.len() == saved@.len() == meta@.len(),
        forall|i: int| 0 < i < paths@.len() ==> #[trigger] saved@[i] <= paths@[i-1]@.len(),
{
    if row_order::scan(paths, flags, saved).is_some() { return; }
    let Ok((empty, seen)) = scan(paths, flags, meta) else { return; };
    assert forall|i: int, j: int| 0 <= i < paths@.len() && 0 <= j < paths@.len() && tree(meta@[i])
        implies (#[trigger] under(paths@[i]@, paths@[j]@) <==> i == j) by {
        singleton(paths@, flags@, meta@, i, j);
    }
    let result = extension::admit(empty, seen, link, sdir, width);
    assert(result is Ok <==> {
        &&& (link is Some || !unnamed(paths@, paths@.len() as int))
        &&& (sdir is Some || !sparse(meta@, paths@.len() as int))
        &&& (link is Some ==> link->Some_0@.len() >= width)
        &&& (sdir is Some ==> sdir->Some_0@.len() == 0)
    });
    assert(result is Ok ==> result->Ok_0 == (link is None));
}
}
