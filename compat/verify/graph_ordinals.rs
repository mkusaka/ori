//! Follow discovery slots through the permutation used for serialization.
use super::graph_admission::{admit, admitted, parent};
use super::parents::{self, HIGH, NONE, slot, sorted, translate};
use vstd::prelude::*;

verus! {
// Native sorting supplies row indices, not an inverse table. Nothing about
// the permutation requires parent-before-child or distinct parent slots.
pub(super) open spec fn permutation(order: Seq<usize>, n: nat) -> bool {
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
pub(super) open spec fn same(start: usize, order: Seq<usize>, pos: u32, out: u32) -> bool {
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

pub(super) open spec fn extra(n: int) -> int { if n > 2 { n-1 } else { 0 } }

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

pub(super) closed spec fn emitted(p: Seq<u32>, words: Seq<[u8; 4]>, i: int) -> bool {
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

fn append(words: &mut Vec<[u8; 4]>, suffix: &[[u8; 4]])
    requires old(words)@.len()+suffix@.len() <= usize::MAX,
    ensures final(words)@ == old(words)@ + suffix@,
{
    let mut i = 0;
    while i < suffix.len()
        invariant i <= suffix@.len(), old(words)@.len()+suffix@.len() <= usize::MAX,
            words@ == old(words)@ + suffix@.take(i as int),
        decreases suffix@.len()-i,
    {
        words.push(suffix[i]);
        assert(words@ =~= old(words)@ + suffix@.take(i+1));
        i += 1;
    }
    assert(suffix@.take(i as int) =~= suffix@);
}

// Self means the same discovery row, not the same numeric position
// before and after sorting. Base parents cannot become local children.
pub(super) open spec fn clean(start: usize, child: usize, src: Seq<u32>) -> bool {
    forall|j: int| 0 <= j < src.len() ==> #[trigger] src[j] != start+child
}

proof fn endpoint(start: usize, order: Seq<usize>, k: int, src: u32, pos: u32)
    requires permutation(order,order.len()), start+order.len() <= NONE,
        0 <= k < order.len(), same(start,order,src,pos),
    ensures parents::legal(pos as int,start as int,k,start+order.len()) == (src != start+order[k]),
{
    if pos >= start && pos-start != k {
        assert(order[pos-start] != order[k]);
    }
}

// Relate the reader's independently masked byte expression to the
// translated vector. The first parent is never part of the EDGE slice.
proof fn payload(p: Seq<u32>, words: Seq<[u8; 4]>, j: int)
    requires 0 <= j < words.len() == extra(p.len() as int), emitted(p,words,j),
        p[j+1] < NONE,
    ensures parent(words[j]) == p[j+1],
{
    let w = words[j];
    assert(value(w) % 0x8000_0000 == p[j+1]);
    assert(parent(w) == value(w) % 0x8000_0000);
}

spec fn fields(p: Seq<u32>, r: (u32,u32), words: Seq<[u8; 4]>) -> bool {
    &&& r.0 == if p.len() == 0 { 0x7000_0000int } else { p[0] as int }
    &&& if p.len() < 2 { r.1 == NONE } else if p.len() == 2 { r.1 == p[1] } else { r.1 >= HIGH }
    &&& words.len() == extra(p.len() as int)
    &&& forall|j: int| 0 <= j < words.len() ==> #[trigger] emitted(p,words,j)
}

proof fn acceptance(start: usize, order: Seq<usize>, k: int, src: Seq<u32>, p: Seq<u32>,
    r: (u32,u32), words: Seq<[u8; 4]>)
    requires permutation(order,order.len()), start+order.len() <= NONE, 0 <= k < order.len(),
        src.len() == p.len(), fields(p,r,words),
        forall|j: int| 0 <= j < src.len() ==> #[trigger] same(start,order,src[j],p[j]),
    ensures admitted(r,words,start as int,k,start+order.len()) == clean(start,order[k],src),
{
    let end = start+order.len();
    if src.len() > 0 {
        assert(same(start,order,src[0],p[0]));
        endpoint(start,order,k,src[0],p[0]);
    }
    if src.len() == 2 {
        assert(same(start,order,src[1],p[1]));
        endpoint(start,order,k,src[1],p[1]);
    }
    assert(parents::shape(r.0,r.1));
    if clean(start,order[k],src) {
        assert(super::graph_admission::direct(r.0,start as int,k,end));
        assert(super::graph_admission::direct(r.1,start as int,k,end));
        assert forall|j: int| 0 <= j < words.len() implies
            parents::legal(parent(#[trigger] words[j]),start as int,k,end) by {
            endpoint(start,order,k,src[j+1],p[j+1]);
            payload(p,words,j);
        }
    } else {
        let j = choose|j: int| 0 <= j < src.len() && src[j] == start+order[k];
        if j > 0 && src.len() > 2 {
            assert(same(start,order,src[j],p[j]));
            endpoint(start,order,k,src[j],p[j]);
            payload(p,words,j-1);
            assert(!parents::legal(parent(words[j-1]),start as int,k,end));
        } else if j == 0 {
            assert(!super::graph_admission::direct(r.0,start as int,k,end));
        } else {
            assert(!super::graph_admission::direct(r.1,start as int,k,end));
        }
        assert(!admitted(r,words,start as int,k,end));
    }
}

pub(super) fn round_trip(start: usize, n: usize, order: &[usize], k: usize, edges: &[u32], cursor: usize,
    suffix: &[[u8; 4]]) -> (r: (usize,Vec<u32>,Vec<[u8; 4]>,bool))
    requires permutation(order@,n as nat), k < n, start+n <= 0x7000_0000,
        forall|i: int| 0 <= i < edges@.len() ==> #[trigger] edges@[i] < start+n,
        cursor+extra(edges@.len() as int)+suffix@.len() < 0x8000_0000,
        4*(cursor+extra(edges@.len() as int)+suffix@.len()) <= usize::MAX,
    ensures r.0 == cursor+extra(edges@.len() as int), r.1@.len() == edges@.len(),
        r.3 == clean(start,order@[k as int],edges@),
        r.2@.len() == extra(edges@.len() as int)+suffix@.len(),
        r.2@.skip(extra(edges@.len() as int)) == suffix@,
        forall|i: int| 0 <= i < extra(edges@.len() as int) ==> #[trigger] emitted(r.1@,r.2@,i),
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
    let ghost prior = words@;
    append(&mut words,suffix);
    assert(words@.skip(prior.len() as int) =~= suffix@);
    let out = if second >= HIGH {
        let index = parents::position(second) as usize;
        assert(index == cursor);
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
    let (own,_) = words.split_at(used/4);
    proof {
        assert(own@ =~= prior);
        acceptance(start,order@,k as int,edges@,p@,(first,second),own@);
    }
    let ok = admit((first,second),own,start,k,start+n);
    (next,out,words,ok)
}

pub(super) type Rows = Seq<Vec<u32>>;

// Count the actual discovery rows named by an order, not a second list
// of lengths whose agreement with the writer would have to be assumed.
#[verifier::opaque]
pub(super) closed spec fn sum(rows: Rows, order: Seq<usize>) -> int
    decreases order.len(),
{
    if order.len() == 0 { 0 } else {
        sum(rows,order.drop_last()) + extra(rows[order.last() as int]@.len() as int)
    }
}

spec fn rank(rows: Rows, order: Seq<usize>, k: int) -> int {
    sum(rows,order.take(k))
}

proof fn step(rows: Rows, order: Seq<usize>, k: int)
    requires 0 <= k < order.len(),
    ensures rank(rows,order,k+1) == rank(rows,order,k) + extra(rows[order[k] as int]@.len() as int),
{
    assert(order.take(k+1).drop_last() =~= order.take(k));
    assert(order.take(k+1).last() == order[k]);
    reveal(sum);
}

proof fn monotone(rows: Rows, order: Seq<usize>, i: int, j: int)
    requires 0 <= i <= j <= order.len(),
    ensures 0 <= rank(rows,order,i) <= rank(rows,order,j),
    decreases j,
{
    if j == 0 { reveal(sum); } else {
        monotone(rows,order,if i == j { i-1 } else { i },j-1);
        step(rows,order,j-1);
    }
}

proof fn erase(rows: Rows, order: Seq<usize>, k: int)
    requires 0 <= k < order.len(),
    ensures sum(rows,order) == sum(rows,order.remove(k)) + extra(rows[order[k] as int]@.len() as int),
    decreases order.len(),
{
    reveal(sum);
    if k+1 == order.len() {
        assert(order.remove(k) =~= order.drop_last());
    } else {
        erase(rows,order.drop_last(),k);
        assert(order.remove(k).drop_last() =~= order.drop_last().remove(k));
        assert(order.remove(k).last() == order.last());
    }
}

pub(super) closed spec fn discovery(n: nat) -> Seq<usize> { Seq::new(n,|i: int| i as usize) }

pub(super) proof fn remove_last(order: Seq<usize>) -> (k: int)
    requires permutation(order,order.len()), 0 < order.len() <= usize::MAX,
    ensures 0 <= k < order.len(), order[k]+1 == order.len(),
        permutation(order.remove(k),order.remove(k).len()),
{
    let last = (order.len()-1) as usize;
    assert(order.contains(last));
    let k = choose|k: int| 0 <= k < order.len() && order[k] == last;
    let rest = order.remove(k);
    assert forall|j: int| 0 <= j < rest.len() implies #[trigger] rest[j] < last by {
        let p = if j < k { j } else { j+1 };
        assert(rest[j] == order[p] && order[p] != order[k]);
    }
    assert forall|i: usize| i < last implies #[trigger] rest.contains(i) by {
        assert(order.contains(i));
        let j = choose|j: int| 0 <= j < order.len() && order[j] == i;
        assert(rest[if j < k { j } else { j-1 }] == i);
    }
    assert forall|i: int,j: int| 0 <= i < rest.len() && 0 <= j < rest.len() && i != j
        implies #[trigger] rest[i] != #[trigger] rest[j] by {
        let a = if i < k { i } else { i+1 };
        let b = if j < k { j } else { j+1 };
        assert(order[a] != order[b]);
    }
    k
}

proof fn reorder(rows: Rows, order: Seq<usize>)
    requires permutation(order,order.len()), order.len() <= rows.len() <= usize::MAX,
    ensures sum(rows,order) == sum(rows,discovery(order.len())),
    decreases order.len(),
{
    if order.len() == 0 { reveal(sum); return; }
    let last = (order.len()-1) as usize;
    let k = remove_last(order);
    let rest = order.remove(k);
    reorder(rows,rest);
    erase(rows,order,k);
    let d = discovery(order.len());
    assert(d.drop_last() =~= discovery(rest.len()));
    assert(d.last() == last);
    reveal(sum);
}

pub(super) open spec fn fits(total: int) -> bool { total < 0x8000_0000 && 4*total <= usize::MAX }

fn size(rows: &[Vec<u32>]) -> (out: Option<usize>)
    ensures ({
        let total = sum(rows@,discovery(rows@.len()));
        &&& (out is Some <==> fits(total))
        &&& out is Some ==> out->Some_0 == total
    }),
{
    let ghost d = discovery(rows@.len());
    let mut total = 0usize;
    let mut i = 0;
    proof { reveal(sum); }
    while i < rows.len()
        invariant d == discovery(rows@.len()), i <= rows@.len(), total == rank(rows@,d,i as int),
        decreases rows@.len()-i,
    {
        proof {
            step(rows@,d,i as int);
            assert(d[i as int] == i);
            monotone(rows@,d,i+1,d.len() as int);
            assert(d.take(d.len() as int) =~= d);
        }
        total = parents::extend(total,rows[i].len())?;
        i += 1;
    }
    assert(d.take(i as int) =~= d);
    if total >= HIGH as usize { return None; }
    total.checked_mul(4)?;
    Some(total)
}

spec fn owns(rows: Rows, order: Seq<usize>, i: int, word: int) -> bool {
    rank(rows,order,i) <= word < rank(rows,order,i+1)
}

proof fn owner(rows: Rows, order: Seq<usize>, n: int, word: int) -> (i: int)
    requires 0 <= n <= order.len(), 0 <= word < rank(rows,order,n),
    ensures 0 <= i < n, owns(rows,order,i,word), rows[order[i] as int]@.len() > 2,
        forall|j: int| 0 <= j < n && #[trigger] owns(rows,order,j,word) ==> j == i,
    decreases n,
{
    if n == 0 { reveal(sum); assert(false); }
    let i = if word < rank(rows,order,n-1) { owner(rows,order,n-1,word) } else { n-1 };
    step(rows,order,i);
    assert forall|j: int| 0 <= j < n && #[trigger] owns(rows,order,j,word) implies j == i by {
        if j < i { monotone(rows,order,j+1,i); }
        if j > i { monotone(rows,order,i+1,j); }
    }
    i
}

// A word belongs to a particular non-first parent, not just to a list.
spec fn stored(start: usize, rows: Rows, order: Seq<usize>, k: int, w: int, x: [u8; 4]) -> bool {
    let src = rows[order[k] as int]@;
    let j = w-rank(rows,order,k)+1;
    &&& 1 <= j < src.len()
    &&& (x[0] >= 128 <==> j+1 == src.len())
    &&& same(start,order,src[j],(value(x) % 0x8000_0000) as u32)
}

pub(super) open spec fn valid_edges(start: usize, rows: Rows) -> bool {
    forall|i: int,j: int| 0 <= i < rows.len() && 0 <= j < rows[i]@.len() ==>
        #[trigger] rows[i]@[j] < start+rows.len()
}

spec fn acceptable(start: usize, rows: Rows, order: Seq<usize>, i: int) -> bool {
    clean(start,order[i],rows[order[i] as int]@)
}

// Assembly visits rows on return. An earlier rejection takes priority
// over a later one, matching the forward reader's first failing ordinal.
pub(super) closed spec fn verdict(start: usize, rows: Rows, order: Seq<usize>, k: int, bad: Option<usize>) -> bool {
    let stop = match bad { Some(i) => i as int, None => order.len() as int };
    &&& k <= stop <= order.len()
    &&& bad is Some ==> stop < order.len() && !acceptable(start,rows,order,stop)
    &&& forall|i: int| k <= i < stop ==> #[trigger] acceptable(start,rows,order,i)
}

proof fn prepend(start: usize, rows: Rows, order: Seq<usize>, k: usize, later: Option<usize>, ok: bool)
    requires k < order.len(), verdict(start,rows,order,k+1,later),
        ok == acceptable(start,rows,order,k as int),
    ensures verdict(start,rows,order,k as int,if ok { later } else { Some(k) }),
{
}

// Compute cursors forward. Compose the byte witnesses on return so that
// each list reader sees the real following lists, not a padded buffer.
fn assemble(start: usize, rows: &[Vec<u32>], order: &[usize], total: usize, k: usize, cursor: usize)
    -> (result: (Vec<[u8; 4]>,Option<usize>))
    requires permutation(order@,rows@.len()), start+rows@.len() <= 0x7000_0000,
        valid_edges(start,rows@), k <= order@.len(), cursor == rank(rows@,order@,k as int),
        total == sum(rows@,order@), fits(total as int),
    ensures cursor+result.0@.len() == total, verdict(start,rows@,order@,k as int,result.1),
        forall|i: int,w: int| k <= i < order@.len() && owns(rows@,order@,i,w) ==>
            #[trigger] stored(start,rows@,order@,i,w,result.0@[w-cursor]),
    decreases order@.len()-k,
{
    if k == order.len() {
        assert(order@.take(k as int) =~= order@);
        return (Vec::new(),None);
    }
    let row = &rows[order[k]];
    proof {
        step(rows@,order@,k as int);
        monotone(rows@,order@,k+1,order@.len() as int);
        assert(order@.take(order@.len() as int) =~= order@);
    }
    let end = parents::extend(cursor,row.len()).unwrap();
    let (tail,later) = assemble(start,rows,order,total,k+1,end);
    let (next,decoded,words,ok) = round_trip(start,rows.len(),order,k,row,cursor,&tail);
    assert(next == end);
    assert forall|i: int,w: int| k <= i < order@.len() && owns(rows@,order@,i,w) implies
        #[trigger] stored(start,rows@,order@,i,w,words@[w-cursor]) by {
        if i == k {
            let j = w-cursor;
            assert(emitted(decoded@,words@,j));
            assert(same(start,order@,row@[j+1],decoded@[j+1]));
            assert(value(words@[j]) % 0x8000_0000 == decoded@[j+1]);
        } else {
            monotone(rows@,order@,k+1,i);
            monotone(rows@,order@,i+1,order@.len() as int);
            assert(stored(start,rows@,order@,i,w,tail@[w-end]));
            assert(words@.skip(end-cursor)[w-end] == words@[w-cursor]);
        }
    }
    proof { prepend(start,rows@,order@,k,later,ok); }
    (words,if ok { later } else { Some(k) })
}

