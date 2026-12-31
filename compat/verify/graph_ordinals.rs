//! Follow discovery slots through the permutation used for serialization.
use super::parents::{self, HIGH, NONE, slot, sorted, translate};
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

spec fn extra(n: int) -> int { if n > 2 { n-1 } else { 0 } }

// The byte witness is confined to verification; production uses the
// native big-endian conversions in the writer and reader.
spec fn value(w: [u8; 4]) -> int {
    w[0]*16777216 + w[1]*65536 + w[2]*256 + w[3]
}

fn bytes(x: u32) -> (w: [u8; 4])
    ensures value(w) == x, w[0] >= 128 <==> x >= 0x8000_0000,
{
    let a = x / 256;
    let b = a / 256;
    [(b / 256) as u8, (b % 256) as u8, (a % 256) as u8, (x % 256) as u8]
}

fn word(w: [u8; 4]) -> (x: u32)
    ensures x == value(w),
{
    u32::from(w[0])*16777216 + u32::from(w[1])*65536 + u32::from(w[2])*256 + u32::from(w[3])
}

spec fn emitted(p: Seq<u32>, words: Seq<[u8; 4]>, i: int) -> bool {
    &&& value(words[i]) == p[i+1] + if i+2 == p.len() { 0x8000_0000int } else { 0int }
    &&& (parents::marked(words,i) <==> i+2 == p.len())
}

// Emit the suffix after the first direct parent. The pointer uses the
// space still available BEFORE this list, not after writing its last word.
fn encode(p: &[u32], cursor: usize, total: usize) -> (r: (u32,u32,Vec<[u8; 4]>))
    requires cursor+extra(p@.len() as int) <= total < 0x8000_0000, 4*total <= usize::MAX,
        forall|i: int| 0 <= i < p@.len() ==> #[trigger] p@[i] < 0x7000_0000,
    ensures r.0 == if p@.len() == 0 { 0x7000_0000int } else { p@[0] as int },
        r.1 == if p@.len() < 2 { 0x7000_0000int } else if p@.len() == 2 { p@[1] as int }
            else { 0x8000_0000+cursor },
        r.2@.len() == extra(p@.len() as int),
        forall|i: int| 0 <= i < r.2@.len() ==> #[trigger] emitted(p@,r.2@,i),
{
    let first = if p.len() == 0 { NONE } else { p[0] };
    let mut words = Vec::new();
    if p.len() <= 2 {
        return (first,if p.len() == 2 { p[1] } else { NONE },words);
    }
    let second = parents::pointer(total,(total-cursor)*4).unwrap();
    while words.len() < p.len()-1
        invariant 2 < p@.len(), words@.len()+1 <= p@.len(),
            forall|i: int| 0 <= i < p@.len() ==> #[trigger] p@[i] < 0x7000_0000,
            forall|i: int| 0 <= i < words@.len() ==> #[trigger] emitted(p@,words@,i),
        decreases p@.len()-words@.len(),
    {
        let i = words.len()+1;
        let pos = p[i];
        let x = if i+1 == p.len() { parents::tagged(pos) } else { pos };
        let ghost prior = words@;
        words.push(bytes(x));
        assert forall|j: int| 0 <= j < words@.len() implies #[trigger] emitted(p@,words@,j) by {
            if j < prior.len() { assert(emitted(p@,prior,j)); }
        }
    }
    (first,second,words)
}

// Include arbitrary following lists in the reader's view. No marker in
// the suffix may shorten or extend this row's ownership.
fn read_list(first: u32, p: &[u32], words: &[[u8; 4]]) -> (out: Vec<u32>)
    requires p@.len() > 2, first == p@[0], p@.len()-1 <= words@.len(), 4*words@.len() <= usize::MAX,
        forall|i: int| 0 <= i < p@.len() ==> #[trigger] p@[i] < 0x7000_0000,
        forall|i: int| 0 <= i < p@.len()-1 ==> #[trigger] emitted(p@,words@,i),
    ensures out@ == p@,
{
    let ghost last = p@.len()-2;
    assert(emitted(p@,words@,last));
    let used = parents::list(words).unwrap();
    let n = used/4;
    if n-1 < p.len()-2 { assert(emitted(p@,words@,n-1)); }
    assert(n == p.len()-1);
    let mut out = Vec::new();
    out.push(first);
    while out.len() <= n
        invariant n == p@.len()-1, n <= words@.len(), 1 <= out@.len() <= p@.len(),
            forall|i: int| 0 <= i < p@.len() ==> #[trigger] p@[i] < 0x7000_0000,
            forall|i: int| 0 <= i < n ==> #[trigger] emitted(p@,words@,i),
            forall|i: int| 0 <= i < out@.len() ==> #[trigger] out@[i] == p@[i],
        decreases p@.len()-out@.len(),
    {
        let i = out.len()-1;
        assert(emitted(p@,words@,i as int));
        let pos = parents::position(word(words[i]));
        assert(pos == p@[i+1]);
        out.push(pos);
    }
    assert(out@ =~= p@);
    out
}

fn round_trip(start: usize, n: usize, order: &[usize], edges: &[u32], cursor: usize,
    suffix: &[[u8; 4]]) -> (r: (usize,Vec<u32>))
    requires permutation(order@,n as nat), start+n <= 0x7000_0000,
        forall|i: int| 0 <= i < edges@.len() ==> #[trigger] edges@[i] < start+n,
        cursor+extra(edges@.len() as int)+suffix@.len() < 0x8000_0000,
        4*(cursor+extra(edges@.len() as int)+suffix@.len()) <= usize::MAX,
    ensures r.0 == cursor+extra(edges@.len() as int), r.1@.len() == edges@.len(),
        forall|i: int| 0 <= i < edges@.len() ==> #[trigger] same(start,order@,edges@[i],r.1@[i]),
{
    let p = check(start,n,order,edges).unwrap();
    assert forall|i: int| 0 <= i < p@.len() implies #[trigger] p@[i] < 0x7000_0000 by {
        assert(same(start,order@,edges@[i],p@[i]));
    }
    let end = parents::extend(cursor,p.len()).unwrap();
    let total = end+suffix.len();
    let (first,second,mut words) = encode(&p,cursor,total);
    let valid = parents::header(first,second);
    assert(valid);
    let out = if second >= HIGH {
        let index = parents::position(second) as usize;
        assert(index == cursor);
        let ghost prior = words@;
        words.extend_from_slice(suffix);
        assert forall|i: int| 0 <= i < p@.len()-1 implies #[trigger] emitted(p@,words@,i) by {
            assert(emitted(p@,prior,i));
        }
        read_list(first,&p,&words)
    } else {
        let mut direct = Vec::new();
        if first < NONE { direct.push(first); }
        if second < NONE { direct.push(second); }
        assert(direct@ =~= p@);
        direct
    };
    let used = if second >= HIGH { (out.len()-1)*4 } else { 0 };
    let next = parents::advance(cursor,second,used).unwrap();
    assert(next == end);
    (next,out)
}
}
