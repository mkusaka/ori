//! Check a merge continuation against the entire ordered list of resolved parents.
use super::dates::{self, Generation};
use vstd::prelude::*;

verus! {
// Neither bound alone is enough: the maximum must actually be attained.
// The two witnesses need not be the same parent.
pub(super) open spec fn maxima(p: Seq<Generation>, n: int, g: Generation) -> bool {
    &&& 0 <= n <= p.len()
    &&& forall|i: int| 0 <= i < n ==> (#[trigger] p[i]).level <= g.level && p[i].date <= g.date
    &&& n == 0 ==> g.level == 0 && g.date == 0
    &&& n > 0 ==> exists|i: int| 0 <= i < n && (#[trigger] p[i]).level == g.level
    &&& n > 0 ==> exists|j: int| 0 <= j < n && (#[trigger] p[j]).date == g.date
}

pub(super) proof fn extend(p: Seq<Generation>, n: int, saved: Generation, next: Generation)
    requires maxima(p,n,saved), n < p.len(),
        next.level == if saved.level >= p[n].level { saved.level } else { p[n].level },
        next.date == if saved.date >= p[n].date { saved.date } else { p[n].date },
    ensures maxima(p,n+1,next),
{
    if next.level != p[n].level {
        let i = choose|i: int| 0 <= i < n && (#[trigger] p[i]).level == saved.level;
        assert(p[i].level == next.level);
    }
    if next.date != p[n].date {
        let j = choose|j: int| 0 <= j < n && (#[trigger] p[j]).date == saved.date;
        assert(p[j].date == next.date);
    }
}

pub(super) fn fold(p: &[Generation], start: usize, end: usize, saved: Generation) -> (g: Generation)
    requires start <= end <= p@.len(), maxima(p@,start as int,saved),
    ensures maxima(p@,end as int,g),
{
    let mut g = saved;
    let mut i = start;
    while i < end
        invariant i <= end <= p@.len(), maxima(p@,i as int,g),
        decreases end-i,
    {
        let next = dates::merge(g,p[i]);
        proof { extend(p@,i as int,g,next); }
        g = next;
        i += 1;
    }
    g
}

// Suspend at any edge, then supply just that parent before visiting the suffix.
// With one parent the writer assigns the completed parent directly.
fn resume(p: &[Generation], edge: usize) -> (g: Generation)
    requires edge <= p@.len(),
    ensures maxima(p@,p@.len() as int,g),
{
    let zero = Generation { level: 0, date: 0 };
    let saved = fold(p,0,edge,zero);
    if edge == p.len() { return saved; }
    let mut frames = Vec::new();
    let remaining = edge+1..p.len();
    dates::suspend(&mut frames,p.len(),&remaining,saved);
    let mut exhausted = 0..0;
    let g = super::graph_frames::restore(p,0,edge,saved,&mut frames,&mut exhausted);
    assert(frames@.len() == 0);
    g
}

pub(super) open spec fn overflow(p: Seq<Generation>) -> bool {
    exists|i: int| 0 <= i < p.len() && (#[trigger] p[i]).date == u64::MAX
}

// State the result without a supplied maximum or a particular traversal order.
pub(super) open spec fn child(p: Seq<Generation>, stamp: u64, g: Generation) -> bool {
    &&& 1 <= g.level <= 0x3fff_ffff
    &&& g.date >= stamp && g.date >= 1
    &&& forall|i: int| 0 <= i < p.len() ==> {
        &&& (#[trigger] p[i]).date < g.date
        &&& p[i].level < g.level || g.level == 0x3fff_ffff
    }
    &&& p.len() == 0 ==> g.level == 1 && (g.date == stamp || g.date == 1)
    &&& p.len() > 0 ==> exists|i: int| 0 <= i < p.len() &&
        ((#[trigger] p[i]).level + 1 == g.level || (p[i].level >= 0x3fff_fffe && g.level == 0x3fff_ffff))
    &&& p.len() > 0 && g.date != stamp ==> exists|i: int| 0 <= i < p.len() &&
        (#[trigger] p[i]).date + 1 == g.date
}

fn finish(p: &[Generation], edge: usize, stamp: u64) -> (result: Option<Generation>)
    requires edge <= p@.len(),
    ensures result is None <==> overflow(p@),
        result is Some ==> child(p@,stamp,result->Some_0),
{
    let maximum = resume(p,edge);
    complete(p,stamp,maximum)
}

pub(super) fn complete(p: &[Generation], stamp: u64, maximum: Generation) -> (result: Option<Generation>)
    requires maxima(p@,p@.len() as int,maximum),
    ensures result is None <==> overflow(p@),
        result is Some ==> child(p@,stamp,result->Some_0),
{
    let level = dates::next_level(maximum.level);
    let date = dates::next_date(stamp,maximum.date);
    proof {
        if p@.len() > 0 {
            let i = choose|i: int| 0 <= i < p@.len() && (#[trigger] p@[i]).level == maximum.level;
            let j = choose|j: int| 0 <= j < p@.len() && (#[trigger] p@[j]).date == maximum.date;
            assert(p@[i].level == maximum.level && p@[j].date == maximum.date);
        }
    }
    Some(Generation { level, date: date? })
}

// Independently reduce one field as the graph verifier does, without any
// continuation or access to the writer's saved maximum.
spec fn value(g: Generation, corrected: bool) -> int {
    if corrected { g.date as int } else { g.level as int }
}

fn validate(p: &[Generation], stamp: u64, decoded: Generation, corrected: bool) -> (bad: bool)
    requires child(p@,stamp,decoded),
        forall|i: int| 0 <= i < p@.len() ==> (#[trigger] p@[i]).level <= 0x3fff_ffff,
    ensures !bad,
{
    let mut maximum = 0u64;
    let mut i = 0;
    while i < p.len()
        invariant i <= p@.len(), child(p@,stamp,decoded),
            forall|j: int| 0 <= j < p@.len() ==> (#[trigger] p@[j]).level <= 0x3fff_ffff,
            maximum < value(decoded,corrected) ||
                (!corrected && maximum == 0x3fff_ffff && decoded.level == maximum),
        decreases p@.len()-i,
    {
        let parent = p[i];
        let generation = if corrected { parent.date } else { u64::from(parent.level) };
        maximum = maximum.max(generation);
        i += 1;
    }
    let generation = if corrected { decoded.date } else { u64::from(decoded.level) };
    dates::invalid(corrected,maximum,generation)
}

// Decode this child's own generation words. F165 separately allows any
// prefix and suffix of other overflow rows around this one.
fn check(p: &[Generation], edge: usize, stamp: u64) -> (result: Option<Generation>)
    requires edge <= p@.len(),
        forall|i: int| 0 <= i < p@.len() ==> (#[trigger] p@[i]).level <= 0x3fff_ffff,
    ensures result is None <==> overflow(p@),
        result is Some ==> child(p@,stamp,result->Some_0),
{
    let g = finish(p,edge,stamp)?;
    assert(stamp % 0x4_0000_0000 <= stamp);
    let delta = dates::offset(stamp,g.date).unwrap();
    let total = if dates::indirect(delta) { 1usize } else { 0usize };
    let date = super::check(g.level,stamp,g.date,total,Vec::new(),&[])?;
    let packed = dates::pack(g.level,stamp);
    let level = dates::level(packed) as u32;
    let decoded = Generation { level, date };
    assert(decoded == g);
    let bad_level = validate(p,stamp,decoded,false);
    let bad_date = validate(p,stamp,decoded,true);
    assert(!bad_level && !bad_date);
    Some(decoded)
}
}
