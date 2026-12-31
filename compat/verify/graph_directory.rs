//! Discovery histogram and sorted OIDL bytes at the graph writer boundary.
use super::graph_lookup::{group, lex, well_formed};
use super::graph_ordinals::{permutation, remove_last};
use super::search::{lower, row};
use std::cmp::Ordering;
use vstd::prelude::*;

verus! {
type Ids = Seq<Vec<u8>>;

spec fn pair(ids: Ids, order: Seq<usize>, k: int) -> bool {
    lex(ids[order[k-1] as int]@,ids[order[k] as int]@,0) == Ordering::Less
}

pub(super) closed spec fn input(ids: Ids, order: Seq<usize>, w: int) -> bool {
    &&& forall|i: int| 0 <= i < ids.len() ==> (#[trigger] ids[i])@.len() == w
    &&& forall|k: int| 0 < k < order.len() ==> #[trigger] pair(ids,order,k)
}

spec fn first(ids: Ids, order: Seq<usize>, k: int) -> int {
    ids[order[k] as int]@[0] as int
}

spec fn monotone(ids: Ids, order: Seq<usize>) -> bool {
    forall|i: int,j: int| 0 <= i < j < order.len() ==>
        #[trigger] first(ids,order,i) <= #[trigger] first(ids,order,j)
}

proof fn increasing(ids: Ids, order: Seq<usize>, w: int, i: int, j: int)
    requires permutation(order,ids.len()), input(ids,order,w), w > 0, 0 <= i < j < order.len(),
    ensures first(ids,order,i) <= first(ids,order,j),
    decreases j-i,
{
    if i+1 < j { increasing(ids,order,w,i,j-1); }
    assert(pair(ids,order,j));
    reveal(lex);
}

// A cumulative count in discovery order. Bucket -1 is the zero seed.
#[verifier::opaque]
spec fn count(ids: Ids, n: int, b: int) -> int
    decreases n,
{
    if n <= 0 { 0 } else { count(ids,n-1,b) + if ids[n-1]@[0] <= b { 1int } else { 0int } }
}

proof fn bounds(ids: Ids, n: int, b: int)
    requires 0 <= n <= ids.len(),
    ensures 0 <= count(ids,n,b) <= n, b < 0 ==> count(ids,n,b) == 0,
        b >= 255 ==> count(ids,n,b) == n,
    decreases n,
{
    reveal(count);
    if n > 0 { bounds(ids,n-1,b); }
}

// Removing the last discovery index removes one sorted occurrence, not
// an entire run of IDs with the same leading byte.
proof fn cut(ids: Ids, order: Seq<usize>, b: int)
    requires permutation(order,order.len()), order.len() <= ids.len() <= usize::MAX, monotone(ids,order),
    ensures forall|i: int| 0 <= i < order.len() ==>
        (#[trigger] first(ids,order,i) <= b <==> i < count(ids,order.len() as int,b)),
    decreases order.len(),
{
    if order.len() == 0 { return; }
    let k = remove_last(order);
    let rest = order.remove(k);
    assert forall|i: int,j: int| 0 <= i < j < rest.len() implies
        #[trigger] first(ids,rest,i) <= #[trigger] first(ids,rest,j) by {
        let a = if i < k { i } else { i+1 };
        let z = if j < k { j } else { j+1 };
        assert(first(ids,order,a) <= first(ids,order,z));
    }
    cut(ids,rest,b);
    let n = count(ids,rest.len() as int,b);
    bounds(ids,rest.len() as int,b);
    if first(ids,order,k) <= b {
        if k > 0 {
            assert(first(ids,order,k-1) <= first(ids,order,k));
            assert(first(ids,rest,k-1) <= b);
        }
        assert(k <= n);
    } else if k < rest.len() {
        assert(first(ids,order,k) <= first(ids,order,k+1));
        assert(first(ids,rest,k) > b);
        assert(n <= k);
    }
    reveal(count);
    assert forall|i: int| 0 <= i < order.len() implies
        (#[trigger] first(ids,order,i) <= b <==> i < count(ids,order.len() as int,b)) by {
        if i != k { assert(first(ids,rest,if i < k { i } else { i-1 }) == first(ids,order,i)); }
    }
}

spec fn bucket(ids: Ids, n: int, b: int, value: u32) -> bool {
    value == count(ids,n,b)-count(ids,n,b-1)
}

fn histogram(ids: &[Vec<u8>], w: usize) -> (fan: [u32; 256])
    requires w > 0, ids@.len() <= u32::MAX,
        forall|i: int| 0 <= i < ids@.len() ==> (#[trigger] ids@[i])@.len() == w,
    ensures forall|b: int| 0 <= b < 256 ==> #[trigger] bucket(ids@,ids@.len() as int,b,fan@[b]),
{
    let mut fan = [0u32; 256];
    let mut i = 0;
    proof { reveal(count); }
    while i < ids.len()
        invariant i <= ids@.len() <= u32::MAX, w > 0,
            forall|j: int| 0 <= j < ids@.len() ==> (#[trigger] ids@[j])@.len() == w,
            forall|b: int| 0 <= b < 256 ==> #[trigger] bucket(ids@,i as int,b,fan@[b]),
        decreases ids@.len()-i,
    {
        let b = ids[i][0] as usize;
        let ghost old = fan@;
        proof {
            bounds(ids@,i as int,b as int);
            bounds(ids@,i as int,b-1);
            assert(bucket(ids@,i as int,b as int,fan@[b as int]));
        }
        fan[b] = fan[b] + 1;
        assert forall|j: int| 0 <= j < 256 implies #[trigger] bucket(ids@,i+1,j,fan@[j]) by {
            reveal(count);
            assert(bucket(ids@,i as int,j,old[j]));
        }
        i += 1;
    }
    fan
}

fn cumulative(ids: &[Vec<u8>], w: usize) -> (f: Vec<u32>)
    requires w > 0, ids@.len() <= u32::MAX,
        forall|i: int| 0 <= i < ids@.len() ==> (#[trigger] ids@[i])@.len() == w,
    ensures f@.len() == 256, f@[255] == ids@.len(),
        forall|b: int| 0 <= b < 256 ==> #[trigger] f@[b] == count(ids@,ids@.len() as int,b),
{
    let fan = histogram(ids,w);
    let mut f = Vec::new();
    let mut total = 0u32;
    proof { bounds(ids@,ids@.len() as int,-1); }
    while f.len() < 256
        invariant f@.len() <= 256, ids@.len() <= u32::MAX,
            total == count(ids@,ids@.len() as int,f@.len()-1),
            forall|b: int| 0 <= b < 256 ==> #[trigger] bucket(ids@,ids@.len() as int,b,fan@[b]),
            forall|b: int| 0 <= b < f@.len() ==> #[trigger] f@[b] == count(ids@,ids@.len() as int,b),
        decreases 256-f@.len(),
    {
        let b = f.len();
        proof {
            bounds(ids@,ids@.len() as int,b as int);
            assert(bucket(ids@,ids@.len() as int,b as int,fan@[b as int]));
        }
        total += fan[b];
        f.push(total);
    }
    proof { bounds(ids@,ids@.len() as int,255); }
    f
}

pub(super) open spec fn names(ids: Ids, order: Seq<usize>, bytes: Seq<u8>, w: int) -> bool {
    forall|k: usize| k < order.len() ==> #[trigger] row(bytes,w,k as int) == ids[order[k as int] as int]@
}

pub(super) fn directory(ids: &[Vec<u8>], order: &[usize], w: usize) -> (r: (Vec<u32>,Vec<u8>))
    requires permutation(order@,ids@.len()), input(ids@,order@,w as int), w == 20 || w == 32,
        ids@.len() <= u32::MAX, ids@.len()*w <= usize::MAX,
    ensures r.0@.len() == 256, r.0@[255] == ids@.len(), r.1@.len() == ids@.len()*w,
        names(ids@,order@,r.1@,w as int), well_formed(r.0@,r.1@,w as int),
{
    let f = cumulative(ids,w);
    let mut bytes = Vec::new();
    let mut k = 0;
    while k < order.len()
        invariant permutation(order@,ids@.len()), input(ids@,order@,w as int), w == 20 || w == 32,
            k <= order@.len(), bytes@.len() == k*w, ids@.len()*w <= usize::MAX,
            forall|j: int| 0 <= j < k ==> #[trigger] row(bytes@,w as int,j) == ids@[order@[j] as int]@,
        decreases order@.len()-k,
    {
        let id = &ids[order[k]];
        let ghost before = bytes@;
        bytes.extend_from_slice(id);
        assert(bytes@ == before + id@);
        assert forall|j: int| 0 <= j <= k implies #[trigger] row(bytes@,w as int,j) == ids@[order@[j] as int]@ by {
            if j < k {
                assert((j+1)*w <= k*w) by (nonlinear_arith) requires j < k, w >= 0;
                assert(0 <= j*w <= (j+1)*w <= before.len()) by (nonlinear_arith)
                    requires 0 <= j < k, w > 0, before.len() == k*w;
                assert(bytes@.take(before.len() as int) =~= before);
                assert(row(bytes@,w as int,j) =~= row(before,w as int,j));
            } else {
                assert((j+1)*w == j*w+w) by (nonlinear_arith);
                assert(row(bytes@,w as int,j) =~= id@);
            }
        }
        k += 1;
    }
    assert forall|i: int,j: int| 0 <= i < j < order@.len() implies
        #[trigger] first(ids@,order@,i) <= #[trigger] first(ids@,order@,j) by {
        increasing(ids@,order@,w as int,i,j);
    }
    assert forall|b: int| 0 <= b < 256 implies #[trigger] group(f@,bytes@,w as int,b) by {
        cut(ids@,order@,b);
        cut(ids@,order@,b-1);
        bounds(ids@,ids@.len() as int,b-1);
        bounds(ids@,ids@.len() as int,b);
        assert(f@[b] <= order@.len());
        let lo = lower(f@,b);
        assert(lo == count(ids@,ids@.len() as int,b-1));
        if lo > f@[b] { assert(first(ids@,order@,f@[b] as int) <= b-1); }
        assert forall|j: int| lo <= j < f@[b] implies #[trigger] row(bytes@,w as int,j)[0] == b by {
            assert(first(ids@,order@,j) == b);
            assert(row(bytes@,w as int,j) == ids@[order@[j] as int]@);
        }
    }
    assert forall|i: int| 0 < i < f@[255] implies #[trigger] super::graph_lookup::ordered(bytes@,w as int,i) by {
        assert(pair(ids@,order@,i));
        assert(row(bytes@,w as int,i-1) == ids@[order@[i-1] as int]@);
    }
    (f,bytes)
}
}
