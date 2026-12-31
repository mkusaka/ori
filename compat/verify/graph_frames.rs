//! Check the compressed continuation stack on a path of suspended graph rows.
use super::dates::{self, Generation};
use super::graph_generation::{child, complete, extend, fold, maxima, overflow};
use std::ops::Range;
use vstd::prelude::*;

verus! {
type Frame = (usize,Generation);

// The completed parent may leave its exhausted cursor anywhere in the edge
// array. Only a merge needs to restore its own absolute coordinates.
pub(super) fn restore(p: &[Generation], base: usize, edge: usize, saved: Generation,
    frames: &mut Vec<Frame>, cursor: &mut Range<usize>) -> (g: Generation)
    requires edge < p@.len(), base + p@.len() <= usize::MAX,
        old(cursor).start == old(cursor).end, maxima(p@,edge as int,saved),
        p@.len() > 1 ==> old(frames)@.len() > 0 && old(frames)@.last() == ((base+edge+1) as usize,saved),
    ensures maxima(p@,p@.len() as int,g), final(cursor).start == final(cursor).end,
        final(frames)@ == if p@.len() > 1 { old(frames)@.drop_last() } else { old(frames)@ },
{
    let end = base+p.len();
    let next = dates::resume(frames,&(base..end),cursor,p[edge]).unwrap();
    proof { extend(p@,edge as int,saved,next); }
    if p.len() == 1 { return next; }
    assert(cursor.start == base+edge+1 && cursor.end == end);
    let mut maximum = next;
    while cursor.start < cursor.end
        invariant base+edge+1 <= cursor.start <= cursor.end == base+p@.len(),
            maxima(p@,cursor.start-base,maximum),
        decreases cursor.end-cursor.start,
    {
        let i = cursor.start-base;
        let merged = dates::merge(maximum,p[i]);
        proof { extend(p@,i as int,maximum,merged); }
        maximum = merged;
        cursor.start += 1;
    }
    maximum
}

struct Pending {
    base: usize,
    edge: usize,
    stamp: u64,
    parents: Vec<Generation>,
}

spec fn valid(r: Pending) -> bool {
    r.edge < r.parents@.len() && r.base + r.parents@.len() <= usize::MAX
}

// A path is listed from the deepest suspended row back to the root. Slot
// zero in the resulting history is the newly computed leaf generation.
spec fn resolved(r: Pending, parent: Generation) -> Seq<Generation> {
    r.parents@.update(r.edge as int,parent)
}

spec fn done(path: Seq<Pending>, out: Seq<Generation>, i: int) -> bool {
    child(resolved(path[i],out[i]),path[i].stamp,out[i+1])
}

spec fn history(path: Seq<Pending>, out: Seq<Generation>, leaf: Generation) -> bool {
    &&& 1 <= out.len() <= path.len()+1
    &&& out[0] == leaf
    &&& forall|i: int| 0 <= i < out.len()-1 ==> #[trigger] done(path,out,i)
}

// A hole in the prefix's successor position cannot affect its saved maxima.
proof fn replace(p: Seq<Generation>, i: int, parent: Generation, saved: Generation)
    requires 0 <= i < p.len(), maxima(p,i,saved),
    ensures maxima(p.update(i,parent),i,saved),
{
    if i > 0 {
        let a = choose|a: int| 0 <= a < i && (#[trigger] p[a]).level == saved.level;
        let b = choose|b: int| 0 <= b < i && (#[trigger] p[b]).date == saved.date;
        assert(p.update(i,parent)[a] == p[a]);
        assert(p.update(i,parent)[b] == p[b]);
    }
}

fn walk(path: &[Pending], n: usize, leaf: Generation, frames: &mut Vec<Frame>, cursor: &mut Range<usize>)
    -> (out: Vec<Generation>)
    requires n <= path@.len(), cursor.start == cursor.end,
        forall|i: int| 0 <= i < n ==> #[trigger] valid(path@[i]),
        path@.len() < usize::MAX,
    ensures history(path@,out@,leaf), out@.len() <= n+1,
        out@.len() == n+1 ==> final(frames)@ == old(frames)@ && final(cursor).start == final(cursor).end,
        out@.len() <= n ==> overflow(resolved(path@[out@.len()-1],out@.last())),
    decreases n,
{
    if n == 0 {
        let mut out = Vec::new();
        out.push(leaf);
        return out;
    }
    let row = &path[n-1];
    assert(valid(*row));
    let edge = row.edge;
    let zero = Generation { level: 0, date: 0 };
    let saved = fold(&row.parents,0,edge,zero);
    let remaining = row.base+edge+1..row.base+row.parents.len();
    dates::suspend(frames,row.parents.len(),&remaining,saved);
    let mut out = walk(path,n-1,leaf,frames,cursor);
    if out.len() < n { return out; }
    let parent = out[n-1];
    let mut parents = row.parents.clone();
    parents[edge] = parent;
    proof {
        assert(parents@ =~= resolved(*row,parent));
        replace(row.parents@,edge as int,parent,saved);
    }
    let maximum = restore(&parents,row.base,edge,saved,frames,cursor);
    assert(frames@ =~= old(frames)@);
    if let Some(g) = complete(&parents,row.stamp,maximum) {
        let ghost before = out@;
        out.push(g);
        assert forall|i: int| 0 <= i < out@.len()-1 implies #[trigger] done(path@,out@,i) by {
            if i < n-1 { assert(done(path@,before,i)); }
        }
    }
    out
}
}
