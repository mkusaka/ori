//! Generation and parent admission must agree on the same physical slots.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/history/src/graph/bounds.rs"]
mod bounds;
#[path = "../../crates/fori/history/src/graph/parents.rs"]
mod parents;
#[path = "../../crates/fori/history/src/graph/dates.rs"]
mod dates;
#[path = "../../crates/fori/history/src/graph/search.rs"]
mod search;
use search::row;
mod graph_order;
mod graph_views;
mod graph_lookup;
mod graph_directory;
mod graph_layers;
use graph_directory::names;
mod graph_path;
mod graph_words;
mod graph_overflow;
use graph_overflow::{Row, valid as encodable};
mod graph_admission;
mod graph_ordinals;
use dates::Generation;
use graph_path::{earlier, exact, generations, grow, idle, parent, prefix, recurrence, replay, valid, zero};
use graph_ordinals::{extra, fits, round_trip, same};
use graph_ordinals::{layer, permutation, valid_edges, Rows};
use std::ops::Range;
use vstd::prelude::*;

verus! {
// The writer's per-row vectors must come from the ranges the traversal
// consumed. Do not assume an independent set of nested parent lists.
spec fn image(rows: Rows, ranges: Seq<Range<usize>>, raw: Seq<u32>, i: int) -> bool {
    let r = ranges[i];
    rows[i]@ == raw.subrange(r.start as int,r.end as int)
}

fn split(ranges: &[Range<usize>], raw: &[u32]) -> (rows: Vec<Vec<u32>>)
    requires valid(ranges@,raw@.len()),
    ensures rows@.len() == ranges@.len(),
        forall|i: int| 0 <= i < rows@.len() ==> #[trigger] image(rows@,ranges@,raw@,i),
{
    let mut rows = Vec::new();
    while rows.len() < ranges.len()
        invariant rows@.len() <= ranges@.len(), valid(ranges@,raw@.len()),
            forall|i: int| 0 <= i < rows@.len() ==> #[trigger] image(rows@,ranges@,raw@,i),
        decreases ranges@.len()-rows@.len(),
    {
        let r = &ranges[rows.len()];
        let (_,tail) = raw.split_at(r.start);
        let (part,_) = tail.split_at(r.end-r.start);
        let mut row = Vec::new();
        row.extend_from_slice(part);
        assert(row@ =~= raw@.subrange(r.start as int,r.end as int));
        let ghost prior = rows@;
        rows.push(row);
        assert forall|i: int| 0 <= i < rows@.len() implies #[trigger] image(rows@,ranges@,raw@,i) by {
            if i < prior.len() { assert(image(prior,ranges@,raw@,i)); }
        }
    }
    rows
}

// Only precompleted rows can bypass generation. Their positions still
// need bounds, but they are not assumed free of self edges.
spec fn supplied(initial: Seq<Generation>, ranges: Seq<Range<usize>>, raw: Seq<u32>, i: int, j: int) -> bool {
    &&& 0 <= i < initial.len()
    &&& initial[i].level != 0
    &&& ranges[i].start <= j < ranges[i].end
}

spec fn bounded(start: int, initial: Seq<Generation>, ranges: Seq<Range<usize>>, raw: Seq<u32>) -> bool {
    forall|i: int,j: int| #[trigger] supplied(initial,ranges,raw,i,j) ==> raw[j] < start+initial.len()
}

spec fn self_slot(start: int, initial: Seq<Generation>, ranges: Seq<Range<usize>>, raw: Seq<u32>,
    i: int, j: int) -> bool {
    supplied(initial,ranges,raw,i,j) && raw[j] == start+i
}

spec fn consistent(start: int, initial: Seq<Generation>, ranges: Seq<Range<usize>>, raw: Seq<u32>) -> bool {
    forall|i: int,j: int| !#[trigger] self_slot(start,initial,ranges,raw,i,j)
}

spec fn computed(base: Seq<Generation>, initial: Seq<Generation>, result: Seq<Generation>,
    ranges: Seq<Range<usize>>, stamps: Seq<u64>, raw: Seq<u32>) -> bool {
    forall|i: int| 0 <= i < initial.len() && initial[i].level == 0 ==>
        #[trigger] exact(base,result,raw,ranges[i],stamps[i],i)
}

