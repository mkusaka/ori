//! Follow discovery slots through the permutation used for serialization.
use super::parents::{slot, sorted, translate};
use vstd::prelude::*;

verus! {
// Native sorting supplies row indices, not an inverse table. Nothing about
// the permutation requires parent-before-child or distinct parent slots.
spec fn permutation(order: Seq<usize>, n: nat) -> bool {
    &&& order.len() == n
    &&& order.no_duplicates()
    &&& forall|k: int| 0 <= k < n ==> #[trigger] order[k] < n
    &&& forall|i: usize| i < n ==> #[trigger] order.contains(i)
}

spec fn assigned(start: usize, order: Seq<usize>, positions: Seq<u32>, count: int) -> bool {
    forall|k: int| 0 <= k < count ==> #[trigger] positions[order[k] as int] == start+k
}

// Only new rows consume discovery slots. The first rejected append would
// collide with the absent-parent word or exceed it.
fn discover(start: usize, n: usize) -> (out: Option<Vec<u32>>)
    requires start <= 0x7000_0000,
    ensures out is Some <==> start+n <= 0x7000_0000,
        out is Some ==> out->Some_0@.len() == n &&
            forall|i: int| 0 <= i < n ==> #[trigger] out->Some_0@[i] == start+i,
{
    let mut positions = Vec::new();
    while positions.len() < n
        invariant positions@.len() <= n, start+positions@.len() <= 0x7000_0000,
            forall|i: int| 0 <= i < positions@.len() ==> #[trigger] positions@[i] == start+i,
        decreases n-positions@.len(),
    {
        let pos = slot(start,positions.len())?;
        positions.push(pos);
    }
    Some(positions)
}

fn assign(start: usize, order: &[usize], positions: &mut Vec<u32>)
    requires permutation(order@,old(positions)@.len()), start+order@.len() <= 0x7000_0000,
    ensures final(positions)@.len() == order@.len(),
        assigned(start,order@,final(positions)@,order@.len() as int),
{
    let mut rank = 0;
    while rank < order.len()
        invariant permutation(order@,positions@.len()), start+order@.len() <= 0x7000_0000,
            rank <= order@.len(), assigned(start,order@,positions@,rank as int),
        decreases order@.len()-rank,
    {
        let i = order[rank];
        let ghost before = positions@;
        positions[i] = sorted(start,rank);
        assert forall|k: int| 0 <= k < rank+1 implies #[trigger] positions@[order@[k] as int] == start+k by {
            if k < rank {
                assert(order@[k] != order@[rank as int]);
                assert(before[order@[k] as int] == start+k);
            }
        }
        rank += 1;
    }
}

// Decoding the new position in the output order selects exactly the old
// discovery row. This preserves every field of that row, including its ID.
spec fn same(start: usize, order: Seq<usize>, pos: u32, out: u32) -> bool {
    &&& out < 0x7000_0000
    &&& if pos < start { out == pos } else {
        start <= out < start+order.len() && order[out-start] == pos-start
    }
}

proof fn inverse(start: usize, order: Seq<usize>, positions: Seq<u32>, pos: u32)
    requires permutation(order,positions.len()), start+order.len() <= 0x7000_0000,
        assigned(start,order,positions,order.len() as int), start <= pos < start+order.len(),
    ensures same(start,order,pos,positions[pos-start]),
{
    let i = (pos-start) as usize;
    assert(order.contains(i));
    let k = choose|k: int| 0 <= k < order.len() && order[k] == i;
    assert(positions[order[k] as int] == start+k);
}

fn one(start: usize, order: &[usize], positions: &[u32], pos: u32) -> (out: Option<u32>)
    requires permutation(order@,positions@.len()), start+order@.len() <= 0x7000_0000,
        assigned(start,order@,positions@,order@.len() as int),
    ensures out is Some <==> pos < start+order@.len(),
        out is Some ==> same(start,order@,pos,out->Some_0),
{
    let out = translate(start,pos,|i: usize| -> (r: Option<u32>)
        requires start+i == pos,
        ensures r == if i < positions@.len() { Some(positions@[i as int]) } else { None },
    {
        if i < positions.len() { Some(positions[i]) } else { None }
    });
    proof {
        if start <= pos < start+order@.len() { inverse(start,order@,positions@,pos); }
    }
    out
}

proof fn unique(start: usize, order: Seq<usize>, a: u32, b: u32, x: u32, y: u32)
    requires permutation(order,order.len()), same(start,order,a,x), same(start,order,b,y),
    ensures (a == b) == (x == y),
{
    if x >= start && y >= start && x != y { assert(order[x-start] != order[y-start]); }
}

// Translation keeps the input edge order, even when a parent is repeated
// or when a base position and the first new position are adjacent.
fn check(start: usize, n: usize, order: &[usize], edges: &[u32]) -> (out: Option<Vec<u32>>)
    requires start <= 0x7000_0000, permutation(order@,n as nat),
    ensures out is Some <==> start+n <= 0x7000_0000 &&
            forall|i: int| 0 <= i < edges@.len() ==> #[trigger] edges@[i] < start+n,
        out is Some ==> out->Some_0@.len() == edges@.len() &&
            forall|i: int| 0 <= i < edges@.len() ==> #[trigger] same(start,order@,edges@[i],out->Some_0@[i]),
        out is Some ==> forall|i: int,j: int| 0 <= i < edges@.len() && 0 <= j < edges@.len() ==>
            (edges@[i] == edges@[j]) == (#[trigger] out->Some_0@[i] == #[trigger] out->Some_0@[j]),
{
    let mut positions = discover(start,n)?;
    assign(start,order,&mut positions);
    let mut result = Vec::new();
    while result.len() < edges.len()
        invariant permutation(order@,positions@.len()), positions@.len() == n, start+n <= 0x7000_0000,
            assigned(start,order@,positions@,order@.len() as int), result@.len() <= edges@.len(),
            forall|i: int| 0 <= i < result@.len() ==> #[trigger] edges@[i] < start+n,
            forall|i: int| 0 <= i < result@.len() ==> #[trigger] same(start,order@,edges@[i],result@[i]),
        decreases edges@.len()-result@.len(),
    {
        let pos = edges[result.len()];
        let p = one(start,order,&positions,pos)?;
        result.push(p);
    }
    assert forall|i: int,j: int| 0 <= i < edges@.len() && 0 <= j < edges@.len() implies
        (edges@[i] == edges@[j]) == (#[trigger] result@[i] == #[trigger] result@[j]) by {
        unique(start,order@,edges@[i],edges@[j],result@[i],result@[j]);
    }
    Some(result)
}
}
