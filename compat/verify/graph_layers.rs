//! Newest-first position and generation selection on split commit graphs.
use super::{dates, graph_directory, graph_lookup, graph_words, identify};
use super::graph_ordinals::permutation;
use vstd::prelude::*;

verus! {
// Entry availability outside the generation fields is supplied separately.
// A missing offset word is not itself a missing overflow word.
struct Record {
    packed: u64,
    offset: Option<u32>,
    available: bool,
}

struct Layer {
    start: usize,
    ids: Vec<Vec<u8>>,
    order: Vec<usize>,
    records: Vec<Record>,
    paged: bool,
    readable: bool,
    overflow: Vec<u64>,
    bytes: usize,
    present: bool,
}

spec fn valid(l: Layer, w: int) -> bool {
    &&& permutation(l.order@,l.ids@.len())
    &&& graph_directory::input(l.ids@,l.order@,w)
    &&& l.start+l.ids@.len() <= 0x7000_0000
    &&& l.ids@.len()*w <= usize::MAX
    &&& l.records@.len() == l.order@.len()
    &&& l.overflow@.len() == l.bytes/8
    &&& !l.present ==> l.bytes == 0
}

// Position lookup stops at a located ID even when its entry is unusable.
// Entry lookup may continue, but a missing overflow diagnostic is terminal.
#[derive(Clone,Copy)]
enum Answer {
    Position(usize),
    Generation(u64),
    AbsentOverflow,
    ShortOverflow,
}

spec fn outcome(l: Layer, k: usize, position: bool, corrected: bool) -> Option<Answer> {
    let r = l.records@[k as int];
    let time = (r.packed % 0x4_0000_0000) as u64;
    if position {
        Some(Answer::Position((l.start+k) as usize))
    } else if !corrected {
        if r.available { Some(Answer::Generation((r.packed / 0x4_0000_0000) as u64)) } else { None }
    } else if let Some(word) = r.offset {
        let index = word-0x8000_0000;
        if index >= 0 && (index+1)*8 > l.bytes {
            Some(if l.present { Answer::ShortOverflow } else { Answer::AbsentOverflow })
        } else {
            let delta = if index < 0 { word as u64 } else { l.overflow@[index] };
            if r.available && time+delta <= u64::MAX {
                Some(Answer::Generation((time+delta) as u64))
            } else { None }
        }
    } else { None }
}

fn entry(l: &Layer, k: usize, position: bool, corrected: bool) -> (result: Option<Answer>)
    requires l.start+l.records@.len() <= 0x7000_0000, k < l.records@.len(),
        l.overflow@.len() == l.bytes/8, !l.present ==> l.bytes == 0,
    ensures result == outcome(*l,k,position,corrected),
{
    if position { return Some(Answer::Position(l.start.checked_add(k)?)); }
    let r = &l.records[k];
    if !corrected {
        return if r.available { Some(Answer::Generation(dates::level(r.packed))) } else { None };
    }
    let word = r.offset?;
    let date = graph_words::read(dates::time(r.packed),word,&l.overflow);
    if r.available {
        if let Some(d) = date { return Some(Answer::Generation(d)); }
    }
    if dates::missing(word,l.bytes) {
        return Some(if l.present { Answer::ShortOverflow } else { Answer::AbsentOverflow });
    }
    None
}

spec fn matches_id(l: Layer, key: Seq<u8>, k: usize) -> bool {
    &&& l.readable && k < l.order@.len()
    &&& l.ids@[l.order@[k as int] as int]@ == key
}

// The readable flag models an observed locate failure, not arbitrary
// malformed directories. A readable directory is derived from F215.
fn locate(l: &Layer, key: &[u8]) -> (hit: Option<usize>)
    requires valid(*l,key@.len() as int), key@.len() == 20 || key@.len() == 32,
    ensures forall|k: usize| #[trigger] matches_id(*l,key@,k) <==> hit == Some(k),
        l.readable ==> forall|i: usize| i < l.ids@.len() ==> ((#[trigger] l.ids@[i as int])@ == key@ <==>
            hit is Some && l.order@[hit->Some_0 as int] == i),
{
    if !l.readable { return None; }
    let (f,bytes) = graph_directory::directory(&l.ids,&l.order,key.len());
    assert(bytes@.subrange(0,bytes@.len() as int) =~= bytes@);
    let hit = graph_lookup::check(&f,&bytes,0,&bytes,key,l.paged).unwrap();
    proof {
        identify(l.ids@,l.order@,bytes@,key@,hit);
        assert forall|k: usize| #[trigger] matches_id(*l,key@,k) <==> hit == Some(k) by {
            if k < l.order@.len() {
                assert(super::row(bytes@,key@.len() as int,k as int) == l.ids@[l.order@[k as int] as int]@);
            }
        }
    }
    hit
}

spec fn decisive(l: Layer, key: Seq<u8>, position: bool, corrected: bool) -> bool {
    exists|k: usize| #[trigger] matches_id(l,key,k) && outcome(l,k,position,corrected) is Some
}

fn probe(l: &Layer, key: &[u8], position: bool, corrected: bool) -> (r: Option<(usize,Answer)>)
    requires valid(*l,key@.len() as int), key@.len() == 20 || key@.len() == 32,
    ensures r is Some <==> decisive(*l,key@,position,corrected),
        r is Some ==> matches_id(*l,key@,r->Some_0.0) &&
            outcome(*l,r->Some_0.0,position,corrected) == Some(r->Some_0.1),
{
    let k = locate(l,key)?;
    assert(matches_id(*l,key@,k));
    let answer = entry(l,k,position,corrected)?;
    Some((k,answer))
}

spec fn linked(layers: Seq<Layer>, i: int, w: int) -> bool {
    &&& valid(layers[i],w)
    &&& layers[i].start == if i == 0 { 0int } else { layers[i-1].start + layers[i-1].ids@.len() }
}

spec fn chain(layers: Seq<Layer>, w: int) -> bool {
    forall|i: int| 0 <= i < layers.len() ==> #[trigger] linked(layers,i,w)
}

spec fn skipped(layers: Seq<Layer>, key: Seq<u8>, position: bool, corrected: bool, from: int) -> bool {
    forall|j: int| from <= j < layers.len() ==> !#[trigger] decisive(layers[j],key,position,corrected)
}

fn newest(layers: &[Layer], key: &[u8], position: bool, corrected: bool)
    -> (r: Option<(usize,usize,Answer)>)
    requires chain(layers@,key@.len() as int), key@.len() == 20 || key@.len() == 32,
    ensures r is None ==> skipped(layers@,key@,position,corrected,0),
        r is Some ==> {
            let (i,k,a) = r->Some_0;
            &&& i < layers@.len()
            &&& skipped(layers@,key@,position,corrected,i+1)
            &&& matches_id(layers@[i as int],key@,k)
            &&& outcome(layers@[i as int],k,position,corrected) == Some(a)
        },
{
    let mut i = layers.len();
    while i > 0
        invariant i <= layers@.len(), chain(layers@,key@.len() as int), key@.len() == 20 || key@.len() == 32,
            skipped(layers@,key@,position,corrected,i as int),
        decreases i,
    {
        i -= 1;
        assert(linked(layers@,i as int,key@.len() as int));
        if let Some((k,a)) = probe(&layers[i],key,position,corrected) {
            return Some((i,k,a));
        }
    }
    None
}

// A generation answer cannot be newer than a position hit. Falling back
// past that hit requires that its selected entry had no terminal outcome.
fn compare(layers: &[Layer], key: &[u8], corrected: bool)
    -> (pair: (Option<(usize,usize,Answer)>,Option<(usize,usize,Answer)>))
    requires chain(layers@,key@.len() as int), key@.len() == 20 || key@.len() == 32,
    ensures pair.0 is None ==> pair.1 is None,
        pair.0 is Some ==> {
            let (i,k,a) = pair.0->Some_0;
            &&& i < layers@.len()
            &&& a == Answer::Position((layers@[i as int].start+k) as usize)
            &&& pair.1 is Some ==> pair.1->Some_0.0 <= i
            &&& pair.1 is None || pair.1->Some_0.0 < i ==>
                outcome(layers@[i as int],k,false,corrected) is None
        },
{
    let pos = newest(layers,key,true,corrected);
    let value = newest(layers,key,false,corrected);
    proof {
        if let Some((j,t,_)) = value {
            assert(matches_id(layers@[j as int],key@,t));
            assert(decisive(layers@[j as int],key@,true,corrected));
        }
        if let Some((i,k,_)) = pos {
            assert(linked(layers@,i as int,key@.len() as int));
            if value is None || value->Some_0.0 < i {
                assert(!decisive(layers@[i as int],key@,false,corrected));
                assert(matches_id(layers@[i as int],key@,k));
            }
        }
    }
    (pos,value)
}
}