proof fn transfer(base: Seq<Generation>, initial: Seq<Generation>, result: Seq<Generation>,
    ranges: Seq<Range<usize>>, stamps: Seq<u64>, raw: Seq<u32>, rows: Rows)
    requires initial.len() == result.len() == ranges.len() == stamps.len() == rows.len(),
        base.len()+rows.len() <= 0x7000_0000, valid(ranges,raw.len()),
        bounded(base.len() as int,initial,ranges,raw), computed(base,initial,result,ranges,stamps,raw),
        forall|i: int| 0 <= i < rows.len() ==> #[trigger] image(rows,ranges,raw,i),
    ensures valid_edges(base.len() as usize,rows),
        graph_ordinals::no_self(base.len() as usize,rows) == consistent(base.len() as int,initial,ranges,raw),
        forall|i: usize,j: int| #[trigger] graph_ordinals::offending(base.len() as usize,rows,i,j) ==>
            self_slot(base.len() as int,initial,ranges,raw,i as int,ranges[i as int].start+j),
{
    let start = base.len() as usize;
    assert forall|i: int,j: int| 0 <= i < rows.len() && 0 <= j < rows[i]@.len() implies
        #[trigger] rows[i]@[j] < start+rows.len() &&
        (rows[i]@[j] == start+i ==> self_slot(start as int,initial,ranges,raw,i,ranges[i].start+j)) by {
        assert(image(rows,ranges,raw,i));
        let k = ranges[i].start+j;
        assert(rows[i]@[j] == raw[k]);
        if initial[i].level == 0 {
            earlier(base,result,raw,ranges[i],stamps[i],i,k);
        } else {
            assert(supplied(initial,ranges,raw,i,k));
        }
    }
    if consistent(start as int,initial,ranges,raw) {
        assert forall|i: usize| i < rows.len() implies #[trigger] graph_ordinals::clean(start,i,rows[i as int]@) by {
            assert forall|j: int| 0 <= j < rows[i as int]@.len() implies #[trigger] rows[i as int]@[j] != start+i by {
                assert(!self_slot(start as int,initial,ranges,raw,i as int,ranges[i as int].start+j));
            }
        }
    } else {
        let (i,j) = choose|i: int,j: int| #[trigger] self_slot(start as int,initial,ranges,raw,i,j);
        assert(image(rows,ranges,raw,i));
        assert(rows[i]@[j-ranges[i].start] == raw[j]);
        assert(!graph_ordinals::clean(start,i as usize,rows[i]@));
    }
}