pub(super) closed spec fn covered(start: usize, rows: Rows, order: Seq<usize>, w: int, x: [u8; 4]) -> bool {
    exists|i: int| 0 <= i < order.len() && #[trigger] owns(rows,order,i,w) &&
        stored(start,rows,order,i,w,x) &&
        forall|j: int| 0 <= j < order.len() && #[trigger] owns(rows,order,j,w) ==> j == i
}

// State acceptance independently of sorted order, and exhibit the raw
// slot of the offending discovery row when validation fails.
pub(super) open spec fn no_self(start: usize, rows: Rows) -> bool {
    forall|i: usize| i < rows.len() ==> #[trigger] clean(start,i,rows[i as int]@)
}

pub(super) open spec fn offending(start: usize, rows: Rows, child: usize, j: int) -> bool {
    &&& child < rows.len()
    &&& 0 <= j < rows[child as int]@.len()
    &&& rows[child as int]@[j] == start+child
}

proof fn classification(start: usize, rows: Rows, order: Seq<usize>, bad: Option<usize>)
    requires permutation(order,rows.len()), verdict(start,rows,order,0,bad),
    ensures bad is None <==> no_self(start,rows),
        bad is Some ==> exists|j: int| #[trigger] offending(start,rows,order[bad->Some_0 as int],j),
{
    if let Some(k) = bad {
        let child = order[k as int];
        let src = rows[child as int]@;
        assert(!clean(start,child,src));
        let j = choose|j: int| 0 <= j < src.len() && src[j] == start+child;
        assert(offending(start,rows,child,j));
    } else {
        assert forall|i: usize| i < rows.len() implies #[trigger] clean(start,i,rows[i as int]@) by {
            assert(order.contains(i));
            let k = choose|k: int| 0 <= k < order.len() && order[k] == i;
            assert(acceptable(start,rows,order,k));
        }
    }
}

