//! Commit-graph fanout and clipped OID lookup.
use super::{graph_order, graph_views, search};
use super::graph_order::{adjacent, prior};
use vstd::prelude::*;
use std::cmp::Ordering;
use super::search::{lower, row, scalar};

verus! {
pub(super) open spec fn group(f: Seq<u32>, bytes: Seq<u8>, w: int, b: int) -> bool {
    &&& 0 <= lower(f,b) <= f[b] <= f[255]
    &&& forall|i: int| lower(f,b) <= i < f[b] ==> #[trigger] row(bytes,w,i)[0] == b
}

pub(super) open spec fn ordered(ids: Seq<u8>, w: int, i: int) -> bool {
    lex(row(ids,w,i-1),row(ids,w,i),0) == Ordering::Less
}

pub(super) open spec fn well_formed(f: Seq<u32>, ids: Seq<u8>, w: int) -> bool {
    &&& forall|b: int| 0 <= b < 256 ==> #[trigger] group(f,ids,w,b)
    &&& forall|i: int| 0 < i < f[255] ==> #[trigger] ordered(ids,w,i)
}

// Keep the predecessor across bucket boundaries, including empty buckets.
fn validate(f: &[u32], ids: &[u8], w: usize) -> (ok: bool)
    requires f@.len() == 256, w == 20 || w == 32, ids@.len() == f@[255]*w,
    ensures ok ==> forall|b: int| 0 <= b < 256 ==> #[trigger] group(f@, ids@, w as int, b),
        ok ==> adjacent(ids@, w as int, f@[255] as int),
        well_formed(f@,ids@,w as int) ==> ok,
{
    assert(ids.len() == ids@.len());
    let count = f[255] as usize;
    proof { graph_order::empty(ids@,w as int); }
    let ghost good = well_formed(f@,ids@,w as int);
    let mut previous: Option<&[u8]> = None;
    let mut cursor = 0;
    let mut b = 0;
    while b < 256
        invariant f@.len() == 256, w == 20 || w == 32, ids@.len() == f@[255]*w,
            ids@.len() <= usize::MAX, count == f@[255], b <= 256, cursor == lower(f@,b as int),
            good == well_formed(f@,ids@,w as int),
            cursor <= count, prior(ids@,w as int,cursor as int,previous), adjacent(ids@,w as int,cursor as int),
            forall|k: int| 0 <= k < b ==> #[trigger] group(f@, ids@, w as int, k),
        decreases 256-b,
    {
        let end = f[b] as usize;
        assert(good ==> group(f@,ids@,w as int,b as int));
        if !search::valid(cursor, end, count) { return false; }
        let mut i = cursor;
        while i < end
            invariant f@.len() == 256, w == 20 || w == 32, ids@.len() == f@[255]*w,
                ids@.len() <= usize::MAX, b < 256, lower(f@,b as int) <= i <= end <= f@[255], end == f@[b as int],
                good == well_formed(f@,ids@,w as int), good ==> group(f@,ids@,w as int,b as int),
                prior(ids@,w as int,i as int,previous), adjacent(ids@,w as int,i as int),
                forall|j: int| lower(f@,b as int) <= j < i ==> #[trigger] row(ids@,w as int,j)[0] == b,
            decreases end-i,
        {
            proof {
                graph_views::fits(i as int,f@[255] as int,w as int);
                assert(ids@.subrange(0,ids@.len() as int) =~= ids@);
            }
            let id = graph_views::one(ids,0,ids,w,i);
            assert(good && i > 0 ==> ordered(ids@,w as int,i as int));
            if !graph_order::accept(ids,w,i,previous,id,b) { return false; }
            previous = Some(id);
            i += 1;
        }
        assert(group(f@,ids@,w as int,b as int));
        cursor = end;
        b += 1;
    }
    true
}

// Find the unique bucket containing an arbitrary row, allowing empty buckets.
proof fn member(f: Seq<u32>, ids: Seq<u8>, w: int, i: int, b: int)
    requires f.len() == 256, 0 <= b < 256, 0 <= i < f[b],
        forall|k: int| 0 <= k < 256 ==> #[trigger] group(f,ids,w,k),
    ensures ({
        let key = row(ids,w,i)[0] as int;
        lower(f,key) <= i < f[key]
    }),
    decreases b,
{
    assert(group(f,ids,w,b));
    if i < lower(f,b) { member(f,ids,w,i,b-1); }
    else { assert(row(ids,w,i)[0] == b); }
}

pub(super) open spec fn lex(s: Seq<u8>, t: Seq<u8>, j: int) -> Ordering
    decreases s.len()-j,
{
    if j >= s.len() { Ordering::Equal }
    else if s[j] < t[j] { Ordering::Less }
    else if s[j] > t[j] { Ordering::Greater }
    else { lex(s,t,j+1) }
}

pub(super) fn compare(s: &[u8], t: &[u8]) -> (o: Ordering)
    requires s@.len() == t@.len(),
    ensures o == lex(s@,t@,0),
{
    let mut i = 0;
    while i < s.len()
        invariant i <= s@.len() == t@.len(), lex(s@,t@,0) == lex(s@,t@,i as int),
        decreases s@.len()-i,
    {
        proof { reveal_with_fuel(lex, 2); }
        if s[i] < t[i] { return Ordering::Less; }
        if s[i] > t[i] { return Ordering::Greater; }
        i += 1;
    }
    Ordering::Equal
}

proof fn equal(s: Seq<u8>, t: Seq<u8>, j: int)
    requires s.len() == t.len(), 0 <= j <= s.len(), lex(s,t,j) == Ordering::Equal,
    ensures s.skip(j) == t.skip(j),
    decreases s.len()-j,
{
    reveal_with_fuel(lex, 2);
    if j < s.len() {
        equal(s,t,j+1);
        assert(s.skip(j) =~= seq![s[j]] + s.skip(j+1));
        assert(t.skip(j) =~= seq![t[j]] + t.skip(j+1));
    } else { assert(s.skip(j) =~= t.skip(j)); }
}

proof fn sound(ids: Seq<u8>, key: Seq<u8>, w: int, a: int, b: int)
    requires 0 <= a <= b <= usize::MAX, w == 20 || w == 32, key.len() == w, b*w <= ids.len(),
    ensures ({
        let found = scalar(ids,w,|s: Seq<u8>| lex(s,key,0),a,b);
        found is Some ==> a <= found->Some_0 < b && row(ids,w,found->Some_0 as int) == key
    }),
    decreases b-a,
{
    reveal_with_fuel(scalar, 2);
    if a < b {
        let m = a + (b-a)/2;
        let s = row(ids,w,m);
        match lex(s,key,0) {
            Ordering::Less => sound(ids,key,w,m+1,b),
            Ordering::Greater => sound(ids,key,w,a,m),
            Ordering::Equal => {
                assert(a <= m < b);
                assert(0 <= m*w < (m+1)*w <= ids.len()) by {
                    if w == 20 { assert(20*(m+1) <= 20*b); }
                    else { assert(32*(m+1) <= 32*b); }
                }
                equal(s,key,0);
                assert(s.skip(0) =~= s);
                assert(key.skip(0) =~= key);
            },
        }
    }
}

// The comparison cut models a strictly sorted bucket, not a requirement for
// equivalence to scalar lookup on damaged input.
pub(super) open spec fn sorted(ids: Seq<u8>, w: int, cmp: spec_fn(Seq<u8>) -> Ordering,
    a: int, b: int, cut: int, hit: bool) -> bool {
    &&& a <= cut <= b && (hit ==> cut < b)
    &&& forall|i: int| a <= i < b ==> cmp(#[trigger] row(ids,w,i)) ==
        if i < cut { Ordering::Less } else if i == cut && hit { Ordering::Equal } else { Ordering::Greater }
}

pub(super) proof fn exact(ids: Seq<u8>, w: int, cmp: spec_fn(Seq<u8>) -> Ordering,
    a: int, b: int, cut: int, hit: bool)
    requires sorted(ids,w,cmp,a,b,cut,hit), 0 <= a <= b <= usize::MAX,
    ensures scalar(ids,w,cmp,a,b) == if hit { Some(cut as usize) } else { None },
    decreases b-a,
{
    reveal_with_fuel(scalar, 2);
    if a < b {
        let m = a + (b-a)/2;
        if m < cut { exact(ids,w,cmp,m+1,b,cut,hit); }
        else if m != cut || !hit { exact(ids,w,cmp,a,m,cut,hit); }
    }
}

// The outer option distinguishes a rejected directory from a lookup miss.
pub(super) fn check(f: &[u32], file: &[u8], base: usize, ids: &[u8], key: &[u8], paged: bool)
    -> (result: Option<Option<usize>>)
    requires f@.len() == 256, key@.len() == 20 || key@.len() == 32, ids@.len() == f@[255]*key@.len(),
        graph_views::image(file@,base,ids@),
    ensures well_formed(f@,ids@,key@.len() as int) ==> result is Some,
        result is Some ==> forall|q: usize| (result->Some_0 == Some(q) <==>
            q < f@[255] && #[trigger] row(ids@,key@.len() as int,q as int) == key@),
        result is Some && result->Some_0 is Some ==> {
            let i = result->Some_0->Some_0;
            i < f@[255] && row(ids@,key@.len() as int,i as int) == key@
        },
{
    let w = key.len();
    if !validate(f,ids,w) { return None; }
    let read = |i: usize| -> (r: Option<u32>)
        requires i < 256,
        ensures r == Some(f@[i as int]),
    { Some(f[i]) };
    let (a,b) = search::bucket(key[0], read, Ghost(f@)).unwrap();
    assert(group(f@,ids@,w as int,key@[0] as int));
    assert(a <= b <= f@[255]);
    assert(ids@.len() == ids.len());
    assert(w == 20 || w == 32);
    proof { vstd::arithmetic::mul::lemma_mul_inequality(b as int,f@[255] as int,w as int); }
    assert(b*w <= ids@.len() <= usize::MAX);
    let window = |l: usize, h: usize| -> (r: Option<&[u8]>)
        requires a <= l < h <= b, w == 20 || w == 32, b*w <= ids@.len() <= usize::MAX,
            graph_views::image(file@,base,ids@),
        ensures r is Some ==> r->Some_0@ == ids@.subrange(l*w,h*w),
    { graph_views::window(file,base,ids,w,l,h,paged) };
    let one = |i: usize| -> (r: Option<&[u8]>)
        requires a <= i < b, w == 20 || w == 32, b*w <= ids@.len() <= usize::MAX,
            graph_views::image(file@,base,ids@),
        ensures r is Some && r->Some_0@ == row(ids@,w as int,i as int),
    { Some(graph_views::one(file,base,ids,w,i)) };
    let cmp = |s: &[u8]| -> (o: Ordering)
        requires s@.len() == w, w == key@.len(),
        ensures o == lex(s@,key@,0),
    { compare(s,key) };
    let ghost order = |s: Seq<u8>| lex(s,key@,0);
    let found = search::locate(a,b,w,window,one,cmp,Ghost(ids@),Ghost(order));
    proof {
        sound(ids@,key@,w as int,a as int,b as int);
        assert forall|q: usize| q < f@[255] && #[trigger] row(ids@,w as int,q as int) == key@
            implies found == Some(q) by {
            member(f@,ids@,w as int,q as int,255);
            assert(a <= q < b);
            graph_order::found(ids@,w as int,key@,a as int,b as int,f@[255] as int,q as int);
        }
    }
    Some(found)
}
}
