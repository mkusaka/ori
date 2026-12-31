//! Generation and parent admission must agree on the same physical slots.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/history/src/graph/bounds.rs"]
mod bounds;
#[path = "../../crates/fori/history/src/graph/parents.rs"]
mod parents;
#[path = "../../crates/fori/history/src/graph/dates.rs"]
mod dates;
mod graph_path;
mod graph_admission;
mod graph_ordinals;
use dates::Generation;
use graph_path::{earlier, exact, generations, idle, valid};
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
}