pub(super) fn layer(start: usize, rows: &[Vec<u32>], order: &[usize]) -> (out: Option<(Vec<[u8; 4]>,Option<usize>)>)
    requires permutation(order@,rows@.len()), start+rows@.len() <= 0x7000_0000, valid_edges(start,rows@),
    ensures out is Some <==> fits(sum(rows@,order@)),
        out is Some ==> verdict(start,rows@,order@,0,out->Some_0.1),
        out is Some && out->Some_0.1 is Some ==> out->Some_0.1->Some_0 < order@.len(),
        out is Some ==> (out->Some_0.1 is None <==> no_self(start,rows@)),
        out is Some && out->Some_0.1 is Some ==> exists|j: int|
            #[trigger] offending(start,rows@,order@[out->Some_0.1->Some_0 as int],j),
        out is Some ==> out->Some_0.0@.len() == sum(rows@,discovery(rows@.len())),
        out is Some ==> forall|w: int| 0 <= w < out->Some_0.0@.len() ==>
            #[trigger] covered(start,rows@,order@,w,out->Some_0.0@[w]),
{
    proof {
        reorder(rows@,order@);
        reveal(sum);
        assert(rank(rows@,order@,0) == 0);
    }
    let total = size(rows)?;
    let (words,bad) = assemble(start,rows,order,total,0,0);
    proof { classification(start,rows@,order@,bad); }
    let complete = parents::complete(total,words.len()*4);
    assert(complete);
    assert forall|w: int| 0 <= w < words@.len() implies
        #[trigger] covered(start,rows@,order@,w,words@[w]) by {
        assert(order@.take(order@.len() as int) =~= order@);
        let i = owner(rows@,order@,order@.len() as int,w);
        assert(stored(start,rows@,order@,i,w,words@[w-0]));
    }
    Some((words,bad))
}
}
