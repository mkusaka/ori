//! Relate the active row markers, full child path and sparse merge frames.
use super::dates::{self, Generation, Visit};
use std::ops::Range;
use vstd::prelude::*;

verus! {
type Frame = (usize,Generation);

proof fn membership(s: Seq<usize>, x: usize, i: usize)
    ensures s.push(x).contains(i) == (s.contains(i) || i == x),
{
    if s.contains(i) {
        let k = choose|k: int| 0 <= k < s.len() && s[k] == i;
        assert(s.push(x)[k] == i);
    }
    if i == x { assert(s.push(x)[s.len() as int] == i); }
    if s.push(x).contains(i) {
        let k = choose|k: int| 0 <= k < s.len()+1 && s.push(x)[k] == i;
        if k < s.len() { assert(s[k] == i); }
    }
}

spec fn marked(rows: Seq<Generation>, path: Seq<usize>, current: usize) -> bool {
    &&& current < rows.len()
    &&& !path.contains(current)
    &&& forall|i: usize| i < rows.len() ==> {
        let level = (#[trigger] rows[i as int]).level;
        if i == current || path.contains(i) { level == 0x8000_0000 }
        else { level <= 0x3fff_ffff }
    }
}

spec fn link(r: Range<usize>, edges: Seq<usize>, next: usize, parent: usize) -> bool {
    &&& r.start < next <= r.end <= edges.len()
    &&& edges[next-1] == parent
}

// saved records every continuation, even those absent from the real stack.
// Each link points from a suspended child to the next row on this path.
#[verifier::opaque]
spec fn chain(ranges: Seq<Range<usize>>, edges: Seq<usize>, path: Seq<usize>, current: usize,
    saved: Seq<Frame>, frames: Seq<Frame>) -> bool
    decreases path.len(),
{
    &&& path.len() == saved.len()
    &&& current < ranges.len()
    &&& !path.contains(current)
    &&& if path.len() == 0 { frames.len() == 0 } else {
        let child = path.last();
        let r = ranges[child as int];
        let merge = r.end > r.start + 1;
        &&& child < ranges.len()
        &&& link(r,edges,saved.last().0,current)
        &&& merge ==> frames.len() > 0 && frames.last() == saved.last()
        &&& chain(ranges,edges,path.drop_last(),child,saved.drop_last(),
            if merge { frames.drop_last() } else { frames })
    }
}

fn begin(rows: &mut Vec<Generation>, root: usize, ranges: &[Range<usize>], edges: &[usize])
    requires root < old(rows)@.len() == ranges@.len(), old(rows)@[root as int].level == 0,
        forall|i: int| 0 <= i < old(rows)@.len() ==> (#[trigger] old(rows)@[i]).level <= 0x3fff_ffff,
    ensures marked(final(rows)@,Seq::empty(),root),
        final(rows)@ == old(rows)@.update(root as int,final(rows)@[root as int]),
        chain(ranges@,edges@,Seq::empty(),root,Seq::empty(),Seq::empty()),
        final(rows)@.len() == old(rows)@.len(),
{
    dates::enter(&mut rows[root]);
    proof { reveal(chain); }
}

proof fn push(ranges: Seq<Range<usize>>, edges: Seq<usize>, path: Seq<usize>, current: usize,
    saved: Seq<Frame>, frames: Seq<Frame>, parent: usize, f: Frame)
    requires chain(ranges,edges,path,current,saved,frames), current < ranges.len(),
        parent < ranges.len(), parent != current, !path.contains(parent),
        link(ranges[current as int],edges,f.0,parent),
    ensures chain(ranges,edges,path.push(current),parent,saved.push(f),
        if ranges[current as int].end > ranges[current as int].start+1 { frames.push(f) } else { frames }),
{
    reveal(chain);
    assert(path.push(current).drop_last() =~= path);
    assert(saved.push(f).drop_last() =~= saved);
    assert(frames.push(f).drop_last() =~= frames);
    assert(!path.push(current).contains(parent));
}

// A positive-length walk is witnessed by actual edge slots, not just markers.
#[verifier::opaque]
spec fn reaches(ranges: Seq<Range<usize>>, edges: Seq<usize>, a: usize, b: usize, n: int) -> bool
    decreases n,
{
    if n <= 0 { a == b } else {
        exists|x: usize, next: usize| x < ranges.len() &&
            #[trigger] link(ranges[x as int],edges,next,b) && reaches(ranges,edges,a,x,n-1)
    }
}

proof fn route(ranges: Seq<Range<usize>>, edges: Seq<usize>, path: Seq<usize>, current: usize,
    saved: Seq<Frame>, frames: Seq<Frame>, a: usize) -> (n: int)
    requires chain(ranges,edges,path,current,saved,frames), a == current || path.contains(a),
    ensures 0 <= n <= path.len(), reaches(ranges,edges,a,current,n),
    decreases path.len(),
{
    reveal(reaches);
    if a == current { return 0; }
    reveal(chain);
    let x = path.last();
    assert(path =~= path.drop_last().push(x));
    membership(path.drop_last(),x,a);
    let r = ranges[x as int];
    let prior = if r.end > r.start+1 { frames.drop_last() } else { frames };
    let k = route(ranges,edges,path.drop_last(),x,saved.drop_last(),prior,a);
    assert(link(ranges[x as int],edges,saved.last().0,current));
    k+1
}

// An edge to the current row or any suspended child closes a directed cycle.
// A completed sibling is no longer on that path and is safe to reuse.
fn advance(rows: &mut Vec<Generation>, path: &mut Vec<usize>, frames: &mut Vec<Frame>,
    ranges: &[Range<usize>], edges: &[usize], current: usize, edge: usize,
    maximum: Generation, Ghost(saved): Ghost<Seq<Frame>>) -> (result: Visit)
    requires old(rows)@.len() == ranges@.len(), current < ranges@.len(),
        marked(old(rows)@,old(path)@,current), chain(ranges@,edges@,old(path)@,current,saved,old(frames)@),
        ranges@[current as int].start <= edge < ranges@[current as int].end <= edges@.len(),
        edges@[edge as int] < ranges@.len(),
    ensures ({
        let p = edges@[edge as int];
        &&& result is Cycle <==> p == current || old(path)@.contains(p)
        &&& result is Cycle ==> exists|n: int| 1 <= n <= old(path)@.len()+1 && #[trigger] reaches(ranges@,edges@,p,p,n)
        &&& result is Reuse <==> 0 < old(rows)@[p as int].level <= 0x3fff_ffff
        &&& result is Descend <==> old(rows)@[p as int].level == 0
        &&& !(result is Descend) ==> final(rows)@ == old(rows)@ && final(frames)@ == old(frames)@ && final(path)@ == old(path)@
        &&& result is Descend ==> {
            &&& final(path)@ == old(path)@.push(current)
            &&& marked(final(rows)@,final(path)@,p)
            &&& chain(ranges@,edges@,final(path)@,p,saved.push(((edge+1) as usize,maximum)),final(frames)@)
            &&& final(rows)@.len() == old(rows)@.len()
            &&& forall|i: int| 0 <= i < old(rows)@.len() && i != p ==> #[trigger] final(rows)@[i] == old(rows)@[i]
        }
    }),
{
    let p = edges[edge];
    let action = dates::follow(rows[p].level,current,path);
    proof {
        if action is Cycle {
            let n = route(ranges@,edges@,old(path)@,current,saved,old(frames)@,p);
            assert(link(ranges@[current as int],edges@,(edge+1) as usize,p));
            assert(reaches(ranges@,edges@,p,p,n+1)) by { reveal(reaches); }
        }
    }
    if let Visit::Descend = action {
        let r = &ranges[current];
        let next = edge+1;
        dates::suspend(frames,r.end-r.start,&(next..r.end),maximum);
        dates::enter(&mut rows[p]);
        proof {
            push(ranges@,edges@,old(path)@,current,saved,old(frames)@,p,(next,maximum));
            assert forall|i: usize| i < rows@.len() implies {
                let level = (#[trigger] rows@[i as int]).level;
                if i == p || path@.contains(i) { level == 0x8000_0000 } else { level <= 0x3fff_ffff }
            } by {
                membership(old(path)@,current,i);
                assert(old(rows)@[i as int].level <= 0x3fff_ffff || old(rows)@[i as int].level == 0x8000_0000);
            }
        }
    }
    action
}

// A base edge has no local endpoint. Use an out-of-range sentinel only in
// the proof projection so it cannot witness a local cycle.
pub(super) closed spec fn projected(raw: Seq<u32>, start: int, local: Seq<usize>) -> bool {
    &&& local.len() == raw.len()
    &&& forall|i: int| 0 <= i < raw.len() ==> #[trigger] local[i] ==
        if raw[i] < start { usize::MAX } else { (raw[i]-start) as usize }
}

fn project(raw: &[u32], start: usize) -> (local: Vec<usize>)
    ensures projected(raw@,start as int,local@),
{
    let mut local = Vec::new();
    while local.len() < raw.len()
        invariant local@.len() <= raw@.len(),
            forall|i: int| 0 <= i < local@.len() ==> #[trigger] local@[i] ==
                if raw@[i] < start { usize::MAX } else { (raw@[i]-start) as usize },
        decreases raw@.len()-local@.len(),
    {
        let pos = raw[local.len()] as usize;
        local.push(match super::parents::local(start,pos) { Some(i) => i, None => usize::MAX });
    }
    local
}

// Distinguish a malformed global position from a base position. The
// subtraction alone must not turn a past-end local parent into a base read.
enum Source {
    Base(usize),
    Local(usize),
    Invalid,
}

fn source(start: usize, n: usize, pos: usize) -> (r: Source)
    ensures match r {
        Source::Base(i) => i == pos && pos < start,
        Source::Local(i) => i < n && start+i == pos,
        Source::Invalid => pos >= start+n,
    },
{
    match super::parents::local(start,pos) {
        None => Source::Base(pos),
        Some(i) => if i < n { Source::Local(i) } else { Source::Invalid },
    }
}

pub(super) open spec fn ready(base: Seq<Generation>, rows: Seq<Generation>, pos: u32) -> bool {
    if pos < base.len() { true } else {
        &&& pos < base.len()+rows.len()
        &&& 0 < rows[pos-base.len()].level <= 0x3fff_ffff
    }
}

pub(super) open spec fn parent(base: Seq<Generation>, rows: Seq<Generation>, pos: u32) -> Generation {
    if pos < base.len() { base[pos as int] } else { rows[pos-base.len()] }
}

pub(super) open spec fn prefix(base: Seq<Generation>, rows: Seq<Generation>, raw: Seq<u32>, lo: int, hi: int,
    saved: Generation, g: Generation) -> bool {
    &&& saved.level <= g.level && saved.date <= g.date
    &&& forall|i: int| lo <= i < hi ==> {
        let r = parent(base,rows,#[trigger] raw[i]);
        &&& ready(base,rows,raw[i])
        &&& r.level <= g.level && r.date <= g.date
    }
    &&& g.level == saved.level || exists|i: int| lo <= i < hi && parent(base,rows,#[trigger] raw[i]).level == g.level
    &&& g.date == saved.date || exists|i: int| lo <= i < hi && parent(base,rows,#[trigger] raw[i]).date == g.date
}

pub(super) proof fn grow(base: Seq<Generation>, rows: Seq<Generation>, raw: Seq<u32>, lo: int, i: int,
    saved: Generation, g: Generation, p: Generation, next: Generation)
    requires 0 <= lo <= i < raw.len(), prefix(base,rows,raw,lo,i,saved,g),
        ready(base,rows,raw[i]), p == parent(base,rows,raw[i]),
        next.level == if g.level >= p.level { g.level } else { p.level },
        next.date == if g.date >= p.date { g.date } else { p.date },
    ensures prefix(base,rows,raw,lo,i+1,saved,next),
{
    if next.level != saved.level && next.level != p.level {
        let j = choose|j: int| lo <= j < i && parent(base,rows,#[trigger] raw[j]).level == g.level;
        assert(parent(base,rows,raw[j]).level == next.level);
    }
    if next.date != saved.date && next.date != p.date {
        let j = choose|j: int| lo <= j < i && parent(base,rows,#[trigger] raw[j]).date == g.date;
        assert(parent(base,rows,raw[j]).date == next.date);
    }
}

// Scan from an arbitrary resumed cursor through the first edge that needs
// the active-path machinery. No completed local parent may push a frame.
fn scan(base: &[Generation], rows: &[Generation], raw: &[u32], cursor: &mut Range<usize>,
    current: usize, path: &mut Vec<usize>, saved: Generation) -> (out: (Generation,Option<usize>))
    requires old(cursor).start <= old(cursor).end <= raw@.len(), marked(rows@,old(path)@,current),
    ensures final(path)@ == old(path)@, final(cursor).end == old(cursor).end,
        ({
            let stop = match out.1 { Some(i) => i, None => old(cursor).end };
            &&& old(cursor).start <= stop <= old(cursor).end
            &&& prefix(base@,rows@,raw@,old(cursor).start as int,stop as int,saved,out.0)
            &&& out.1 is None ==> final(cursor).start == old(cursor).end
            &&& out.1 is Some ==> stop < old(cursor).end && final(cursor).start == stop+1 &&
                !ready(base@,rows@,raw@[stop as int])
        }),
{
    let mut g = saved;
    loop
        invariant old(cursor).start <= cursor.start <= cursor.end == old(cursor).end <= raw@.len(),
            path@ == old(path)@, marked(rows@,path@,current),
            prefix(base@,rows@,raw@,old(cursor).start as int,cursor.start as int,saved,g),
        decreases cursor.end-cursor.start,
    {
        let Some(edge) = dates::edge(cursor) else { return (g,None); };
        let pos = raw[edge] as usize;
        let p = match source(base.len(),rows.len(),pos) {
            Source::Invalid => return (g,Some(edge)),
            Source::Base(i) => base[i],
            Source::Local(i) => {
                let p = rows[i];
                if p.level == 0 || p.level == 0x8000_0000 { return (g,Some(edge)); }
                let visit = dates::follow(p.level,current,path);
                assert(visit is Reuse);
                p
            }
        };
        let next = dates::merge(g,p);
        proof { grow(base@,rows@,raw@,old(cursor).start as int,edge as int,saved,g,p,next); }
        g = next;
    }
}

// Join the scan to F175 at the exact slot consumed by the production
// iterator. Invalid positions stop before either stack can change.
enum Stop {
    End,
    Bad,
    Cycle,
    Descend(usize),
}

fn segment(base: &[Generation], rows: &mut Vec<Generation>, path: &mut Vec<usize>, frames: &mut Vec<Frame>,
    ranges: &[Range<usize>], raw: &[u32], local: &[usize], current: usize, cursor: &mut Range<usize>,
    saved: Generation, Ghost(stack): Ghost<Seq<Frame>>) -> (out: (Generation,Stop))
    requires projected(raw@,base@.len() as int,local@), old(rows)@.len() == ranges@.len(), current < ranges@.len(),
        marked(old(rows)@,old(path)@,current), chain(ranges@,local@,old(path)@,current,stack,old(frames)@),
        ranges@[current as int].start <= old(cursor).start <= old(cursor).end == ranges@[current as int].end <= raw@.len(),
    ensures final(cursor).end == old(cursor).end, final(cursor).start <= final(cursor).end,
        !(out.1 is Descend) ==> final(path)@ == old(path)@ && final(frames)@ == old(frames)@ && final(rows)@ == old(rows)@,
        ({
            let next = final(cursor).start;
            let i = next-1;
            &&& !(out.1 is End) ==> old(cursor).start <= i < old(cursor).end
            &&& prefix(base@,old(rows)@,raw@,old(cursor).start as int,if out.1 is End { next as int } else { i },saved,out.0)
            &&& match out.1 {
                Stop::End => next == old(cursor).end,
                Stop::Bad => raw@[i] >= base@.len()+old(rows)@.len(),
                Stop::Cycle => local@[i] < ranges@.len() && exists|n: int| 1 <= n <= old(path)@.len()+1 &&
                    #[trigger] reaches(ranges@,local@,local@[i],local@[i],n),
                Stop::Descend(p) => {
                    &&& raw@[i] == base@.len()+p
                    &&& final(path)@ == old(path)@.push(current)
                    &&& p < old(rows)@.len() && old(rows)@[p as int].level == 0
                    &&& final(rows)@ == old(rows)@.update(p as int,final(rows)@[p as int])
                    &&& marked(final(rows)@,final(path)@,p)
                    &&& chain(ranges@,local@,final(path)@,p,stack.push((next,out.0)),final(frames)@)
                },
            }
        }),
{
    let (maximum,stop) = scan(base,rows,raw,cursor,current,path,saved);
    let Some(edge) = stop else { return (maximum,Stop::End); };
    let pos = raw[edge] as usize;
    assert(pos >= base@.len());
    let p = local[edge];
    assert(p + base@.len() == pos);
    if p >= rows.len() { return (maximum,Stop::Bad); }
    let action = advance(rows,path,frames,ranges,local,current,edge,maximum,Ghost(stack));
    assert(!(action is Reuse));
    if let Visit::Cycle = action {
        assert(exists|n: int| 1 <= n <= old(path)@.len()+1 && #[trigger] reaches(ranges@,local@,p,p,n));
        (maximum,Stop::Cycle)
    } else {
        assert(rows@ =~= old(rows)@.update(p as int,rows@[p as int]));
        assert(chain(ranges@,local@,path@,p,stack.push((cursor.start,maximum)),frames@));
        (maximum,Stop::Descend(p))
    }
}

fn unwind(rows: &mut Vec<Generation>, path: &mut Vec<usize>, frames: &mut Vec<Frame>,
    ranges: &[Range<usize>], edges: &[usize], current: usize, completed: Generation,
    cursor: &mut Range<usize>, Ghost(saved): Ghost<Seq<Frame>>) -> (result: Option<(usize,Generation)>)
    requires old(rows)@.len() == ranges@.len(), current < ranges@.len(),
        marked(old(rows)@,old(path)@,current), chain(ranges@,edges@,old(path)@,current,saved,old(frames)@),
        old(cursor).start == old(cursor).end, 0 < completed.level <= 0x3fff_ffff,
    ensures final(rows)@ == old(rows)@.update(current as int,completed),
        result is None <==> old(path)@.len() == 0,
        result is None ==> final(frames)@.len() == 0 && final(path)@.len() == 0 &&
            forall|i: int| 0 <= i < final(rows)@.len() ==> (#[trigger] final(rows)@[i]).level <= 0x3fff_ffff,
        result is Some ==> {
            let (child,g) = result->Some_0;
            let r = ranges@[child as int];
            let (next,prev) = saved.last();
            &&& saved.len() > 0
            &&& child == old(path)@.last() && final(path)@ == old(path)@.drop_last()
            &&& marked(final(rows)@,final(path)@,child)
            &&& chain(ranges@,edges@,final(path)@,child,saved.drop_last(),final(frames)@)
            &&& link(r,edges@,next,current)
            &&& if r.end == r.start+1 {
                g == completed && final(cursor).start == final(cursor).end
            } else {
                &&& final(cursor).start == next && final(cursor).end == r.end
                &&& g.level == if prev.level >= completed.level { prev.level } else { completed.level }
                &&& g.date == if prev.date >= completed.date { prev.date } else { completed.date }
            }
        },
{
    proof { reveal(chain); }
    rows[current] = completed;
    assert(rows.len() == rows@.len());
    let Some(child) = path.pop() else {
        assert forall|i: int| 0 <= i < rows@.len() implies (#[trigger] rows@[i]).level <= 0x3fff_ffff by {
            let j = i as usize;
            assert(!old(path)@.contains(j));
            assert(old(rows)@[j as int].level <= 0x3fff_ffff || j == current);
        }
        return None;
    };
    assert(old(path)@ =~= path@.push(child));
    assert(child == old(path)@.last());
    assert(child < ranges@.len());
    assert(link(ranges@[child as int],edges@,saved.last().0,current));
    let maximum = dates::resume(frames,&ranges[child],cursor,completed).unwrap();
    proof {
        assert forall|i: usize| i < rows@.len() implies {
            let level = (#[trigger] rows@[i as int]).level;
            if i == child || path@.contains(i) { level == 0x8000_0000 } else { level <= 0x3fff_ffff }
        } by {
            membership(path@,child,i);
            assert(old(rows)@[i as int].level <= 0x3fff_ffff || old(rows)@[i as int].level == 0x8000_0000);
        }
    }
    assert(chain(ranges@,edges@,path@,child,saved.drop_last(),frames@));
    assert(marked(rows@,path@,child));
    Some((child,maximum))
}

// Charge each unseen row once for entry and once for completion. A scan
// handles an arbitrary run of reused edges before spending another unit.
spec fn cost(g: Generation) -> nat {
    if g.level == 0 { 2 } else if g.level == 0x8000_0000 { 1 } else { 0 }
}

#[verifier::opaque]
spec fn budget(s: Seq<Generation>) -> nat
    decreases s.len(),
{
    if s.len() == 0 { 0 } else { budget(s.drop_last()) + cost(s.last()) }
}

proof fn spend(s: Seq<Generation>, i: int, g: Generation)
    requires 0 <= i < s.len(), cost(s[i]) == cost(g)+1,
    ensures budget(s.update(i,g))+1 == budget(s),
    decreases s.len(),
{
    reveal(budget);
    let t = s.update(i,g);
    if i == s.len()-1 {
        assert(t.drop_last() =~= s.drop_last());
    } else {
        assert(t.drop_last() =~= s.drop_last().update(i,g));
        spend(s.drop_last(),i,g);
    }
}

pub(super) closed spec fn kept(s: Seq<Generation>, t: Seq<Generation>) -> bool {
    &&& s.len() == t.len()
    &&& forall|i: int| 0 <= i < s.len() && cost(s[i]) == 0 ==> #[trigger] t[i] == s[i]
}

proof fn progress(initial: Seq<Generation>, before: Seq<Generation>, after: Seq<Generation>, i: int)
    requires kept(initial,before), 0 <= i < before.len(), after == before.update(i,after[i]),
        cost(before[i]) == cost(after[i])+1,
    ensures kept(initial,after), kept(before,after), budget(after)+1 == budget(before),
{
    spend(before,i,after[i]);
    assert(cost(initial[i]) != 0);
}

pub(super) open spec fn valid(ranges: Seq<Range<usize>>, n: nat) -> bool {
    forall|i: int| 0 <= i < ranges.len() ==> (#[trigger] ranges[i]).start <= ranges[i].end <= n
}

pub(super) open spec fn idle(s: Seq<Generation>) -> bool {
    forall|i: int| 0 <= i < s.len() ==> (#[trigger] s[i]).level <= 0x3fff_ffff
}

// The linear shortcut leaves an exhausted cursor in the coordinates of
// the last completed row. Only a nonempty cursor needs to name this row.
spec fn pending(r: Range<usize>, cursor: Range<usize>) -> bool {
    cursor.start == cursor.end || r.start <= cursor.start < cursor.end == r.end
}

pub(super) enum Failure {
    Invalid(usize),
    Cycle(usize),
    Overflow(usize,Generation),
}

pub(super) closed spec fn evidence(f: Failure, start: int, ranges: Seq<Range<usize>>, raw: Seq<u32>, local: Seq<usize>) -> bool {
    match f {
        Failure::Invalid(i) => i < raw.len() && raw[i as int] >= start+ranges.len(),
        Failure::Cycle(p) => p < ranges.len() && exists|n: int| n > 0 && #[trigger] reaches(ranges,local,p,p,n),
        Failure::Overflow(i,g) => i < ranges.len() && g.date == u64::MAX,
    }
}

proof fn cycle(start: int, ranges: Seq<Range<usize>>, raw: Seq<u32>, local: Seq<usize>, p: usize, n: int)
    requires p < ranges.len(), n > 0, reaches(ranges,local,p,p,n),
    ensures evidence(Failure::Cycle(p),start,ranges,raw,local),
{
}

pub(super) open spec fn zero() -> Generation { Generation { level: 0, date: 0 } }

// The two maxima can come from different slots. Join their witnesses
// separately; neither part needs to have a single greatest parent.
proof fn join(base: Seq<Generation>, rows: Seq<Generation>, raw: Seq<u32>, lo: int, mid: int, hi: int,
    saved: Generation, g: Generation)
    requires 0 <= lo <= mid <= hi <= raw.len(), prefix(base,rows,raw,lo,mid,zero(),saved),
        prefix(base,rows,raw,mid,hi,saved,g),
    ensures prefix(base,rows,raw,lo,hi,zero(),g),
{
    if g.level != 0 {
        let a = if g.level == saved.level { lo } else { mid };
        let b = if g.level == saved.level { mid } else { hi };
        let j = choose|j: int| a <= j < b && parent(base,rows,#[trigger] raw[j]).level == g.level;
        assert(parent(base,rows,raw[j]).level == g.level);
    }
    if g.date != 0 {
        let a = if g.date == saved.date { lo } else { mid };
        let b = if g.date == saved.date { mid } else { hi };
        let j = choose|j: int| a <= j < b && parent(base,rows,#[trigger] raw[j]).date == g.date;
        assert(parent(base,rows,raw[j]).date == g.date);
    }
}

proof fn stable(base: Seq<Generation>, s: Seq<Generation>, t: Seq<Generation>, raw: Seq<u32>,
    lo: int, hi: int, g: Generation)
    requires kept(s,t), 0 <= lo <= hi <= raw.len(), prefix(base,s,raw,lo,hi,zero(),g),
    ensures prefix(base,t,raw,lo,hi,zero(),g),
{
    assert forall|i: int| lo <= i < hi implies ready(base,t,#[trigger] raw[i]) &&
        parent(base,t,raw[i]) == parent(base,s,raw[i]) by {
        let j = raw[i]-base.len();
        if j >= 0 {
            assert(cost(s[j]) == 0);
            assert(t[j] == s[j]);
        }
    }
    if g.level != 0 {
        let j = choose|j: int| lo <= j < hi && parent(base,s,#[trigger] raw[j]).level == g.level;
        assert(parent(base,t,raw[j]).level == g.level);
    }
    if g.date != 0 {
        let j = choose|j: int| lo <= j < hi && parent(base,s,#[trigger] raw[j]).date == g.date;
        assert(parent(base,t,raw[j]).date == g.date);
    }
}

// The suspended slot itself is not ready until its parent returns.
#[verifier::opaque]
spec fn saved_prefixes(base: Seq<Generation>, s: Seq<Generation>, raw: Seq<u32>, ranges: Seq<Range<usize>>,
    path: Seq<usize>, stack: Seq<Frame>) -> bool
    decreases stack.len(),
{
    &&& path.len() == stack.len()
    &&& stack.len() > 0 ==> {
        let (next,g) = stack.last();
        let r = ranges[path.last() as int];
        &&& path.last() < ranges.len()
        &&& r.start < next <= r.end <= raw.len()
        &&& prefix(base,s,raw,r.start as int,next-1,zero(),g)
        &&& saved_prefixes(base,s,raw,ranges,path.drop_last(),stack.drop_last())
    }
}

proof fn retain(base: Seq<Generation>, s: Seq<Generation>, t: Seq<Generation>, raw: Seq<u32>,
    ranges: Seq<Range<usize>>, path: Seq<usize>, stack: Seq<Frame>)
    requires kept(s,t), saved_prefixes(base,s,raw,ranges,path,stack),
    ensures saved_prefixes(base,t,raw,ranges,path,stack),
    decreases stack.len(),
{
    reveal(saved_prefixes);
    if stack.len() > 0 {
        let (next,g) = stack.last();
        stable(base,s,t,raw,ranges[path.last() as int].start as int,next-1,g);
        retain(base,s,t,raw,ranges,path.drop_last(),stack.drop_last());
    }
}

spec fn at(r: Range<usize>, cursor: Range<usize>) -> int {
    if cursor.start == cursor.end { r.end as int } else { cursor.start as int }
}

proof fn returned(base: Seq<Generation>, rows: Seq<Generation>, raw: Seq<u32>, local: Seq<usize>,
    r: Range<usize>, f: Frame, current: usize, g: Generation)
    requires projected(raw,base.len() as int,local), link(r,local,f.0,current),
        current < rows.len(), 0 < rows[current as int].level <= 0x3fff_ffff,
        raw.len() <= usize::MAX, rows.len() <= usize::MAX,
        prefix(base,rows,raw,r.start as int,f.0-1,zero(),f.1),
        ({
            let p = rows[current as int];
            if r.end == r.start+1 { g == p } else {
                &&& g.level == if f.1.level >= p.level { f.1.level } else { p.level }
                &&& g.date == if f.1.date >= p.date { f.1.date } else { p.date }
            }
        }),
    ensures prefix(base,rows,raw,r.start as int,f.0 as int,zero(),g),
{
    let i = f.0-1;
    assert(local[i] == current);
    assert(raw[i] == base.len()+current);
    if r.end == r.start+1 { assert(f.1 == zero()); }
    grow(base,rows,raw,r.start as int,i,zero(),f.1,rows[current as int],g);
}

pub(super) open spec fn recurrence(g: Generation, stamp: u64, m: Generation) -> bool {
    &&& g.level == if m.level < 0x3fff_ffff { m.level+1 } else { 0x3fff_ffffint }
    &&& g.date == if stamp > m.date { stamp as int } else { m.date+1 }
}

#[verifier::opaque]
pub(super) closed spec fn exact(base: Seq<Generation>, rows: Seq<Generation>, raw: Seq<u32>, r: Range<usize>,
    stamp: u64, i: int) -> bool {
    exists|m: Generation| #[trigger] prefix(base,rows,raw,r.start as int,r.end as int,zero(),m) &&
        recurrence(rows[i],stamp,m)
}

// The stamp floor applies even to an empty parent range.
pub(super) proof fn floor(base: Seq<Generation>, rows: Seq<Generation>, raw: Seq<u32>,
    r: Range<usize>, stamp: u64, i: int)
    requires 0 <= i < rows.len(), exact(base,rows,raw,r,stamp,i),
    ensures rows[i].date >= stamp >= stamp % 0x4_0000_0000,
        0 < rows[i].level <= 0x3fff_ffff,
{
    reveal(exact);
    let m = choose|m: Generation| #[trigger] prefix(base,rows,raw,r.start as int,r.end as int,zero(),m) &&
        recurrence(rows[i],stamp,m);
    assert(rows[i].date >= stamp);
}

// A second scan can attain its maxima at different occurrences. Compare
// the two fields independently, including the zero seed of an empty list.
proof fn dominated(base: Seq<Generation>, rows: Seq<Generation>, raw: Seq<u32>,
    lo: int, hi: int, a: Generation, b: Generation)
    requires prefix(base,rows,raw,lo,hi,zero(),a), prefix(base,rows,raw,lo,hi,zero(),b),
    ensures a.level <= b.level, a.date <= b.date,
{
    if a.level != 0 {
        let j = choose|j: int| lo <= j < hi && parent(base,rows,#[trigger] raw[j]).level == a.level;
        assert(parent(base,rows,raw[j]).level <= b.level);
    }
    if a.date != 0 {
        let j = choose|j: int| lo <= j < hi && parent(base,rows,#[trigger] raw[j]).date == a.date;
        assert(parent(base,rows,raw[j]).date <= b.date);
    }
}

pub(super) proof fn replay(base: Seq<Generation>, rows: Seq<Generation>, raw: Seq<u32>, r: Range<usize>,
    stamp: u64, i: int, read: Generation)
    requires 0 <= i < rows.len(), exact(base,rows,raw,r,stamp,i),
        prefix(base,rows,raw,r.start as int,r.end as int,zero(),read),
    ensures recurrence(rows[i],stamp,read),
{
    reveal(exact);
    let m = choose|m: Generation| #[trigger] prefix(base,rows,raw,r.start as int,r.end as int,zero(),m) &&
        recurrence(rows[i],stamp,m);
    dominated(base,rows,raw,r.start as int,r.end as int,m,read);
    dominated(base,rows,raw,r.start as int,r.end as int,read,m);
}

// Even when levels saturate, a successful corrected date strictly
// exceeds every consumed parent date. This also rules out a self edge.
pub(super) proof fn earlier(base: Seq<Generation>, rows: Seq<Generation>, raw: Seq<u32>,
    r: Range<usize>, stamp: u64, i: int, j: int)
    requires 0 <= i < rows.len(), r.start <= j < r.end <= raw.len(), exact(base,rows,raw,r,stamp,i),
    ensures ready(base,rows,raw[j]), raw[j] < base.len()+rows.len(), raw[j] != base.len()+i,
        raw[j] < base.len() ==> base[raw[j] as int].date < rows[i].date,
        raw[j] >= base.len() ==> rows[raw[j]-base.len()].date < rows[i].date,
{
    reveal(exact);
    let m = choose|m: Generation| #[trigger] prefix(base,rows,raw,r.start as int,r.end as int,zero(),m) &&
        recurrence(rows[i],stamp,m);
    assert(parent(base,rows,raw[j]).date <= m.date < rows[i].date);
}

// Previously computed input rows are trusted, not revalidated. Every
// other completed row must still satisfy its equation in the latest view.
#[verifier::opaque]
spec fn solved(base: Seq<Generation>, initial: Seq<Generation>, rows: Seq<Generation>,
    stamps: Seq<u64>, raw: Seq<u32>, ranges: Seq<Range<usize>>) -> bool {
    forall|i: int| 0 <= i < rows.len() && initial[i].level == 0 && cost(rows[i]) == 0 ==>
        #[trigger] exact(base,rows,raw,ranges[i],stamps[i],i)
}

proof fn preserve(base: Seq<Generation>, initial: Seq<Generation>, s: Seq<Generation>, t: Seq<Generation>,
    stamps: Seq<u64>, raw: Seq<u32>, ranges: Seq<Range<usize>>, k: int)
    requires solved(base,initial,s,stamps,raw,ranges), kept(s,t), valid(ranges,raw.len()),
        s.len() == ranges.len() == stamps.len() == initial.len(), 0 <= k < s.len(),
        t == s.update(k,t[k]), cost(t[k]) == 0 ==> exact(base,t,raw,ranges[k],stamps[k],k),
    ensures solved(base,initial,t,stamps,raw,ranges),
{
    reveal(solved);
    reveal(exact);
    assert forall|i: int| 0 <= i < t.len() && initial[i].level == 0 && cost(t[i]) == 0
        implies #[trigger] exact(base,t,raw,ranges[i],stamps[i],i) by {
        if i != k {
            let r = ranges[i];
            assert(exact(base,s,raw,r,stamps[i],i));
            let m = choose|m: Generation| #[trigger] prefix(base,s,raw,r.start as int,r.end as int,zero(),m) &&
                recurrence(s[i],stamps[i],m);
            stable(base,s,t,raw,r.start as int,r.end as int,m);
            assert(recurrence(t[i],stamps[i],m));
        }
    }
}

proof fn completed(base: Seq<Generation>, s: Seq<Generation>, t: Seq<Generation>, raw: Seq<u32>,
    r: Range<usize>, stamp: u64, i: int, m: Generation)
    requires kept(s,t), 0 <= i < t.len(), r.start <= r.end <= raw.len(),
        prefix(base,s,raw,r.start as int,r.end as int,zero(),m), recurrence(t[i],stamp,m),
    ensures exact(base,t,raw,r,stamp,i),
{
    reveal(exact);
    stable(base,s,t,raw,r.start as int,r.end as int,m);
}

fn traverse(base: &[Generation], rows: &mut Vec<Generation>, stamps: &[u64],
    ranges: &[Range<usize>], raw: &[u32], local: &[usize], root: usize,
    Ghost(initial): Ghost<Seq<Generation>>) -> (failure: Option<Failure>)
    requires projected(raw@,base@.len() as int,local@), valid(ranges@,raw@.len()),
        root < old(rows)@.len() == ranges@.len() == stamps@.len(),
        idle(old(rows)@), old(rows)@[root as int].level == 0,
        initial.len() == old(rows)@.len(), solved(base@,initial,old(rows)@,stamps@,raw@,ranges@),
    ensures failure is None ==> solved(base@,initial,final(rows)@,stamps@,raw@,ranges@),
        failure is Some ==> evidence(failure->Some_0,base@.len() as int,ranges@,raw@,local@),
        failure is None ==> idle(final(rows)@) && kept(old(rows)@,final(rows)@) &&
        cost(final(rows)@[root as int]) == 0 && budget(final(rows)@) < budget(old(rows)@),
{
    let mut path = Vec::new();
    let mut frames = Vec::new();
    let ghost mut stack: Seq<Frame> = Seq::empty();
    let mut current = root;
    begin(rows,root,ranges,local);
    proof {
        progress(old(rows)@,old(rows)@,rows@,root as int);
        preserve(base@,initial,old(rows)@,rows@,stamps@,raw@,ranges@,root as int);
        reveal(saved_prefixes);
    }
    let mut cursor = ranges[root].start..ranges[root].end;
    let mut maximum = Generation { level: 0, date: 0 };
    loop
        invariant
            projected(raw@,base@.len() as int,local@), valid(ranges@,raw@.len()),
            root < rows@.len() == ranges@.len() == stamps@.len(),
            current < rows@.len(), rows@[root as int].level != 0,
            kept(old(rows)@,rows@), budget(rows@) < budget(old(rows)@),
            initial.len() == rows@.len(), solved(base@,initial,rows@,stamps@,raw@,ranges@),
            marked(rows@,path@,current), chain(ranges@,local@,path@,current,stack,frames@),
            pending(ranges@[current as int],cursor),
            saved_prefixes(base@,rows@,raw@,ranges@,path@,stack),
            prefix(base@,rows@,raw@,ranges@[current as int].start as int,
                at(ranges@[current as int],cursor),zero(),maximum),
        decreases budget(rows@),
    {
        let ghost before = rows@;
        let ghost prior = path@;
        let ghost lo = ranges@[current as int].start as int;
        let ghost mid = cursor.start as int;
        if cursor.start != cursor.end {
            let ghost depth = path@.len();
            let (g,stop) = segment(base,rows,&mut path,&mut frames,ranges,raw,local,current,
                &mut cursor,maximum,Ghost(stack));
            match stop {
                Stop::Descend(p) => {
                    proof {
                        progress(old(rows)@,before,rows@,p as int);
                        preserve(base@,initial,before,rows@,stamps@,raw@,ranges@,p as int);
                        join(base@,before,raw@,lo,mid,cursor.start-1,maximum,g);
                        stable(base@,before,rows@,raw@,lo,cursor.start-1,g);
                        retain(base@,before,rows@,raw@,ranges@,prior,stack);
                        assert(path@.drop_last() =~= prior);
                        assert(stack.push((cursor.start,g)).drop_last() =~= stack);
                        stack = stack.push((cursor.start,g));
                        reveal(saved_prefixes);
                    }
                    current = p;
                    cursor = ranges[p].start..ranges[p].end;
                    maximum = Generation { level: 0, date: 0 };
                    continue;
                },
                Stop::End => {
                    proof { join(base@,before,raw@,lo,mid,cursor.start as int,maximum,g); }
                    maximum = g;
                },
                Stop::Bad => return Some(Failure::Invalid(cursor.start-1)),
                Stop::Cycle => {
                    let p = local[cursor.start-1];
                    proof {
                        let n = choose|n: int| 1 <= n <= depth+1 && #[trigger] reaches(ranges@,local@,p,p,n);
                        cycle(base@.len() as int,ranges@,raw@,local@,p,n);
                    }
                    return Some(Failure::Cycle(p));
                },
            }
        }
        assert(prefix(base@,before,raw@,lo,ranges@[current as int].end as int,zero(),maximum));
        let level = dates::next_level(maximum.level);
        let Some(date) = dates::next_date(stamps[current],maximum.date) else {
            return Some(Failure::Overflow(current,maximum));
        };
        let result = unwind(rows,&mut path,&mut frames,ranges,local,current,
            Generation { level, date },&mut cursor,Ghost(stack));
        proof {
            assert(before[current as int].level == 0x8000_0000);
            progress(old(rows)@,before,rows@,current as int);
            completed(base@,before,rows@,raw@,ranges@[current as int],stamps@[current as int],current as int,maximum);
            preserve(base@,initial,before,rows@,stamps@,raw@,ranges@,current as int);
        }
        let Some((child,g)) = result else {
            assert(rows@[root as int].level <= 0x3fff_ffff);
            return None;
        };
        proof {
            retain(base@,before,rows@,raw@,ranges@,prior,stack);
            reveal(saved_prefixes);
            assert(rows.len() == rows@.len());
            returned(base@,rows@,raw@,local@,ranges@[child as int],stack.last(),current,g);
            stack = stack.drop_last();
        }
        current = child;
        maximum = g;
    }
}

// Disconnected tips start new walks. A previous walk may already have
// completed a later root; neither its date nor its level can change again.
pub(super) fn generations(base: &[Generation], rows: &mut Vec<Generation>, stamps: &[u64],
    ranges: &[Range<usize>], raw: &[u32]) -> (failure: Option<Failure>)
    requires valid(ranges@,raw@.len()), old(rows)@.len() == ranges@.len() == stamps@.len(),
        idle(old(rows)@),
    ensures failure is Some ==> exists|local: Seq<usize>| #[trigger] projected(raw@,base@.len() as int,local) &&
            evidence(failure->Some_0,base@.len() as int,ranges@,raw@,local),
        failure is None ==> forall|i: int| 0 <= i < final(rows)@.len() && old(rows)@[i].level == 0 ==>
            #[trigger] exact(base@,final(rows)@,raw@,ranges@[i],stamps@[i],i),
        failure is None ==> final(rows)@.len() == old(rows)@.len(),
        failure is None ==> kept(old(rows)@,final(rows)@) &&
        forall|i: int| 0 <= i < final(rows)@.len() ==> 0 < (#[trigger] final(rows)@[i]).level <= 0x3fff_ffff,
{
    let local = project(raw,base.len());
    proof { reveal(solved); }
    let mut root = 0;
    while root < rows.len()
        invariant root <= rows@.len() == ranges@.len() == stamps@.len(),
            valid(ranges@,raw@.len()), projected(raw@,base@.len() as int,local@),
            idle(rows@), kept(old(rows)@,rows@),
            solved(base@,old(rows)@,rows@,stamps@,raw@,ranges@),
            forall|i: int| 0 <= i < root ==> cost(#[trigger] rows@[i]) == 0,
        decreases rows@.len()-root,
    {
        let ghost before = rows@;
        if rows[root].level == 0 {
            let failure = traverse(base,rows,stamps,ranges,raw,&local,root,Ghost(old(rows)@));
            if failure.is_some() { return failure; }
            assert forall|i: int| 0 <= i < root implies cost(#[trigger] rows@[i]) == 0 by {
                assert(cost(before[i]) == 0);
            }
            assert forall|i: int| 0 <= i < old(rows)@.len() && cost(old(rows)@[i]) == 0
                implies #[trigger] rows@[i] == old(rows)@[i] by {
                assert(before[i] == old(rows)@[i]);
            }
        }
        root += 1;
    }
    None
}
}