// A walk through newly computed rows spends at least one date unit per
// edge. The last endpoint may be supplied, but no intermediate one may be.
spec fn walk(initial: Seq<Generation>, ranges: Seq<Range<usize>>, raw: Seq<u32>,
    start: int, path: Seq<usize>) -> bool {
    &&& forall|k: int| 0 <= k < path.len() ==> #[trigger] path[k] < initial.len()
    &&& forall|k: int| 0 <= k < path.len()-1 ==> {
        let i = (#[trigger] path[k]) as int;
        &&& initial[i].level == 0
        &&& exists|j: int| ranges[i].start <= j < ranges[i].end && #[trigger] raw[j] == start+path[k+1]
    }
}

proof fn descent(base: Seq<Generation>, initial: Seq<Generation>, result: Seq<Generation>,
    ranges: Seq<Range<usize>>, stamps: Seq<u64>, raw: Seq<u32>, path: Seq<usize>, k: int)
    requires initial.len() == result.len() == ranges.len() == stamps.len(), valid(ranges,raw.len()),
        computed(base,initial,result,ranges,stamps,raw), walk(initial,ranges,raw,base.len() as int,path),
        0 <= k < path.len(),
    ensures result[path[k] as int].date+k <= result[path[0] as int].date,
        k > 0 ==> path[k] != path[0],
    decreases k,
{
    if k > 0 {
        descent(base,initial,result,ranges,stamps,raw,path,k-1);
        let i = path[k-1] as int;
        let j = choose|j: int| ranges[i].start <= j < ranges[i].end && #[trigger] raw[j] == base.len()+path[k];
        earlier(base,result,raw,ranges[i],stamps[i],i,j);
        assert(result[path[k] as int].date < result[i].date);
    }
}

#[verifier::opaque]
spec fn rejected(start: int, initial: Seq<Generation>, ranges: Seq<Range<usize>>, raw: Seq<u32>, i: int) -> bool {
    exists|p: int| #[trigger] self_slot(start,initial,ranges,raw,i,p)
}

proof fn witness(start: int, initial: Seq<Generation>, ranges: Seq<Range<usize>>, raw: Seq<u32>, i: int, j: int)
    requires self_slot(start,initial,ranges,raw,i,j),
    ensures rejected(start,initial,ranges,raw,i),
{
    reveal(rejected);
}

enum Verdict {
    GenerationFailed(graph_path::Failure),
    TooLarge,
    Rejected(usize),
    Accepted,
}

fn check(base: &[Generation], rows: &mut Vec<Generation>, stamps: &[u64],
    ranges: &[Range<usize>], raw: &[u32], order: &[usize]) -> (v: Verdict)
    requires old(rows)@.len() == stamps@.len() == ranges@.len(), idle(old(rows)@),
        base@.len()+ranges@.len() <= 0x7000_0000, permutation(order@,ranges@.len()),
        valid(ranges@,raw@.len()), bounded(base@.len() as int,old(rows)@,ranges@,raw@),
    ensures v is GenerationFailed ==> exists|local: Seq<usize>|
            #[trigger] graph_path::projected(raw@,base@.len() as int,local) &&
            graph_path::evidence(v->GenerationFailed_0,base@.len() as int,ranges@,raw@,local),
        !(v is GenerationFailed) ==> final(rows)@.len() == old(rows)@.len() &&
            computed(base@,old(rows)@,final(rows)@,ranges@,stamps@,raw@),
        v is TooLarge ==> exists|lists: Rows| lists.len() == ranges@.len() &&
            !graph_ordinals::fits(#[trigger] graph_ordinals::sum(lists,order@)) &&
            forall|i: int| 0 <= i < lists.len() ==> #[trigger] image(lists,ranges@,raw@,i),
        (v is Accepted || v is Rejected) ==> (v is Accepted <==> consistent(base@.len() as int,old(rows)@,ranges@,raw@)),
        v is Rejected ==> v->Rejected_0 < order@.len(),
        v is Rejected ==> rejected(base@.len() as int,old(rows)@,ranges@,raw@,order@[v->Rejected_0 as int] as int),
{
    if let Some(f) = generations(base,rows,stamps,ranges,raw) { return Verdict::GenerationFailed(f); }
    let lists = split(ranges,raw);
    proof { transfer(base@,old(rows)@,rows@,ranges@,stamps@,raw@,lists@); }
    let result = layer(base.len(),&lists,order);
    if result.is_none() { return Verdict::TooLarge; }
    let (_,bad) = result.unwrap();
    if let Some(k) = bad {
        proof {
            assert(k < order@.len());
            let i = order@[k as int];
            assert(exists|j: int| #[trigger] graph_ordinals::offending(base@.len() as usize,lists@,i,j));
            let j = choose|j: int| #[trigger] graph_ordinals::offending(base@.len() as usize,lists@,i,j);
            witness(base@.len() as int,old(rows)@,ranges@,raw@,i as int,ranges@[i as int].start+j);
        }
        return Verdict::Rejected(k);
    }
    Verdict::Accepted
}

// F202: materialize the reader's sorted view, not an inverse map supplied
// by the caller. A base position never indexes this layer.
spec fn sorted(rows: Seq<Generation>, order: Seq<usize>, out: Seq<Generation>) -> bool {
    &&& out.len() == order.len()
    &&& forall|k: int| 0 <= k < out.len() ==> #[trigger] out[k] == rows[order[k] as int]
}

fn arrange(rows: &[Generation], order: &[usize]) -> (out: Vec<Generation>)
    requires permutation(order@,rows@.len()),
    ensures sorted(rows@,order@,out@),
{
    let mut out = Vec::new();
    while out.len() < order.len()
        invariant permutation(order@,rows@.len()), out@.len() <= order@.len(),
            forall|k: int| 0 <= k < out@.len() ==> #[trigger] out@[k] == rows@[order@[k] as int],
        decreases order@.len()-out@.len(),
    {
        let i = order[out.len()];
        out.push(rows[i]);
    }
    out
}

fn resolve(base: &[Generation], out: &[Generation], position: u32,
    Ghost(rows): Ghost<Seq<Generation>>, Ghost(order): Ghost<Seq<usize>>, Ghost(src): Ghost<u32>)
    -> (g: Generation)
    requires sorted(rows,order,out@), same(base@.len() as usize,order,src,position),
    ensures g == parent(base@,rows,src),
{
    match parents::local(base.len(),position as usize) {
        Some(k) => out[k],
        None => base[position as usize],
    }
}

// F203: replay the decoded vector, but keep both maximum witnesses in
// the original absolute slot coordinates used by the generation walk.
fn maxima(base: &[Generation], out: &[Generation], decoded: &[u32],
    Ghost(rows): Ghost<Seq<Generation>>, Ghost(order): Ghost<Seq<usize>>,
    Ghost(raw): Ghost<Seq<u32>>, Ghost(r): Ghost<Range<usize>>,
    Ghost(stamp): Ghost<u64>, Ghost(i): Ghost<int>) -> (m: Generation)
    requires idle(base@), sorted(rows,order,out@), 0 <= i < rows.len(),
        r.start <= r.end <= raw.len(), exact(base@,rows,raw,r,stamp,i),
        decoded@.len() == r.end-r.start,
        forall|j: int| 0 <= j < decoded@.len() ==>
            #[trigger] same(base@.len() as usize,order,raw[r.start+j],decoded@[j]),
    ensures prefix(base@,rows,raw,r.start as int,r.end as int,zero(),m),
        m.level <= 0x3fff_ffff, recurrence(rows[i],stamp,m),
{
    let mut m = Generation { level: 0, date: 0 };
    let mut j = 0;
    while j < decoded.len()
        invariant j <= decoded@.len() == r.end-r.start, r.start <= r.end <= raw.len(),
            m.level <= 0x3fff_ffff, prefix(base@,rows,raw,r.start as int,r.start+j,zero(),m),
            idle(base@), sorted(rows,order,out@), 0 <= i < rows.len(), exact(base@,rows,raw,r,stamp,i),
            forall|t: int| 0 <= t < decoded@.len() ==>
                #[trigger] same(base@.len() as usize,order,raw[r.start+t],decoded@[t]),
        decreases decoded@.len()-j,
    {
        let ghost slot = r.start+j;
        let ghost src = raw[slot];
        let g = resolve(base,out,decoded[j],Ghost(rows),Ghost(order),Ghost(src));
        let next = dates::merge(m,g);
        proof {
            earlier(base@,rows,raw,r,stamp,i,slot);
            grow(base@,rows,raw,r.start as int,slot,zero(),m,g,next);
        }
        m = next;
        j += 1;
    }
    proof { replay(base@,rows,raw,r,stamp,i,m); }
    m
}

// F204: check either generation mode for any newly computed sorted row.
// The range's neighbors need not be computed and may use other ranges.
fn validate(base: &[Generation], rows: &[Generation], order: &[usize], k: usize,
    raw: &[u32], r: Range<usize>, stamp: u64, cursor: usize, tail: &[[u8; 4]], corrected: bool)
    -> (m: Generation)
    requires idle(base@), permutation(order@,rows@.len()), k < order@.len(),
        base@.len()+rows@.len() <= 0x7000_0000, r.start <= r.end <= raw@.len(),
        exact(base@,rows@,raw@,r,stamp,order@[k as int] as int),
        fits(cursor+extra(r.end-r.start)+tail@.len()),
    ensures prefix(base@,rows@,raw@,r.start as int,r.end as int,zero(),m),
        recurrence(rows@[order@[k as int] as int],stamp,m),
{
    let out = arrange(rows,order);
    verify_view(base,rows,order,k,raw,r,stamp,cursor,tail,corrected,&out).0
}

fn verify_view(base: &[Generation], rows: &[Generation], order: &[usize], k: usize,
    raw: &[u32], r: Range<usize>, stamp: u64, cursor: usize, tail: &[[u8; 4]], corrected: bool,
    out: &[Generation]) -> (result: (Generation,Vec<[u8; 4]>))
    requires idle(base@), permutation(order@,rows@.len()), k < order@.len(), sorted(rows@,order@,out@),
        base@.len()+rows@.len() <= 0x7000_0000, r.start <= r.end <= raw@.len(),
        exact(base@,rows@,raw@,r,stamp,order@[k as int] as int),
        fits(cursor+extra(r.end-r.start)+tail@.len()),
    ensures prefix(base@,rows@,raw@,r.start as int,r.end as int,zero(),result.0),
        recurrence(rows@[order@[k as int] as int],stamp,result.0),
        result.1@.len() == extra(r.end-r.start)+tail@.len(),
        result.1@.skip(extra(r.end-r.start)) == tail@,
{
    let ghost i = order@[k as int] as int;
    let (_,rest) = raw.split_at(r.start);
    let (edges,_) = rest.split_at(r.end-r.start);
    proof {
        assert forall|j: int| 0 <= j < edges@.len() implies
            #[trigger] edges@[j] < base@.len()+rows@.len() && edges@[j] != base@.len()+i by {
            earlier(base@,rows@,raw@,r,stamp,i,r.start+j);
            assert(edges@[j] == raw@[r.start+j]);
        }
        assert(graph_ordinals::clean(base@.len() as usize,i as usize,edges@));
    }
    let (_,decoded,words,accepted) = round_trip(base.len(),rows.len(),order,k,edges,cursor,tail);
    assert(accepted);
    proof {
        assert forall|j: int| 0 <= j < decoded@.len() implies
            #[trigger] same(base@.len() as usize,order@,raw@[r.start+j],decoded@[j]) by {
            assert(same(base@.len() as usize,order@,edges@[j],decoded@[j]));
        }
    }
    let m = maxima(base,out,&decoded,Ghost(rows@),Ghost(order@),Ghost(raw@),Ghost(r),Ghost(stamp),Ghost(i));
    let child = out[k];
    let packed = dates::pack(child.level,stamp);
    let level = dates::level(packed);
    let (maximum,value) = if corrected { (m.date,child.date) } else { (m.level as u64,level) };
    let invalid = dates::invalid(corrected,maximum,value);
    assert(value > 0 && !invalid);
    (m,words)
}

// F205: remove a discovery index, not a date. Distinct rows can have
// identical timestamps, dates and even identical overflow payloads.
spec fn aligned(src: Seq<Row>, order: Seq<usize>, dst: Seq<Row>) -> bool {
    &&& dst.len() == order.len()
    &&& forall|k: int| 0 <= k < dst.len() ==> #[trigger] dst[k] == src[order[k] as int]
}

proof fn multiplicity(src: Seq<Row>, order: Seq<usize>, dst: Seq<Row>)
    requires permutation(order,src.len()), src.len() <= usize::MAX, aligned(src,order,dst),
    ensures src.to_multiset() == dst.to_multiset(),
    decreases src.len(),
{
    broadcast use vstd::seq_lib::group_to_multiset_ensures;
    if src.len() == 0 { assert(src =~= dst); return; }
    let k = graph_ordinals::remove_last(order);
    assert(dst[k] == src.last());
    assert forall|j: int| 0 <= j < dst.remove(k).len() implies
        #[trigger] dst.remove(k)[j] == src.drop_last()[order.remove(k)[j] as int] by {
        let p = if j < k { j } else { j+1 };
        assert(dst.remove(k)[j] == dst[p]);
        assert(order.remove(k)[j] == order[p]);
    }
    multiplicity(src.drop_last(),order.remove(k),dst.remove(k));
    assert(src.drop_last() =~= src.remove(src.len()-1));
    assert(src.contains(src.last()));
    assert(dst.contains(dst[k]));
    assert(src.to_multiset().count(src.last()) > 0);
    assert(dst.to_multiset().count(dst[k]) > 0);
    assert(src.to_multiset() =~= src.drop_last().to_multiset().insert(src.last()));
    assert(dst.to_multiset() =~= dst.remove(k).to_multiset().insert(dst[k]));
}

spec fn pairs(rows: Seq<Generation>, stamps: Seq<u64>, src: Seq<Row>) -> bool {
    &&& src.len() == rows.len()
    &&& forall|i: int| 0 <= i < src.len() ==> #[trigger] src[i] == (stamps[i],rows[i].date)
}

fn project(rows: &[Generation], stamps: &[u64], order: &[usize]) -> (p: (Vec<Row>,Vec<Row>))
    requires permutation(order@,rows@.len()), stamps@.len() == rows@.len(),
        forall|i: int| 0 <= i < rows@.len() ==> (#[trigger] rows@[i]).date >= stamps@[i] % 0x4_0000_0000,
    ensures pairs(rows@,stamps@,p.0@), aligned(p.0@,order@,p.1@), encodable(p.0@), encodable(p.1@),
        p.0@.to_multiset() == p.1@.to_multiset(),
{
    let mut src = Vec::new();
    let mut dst = Vec::new();
    while src.len() < rows.len()
        invariant permutation(order@,rows@.len()), stamps@.len() == rows@.len(),
            src@.len() == dst@.len() <= rows@.len(),
            forall|i: int| 0 <= i < src@.len() ==> #[trigger] src@[i] == (stamps@[i],rows@[i].date),
            forall|k: int| 0 <= k < dst@.len() ==> #[trigger] dst@[k] ==
                (stamps@[order@[k] as int],rows@[order@[k] as int].date),
        decreases rows@.len()-src@.len(),
    {
        let i = src.len();
        let j = order[i];
        src.push((stamps[i],rows[i].date));
        dst.push((stamps[j],rows[j].date));
    }
    proof { multiplicity(src@,order@,dst@); }
    (src,dst)
}

// F206: one shared overflow image serves all reads, including rows that
// precede later appends. Use the packed time, never the untruncated stamp.
fn decode(rows: &[Generation], order: &[usize], src: &[Row], dst: &[Row]) -> (out: Vec<Generation>)
    requires permutation(order@,rows@.len()), idle(rows@), src@.len() == rows@.len() < 0x8000_0000,
        aligned(src@,order@,dst@), encodable(src@), encodable(dst@),
        src@.to_multiset() == dst@.to_multiset(), graph_overflow::count(dst@)*8 <= usize::MAX,
        forall|i: int| 0 <= i < rows@.len() ==> (#[trigger] src@[i]).1 == rows@[i].date,
    ensures sorted(rows@,order@,out@),
{
    let (words,wide) = graph_overflow::encode(src,dst);
    let mut out = Vec::new();
    while out.len() < order.len()
        invariant permutation(order@,rows@.len()), idle(rows@), aligned(src@,order@,dst@),
            encodable(dst@), graph_overflow::history(dst@,words@,wide@), wide@.len()*8 <= usize::MAX,
            out@.len() <= words@.len() == order@.len(),
            forall|i: int| 0 <= i < rows@.len() ==> (#[trigger] src@[i]).1 == rows@[i].date,
            forall|k: int| 0 <= k < out@.len() ==> #[trigger] out@[k] == rows@[order@[k] as int],
        decreases order@.len()-out@.len(),
    {
        let k = out.len();
        let i = order[k];
        let (stamp,level) = graph_words::fields(rows[i].level,dst[k].0);
        let date = graph_overflow::lookup(dst,&words,&wide,k,stamp).unwrap();
        assert(date == rows@[i as int].date);
        out.push(Generation { level: level as u32, date });
    }
    out
}

// F207: the child and every local parent now come from the readback.
fn readback(base: &[Generation], rows: &[Generation], order: &[usize], k: usize,
    raw: &[u32], r: Range<usize>, stamps: &[u64], cursor: usize, tail: &[[u8; 4]]) -> (m: Generation)
    requires idle(base@), idle(rows@), permutation(order@,rows@.len()), k < order@.len(),
        base@.len()+rows@.len() <= 0x7000_0000, r.start <= r.end <= raw@.len(),
        stamps@.len() == rows@.len(), 8*rows@.len() <= usize::MAX,
        forall|i: int| 0 <= i < rows@.len() ==> (#[trigger] rows@[i]).date >= stamps@[i] % 0x4_0000_0000,
        exact(base@,rows@,raw@,r,stamps@[order@[k as int] as int],order@[k as int] as int),
        fits(cursor+extra(r.end-r.start)+tail@.len()),
    ensures prefix(base@,rows@,raw@,r.start as int,r.end as int,zero(),m),
        recurrence(rows@[order@[k as int] as int],stamps@[order@[k as int] as int],m),
{
    let out = image_dates(rows,stamps,order);
    verify_view(base,rows,order,k,raw,r,stamps[order[k]],cursor,tail,true,&out).0
}

fn image_dates(rows: &[Generation], stamps: &[u64], order: &[usize]) -> (out: Vec<Generation>)
    requires idle(rows@), permutation(order@,rows@.len()), rows@.len() < 0x8000_0000,
        stamps@.len() == rows@.len(), 8*rows@.len() <= usize::MAX,
        forall|i: int| 0 <= i < rows@.len() ==> (#[trigger] rows@[i]).date >= stamps@[i] % 0x4_0000_0000,
    ensures sorted(rows@,order@,out@),
{
    let (src,dst) = project(rows,stamps,order);
    proof { graph_overflow::bound(dst@); }
    decode(rows,order,&src,&dst)
}

// F208: only a fresh plan establishes every equation. A nonzero input
// level would allow the traversal to skip the corresponding stamp.
spec fn fresh(initial: Seq<Generation>) -> bool {
    forall|i: int| 0 <= i < initial.len() ==> (#[trigger] initial[i]).level == 0
}

spec fn solved(base: Seq<Generation>, rows: Seq<Generation>, stamps: Seq<u64>,
    ranges: Seq<Range<usize>>, raw: Seq<u32>) -> bool {
    forall|i: int| 0 <= i < rows.len() ==> #[trigger] exact(base,rows,raw,ranges[i],stamps[i],i)
}

proof fn writable(base: Seq<Generation>, rows: Seq<Generation>, stamps: Seq<u64>,
    ranges: Seq<Range<usize>>, raw: Seq<u32>)
    requires rows.len() == stamps.len() == ranges.len(), solved(base,rows,stamps,ranges,raw),
    ensures idle(rows), forall|i: int| 0 <= i < rows.len() ==>
        (#[trigger] rows[i]).date >= stamps[i] >= stamps[i] % 0x4_0000_0000,
{
    assert forall|i: int| 0 <= i < rows.len() implies {
        &&& (#[trigger] rows[i]).date >= stamps[i] >= stamps[i] % 0x4_0000_0000
        &&& 0 < rows[i].level <= 0x3fff_ffff
    } by { graph_path::floor(base,rows,raw,ranges[i],stamps[i],i); }
}

// F209: measure the actual suffix. The cursor advances on descent and
// the following EDGE words are available on return, including empty lists.
#[verifier::opaque]
spec fn remaining(ranges: Seq<Range<usize>>, order: Seq<usize>, k: int) -> nat
    decreases order.len()-k,
{
    if k < 0 || k >= order.len() { 0 } else {
        let r = ranges[order[k] as int];
        (extra(r.end-r.start) as nat) + remaining(ranges,order,k+1)
    }
}

spec fn checked(base: Seq<Generation>, rows: Seq<Generation>, raw: Seq<u32>,
    ranges: Seq<Range<usize>>, stamps: Seq<u64>, order: Seq<usize>, k: int, m: Generation) -> bool {
    let i = order[k] as int;
    let r = ranges[i];
    &&& prefix(base,rows,raw,r.start as int,r.end as int,zero(),m)
    &&& recurrence(rows[i],stamps[i],m)
    &&& rows[i].date > m.date
}

// The maxima vector is in return order, so a push never shifts any
// previously checked rank. The EDGE stream itself is in forward order.
fn suffix(base: &[Generation], rows: &[Generation], stamps: &[u64], ranges: &[Range<usize>],
    raw: &[u32], order: &[usize], out: &[Generation], k: usize, cursor: usize)
    -> (result: (Vec<Generation>,Vec<[u8; 4]>))
    requires idle(base@), permutation(order@,rows@.len()), k <= order@.len(),
        sorted(rows@,order@,out@), base@.len()+rows@.len() <= 0x7000_0000,
        rows@.len() == ranges@.len() == stamps@.len(), valid(ranges@,raw@.len()),
        solved(base@,rows@,stamps@,ranges@,raw@), fits(cursor+remaining(ranges@,order@,k as int)),
    ensures result.0@.len() == order@.len()-k, result.1@.len() == remaining(ranges@,order@,k as int),
        forall|j: int| k <= j < order@.len() ==> #[trigger] checked(base@,rows@,raw@,ranges@,stamps@,
            order@,j,result.0@[order@.len()-1-j]),
    decreases order@.len()-k,
{
    proof { reveal(remaining); }
    if k == order.len() { return (Vec::new(),Vec::new()); }
    let i = order[k];
    let r = ranges[i].start..ranges[i].end;
    let next = parents::extend(cursor,r.end-r.start).unwrap();
    let (mut values,tail) = suffix(base,rows,stamps,ranges,raw,order,out,k+1,next);
    let (m,words) = verify_view(base,rows,order,k,raw,r,stamps[i],cursor,&tail,true,out);
    let ghost before = values@;
    values.push(m);
    assert forall|j: int| k <= j < order@.len() implies #[trigger] checked(base@,rows@,raw@,ranges@,
        stamps@,order@,j,values@[order@.len()-1-j]) by {
        if j > k {
            assert(checked(base@,rows@,raw@,ranges@,stamps@,order@,j,before[order@.len()-1-j]));
        }
    }
    (values,words)
}

// F210: one traversal and one decoded generation vector for the entire
// layer. No per-row equation, level or date floor is supplied by the caller.
fn complete(base: &[Generation], rows: &mut Vec<Generation>, stamps: &[u64],
    ranges: &[Range<usize>], raw: &[u32], order: &[usize])
    -> (result: Result<(Vec<Generation>,Vec<Generation>,Vec<[u8; 4]>),graph_path::Failure>)
    requires idle(base@), fresh(old(rows)@), permutation(order@,old(rows)@.len()),
        old(rows)@.len() == stamps@.len() == ranges@.len(), valid(ranges@,raw@.len()),
        base@.len()+order@.len() <= 0x7000_0000, 8*order@.len() <= usize::MAX,
        fits(remaining(ranges@,order@,0) as int),
    ensures result is Err ==> exists|local: Seq<usize>|
            #[trigger] graph_path::projected(raw@,base@.len() as int,local) &&
            graph_path::evidence(result->Err_0,base@.len() as int,ranges@,raw@,local),
        result is Ok ==> {
            let (out,values,words) = result->Ok_0;
            &&& final(rows)@.len() == order@.len()
            &&& sorted(final(rows)@,order@,out@)
            &&& values@.len() == order@.len()
            &&& words@.len() == remaining(ranges@,order@,0)
            &&& forall|j: int| 0 <= j < order@.len() ==> #[trigger] checked(base@,final(rows)@,raw@,
                ranges@,stamps@,order@,j,values@[order@.len()-1-j])
        },
{
    if let Some(f) = generations(base,rows,stamps,ranges,raw) { return Err(f); }
    proof { writable(base@,rows@,stamps@,ranges@,raw@); }
    let out = image_dates(rows,stamps,order);
    let (values,words) = suffix(base,rows,stamps,ranges,raw,order,&out,0,0);
    Ok((out,values,words))
}

// F212: the OIDL image and the generation image use the same permutation.
// No assumption about the order of discovery IDs or the queried rank.
proof fn identify(ids: Seq<Vec<u8>>, order: Seq<usize>, bytes: Seq<u8>, key: Seq<u8>, hit: Option<usize>)
    requires permutation(order,ids.len()), order.len() <= usize::MAX, names(ids,order,bytes,key.len() as int),
        forall|k: usize| k < order.len() && #[trigger] row(bytes,key.len() as int,k as int) == key ==> hit == Some(k),
        hit is Some ==> hit->Some_0 < order.len() && row(bytes,key.len() as int,hit->Some_0 as int) == key,
    ensures forall|i: usize| i < ids.len() ==> ((#[trigger] ids[i as int])@ == key <==>
        hit is Some && order[hit->Some_0 as int] == i),
{
    assert forall|i: usize| i < ids.len() implies ((#[trigger] ids[i as int])@ == key <==>
        hit is Some && order[hit->Some_0 as int] == i) by {
        assert(order.contains(i));
        let k = choose|k: int| 0 <= k < order.len() && order[k] == i;
        let q = k as usize;
        assert(row(bytes,key.len() as int,q as int) == ids[i as int]@);
        if ids[i as int]@ == key { assert(hit == Some(q)); }
        if hit is Some { assert(row(bytes,key.len() as int,hit->Some_0 as int) == key); }
    }
}

// F213: only a validated hit can select a decoded pair. The reverse
// index belongs to the maxima stack, never to the generation vector.
enum Lookup {
    Rejected,
    Miss,
    Hit(usize,Generation,Generation),
}

fn lookup(f: &[u32], file: &[u8], origin: usize, bytes: &[u8], key: &[u8], paged: bool,
    order: &[usize], out: &[Generation], values: &[Generation], Ghost(ids): Ghost<Seq<Vec<u8>>>)
    -> (result: Lookup)
    requires permutation(order@,ids.len()), out@.len() == values@.len() == order@.len(),
        f@.len() == 256, f@[255] == order@.len(), key@.len() == 20 || key@.len() == 32,
        graph_views::image(file@,origin,bytes@), bytes@.len() == f@[255]*key@.len(),
        names(ids,order@,bytes@,key@.len() as int),
    ensures graph_lookup::well_formed(f@,bytes@,key@.len() as int) ==> !(result is Rejected),
        result is Miss ==> forall|i: usize| i < ids.len() ==> (#[trigger] ids[i as int])@ != key@,
        result is Hit ==> {
            let k = result->Hit_0;
            &&& k < order@.len()
            &&& result->Hit_1 == out@[k as int]
            &&& result->Hit_2 == values@[order@.len()-1-k]
            &&& forall|i: usize| i < ids.len() ==> ((#[trigger] ids[i as int])@ == key@ <==> order@[k as int] == i)
        },
{
    let Some(hit) = graph_lookup::check(f,file,origin,bytes,key,paged) else { return Lookup::Rejected; };
    proof { identify(ids,order@,bytes@,key@,hit); }
    match hit {
        None => Lookup::Miss,
        Some(k) => Lookup::Hit(k,out[k],values[values.len()-1-k]),
    }
}

fn find(base: &[Generation], rows: &mut Vec<Generation>, stamps: &[u64], ranges: &[Range<usize>],
    raw: &[u32], order: &[usize], f: &[u32], file: &[u8], origin: usize, bytes: &[u8], key: &[u8],
    paged: bool, Ghost(ids): Ghost<Seq<Vec<u8>>>) -> (result: Result<Lookup,graph_path::Failure>)
    requires idle(base@), fresh(old(rows)@), permutation(order@,old(rows)@.len()),
        old(rows)@.len() == stamps@.len() == ranges@.len() == ids.len(), valid(ranges@,raw@.len()),
        base@.len()+order@.len() <= 0x7000_0000, 8*order@.len() <= usize::MAX,
        fits(remaining(ranges@,order@,0) as int), f@.len() == 256, f@[255] == order@.len(),
        key@.len() == 20 || key@.len() == 32, graph_views::image(file@,origin,bytes@),
        bytes@.len() == f@[255]*key@.len(), names(ids,order@,bytes@,key@.len() as int),
    ensures result is Err ==> exists|local: Seq<usize>|
            #[trigger] graph_path::projected(raw@,base@.len() as int,local) &&
            graph_path::evidence(result->Err_0,base@.len() as int,ranges@,raw@,local),
        result is Ok ==> match result->Ok_0 {
            Lookup::Rejected => !graph_lookup::well_formed(f@,bytes@,key@.len() as int),
            Lookup::Miss => forall|i: usize| i < ids.len() ==> (#[trigger] ids[i as int])@ != key@,
            Lookup::Hit(k,g,m) => {
                &&& k < order@.len()
                &&& g == final(rows)@[order@[k as int] as int]
                &&& checked(base@,final(rows)@,raw@,ranges@,stamps@,order@,k as int,m)
                &&& forall|i: usize| i < ids.len() ==> ((#[trigger] ids[i as int])@ == key@ <==> order@[k as int] == i)
            },
        },
{
    let (out,values,_) = complete(base,rows,stamps,ranges,raw,order)?;
    Ok(lookup(f,file,origin,bytes,key,paged,order,&out,&values,Ghost(ids)))
}

fn written(base: &[Generation], rows: &mut Vec<Generation>, stamps: &[u64], ranges: &[Range<usize>],
    raw: &[u32], order: &[usize], ids: &[Vec<u8>], key: &[u8], paged: bool)
    -> (result: Result<Lookup,graph_path::Failure>)
    requires idle(base@), fresh(old(rows)@), permutation(order@,old(rows)@.len()),
        old(rows)@.len() == stamps@.len() == ranges@.len() == ids@.len(), valid(ranges@,raw@.len()),
        base@.len()+order@.len() <= 0x7000_0000, 8*order@.len() <= usize::MAX,
        fits(remaining(ranges@,order@,0) as int), key@.len() == 20 || key@.len() == 32,
        graph_directory::input(ids@,order@,key@.len() as int), ids@.len()*key@.len() <= usize::MAX,
    ensures result is Err ==> exists|local: Seq<usize>|
            #[trigger] graph_path::projected(raw@,base@.len() as int,local) &&
            graph_path::evidence(result->Err_0,base@.len() as int,ranges@,raw@,local),
        result is Ok ==> match result->Ok_0 {
            Lookup::Rejected => false,
            Lookup::Miss => forall|i: usize| i < ids@.len() ==> (#[trigger] ids@[i as int])@ != key@,
            Lookup::Hit(k,g,m) => {
                &&& k < order@.len()
                &&& g == final(rows)@[order@[k as int] as int]
                &&& checked(base@,final(rows)@,raw@,ranges@,stamps@,order@,k as int,m)
                &&& forall|i: usize| i < ids@.len() ==> ((#[trigger] ids@[i as int])@ == key@ <==> order@[k as int] == i)
            },
        },
{
    let (f,bytes) = graph_directory::directory(ids,order,key.len());
    assert(bytes@.subrange(0,bytes@.len() as int) =~= bytes@);
    find(base,rows,stamps,ranges,raw,order,&f,&bytes,0,&bytes,key,paged,Ghost(ids@))
}
}
