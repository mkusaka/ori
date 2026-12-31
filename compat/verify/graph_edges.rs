//! From a bounded EDGE view to a layer-local parent row.
use super::{bounds, parents};
use parents::{available, clear, marked, remaining};
use std::ops::Range;
use vstd::prelude::*;

verus! {
// All complete words in the chunk, starting at the encoded pointer.
// A paged reader sees only an initial segment of these words.
fn scan(chunk: &Range<usize>, second: u32, paged: bool, words: &[[u8; 4]]) -> (r: (Option<usize>, bool))
    requires second >= 0x8000_0000,
        chunk.start + 4 * (second - 0x8000_0000) <= usize::MAX,
        words@.len() == remaining(chunk.end as int, chunk.start + 4 * (second - 0x8000_0000)),
    ensures ({
        let start = chunk.start + 4 * (second - 0x8000_0000);
        let n = available(chunk.end as int, start, paged);
        let (bytes, warn) = r;
        &&& (warn <==> clear(words@, words@.len() as int) && n == words@.len())
        &&& (bytes is None <==> clear(words@, n))
        &&& bytes is Some ==> {
            let k = bytes->Some_0 as int / 4;
            &&& 1 <= k <= n && bytes->Some_0 == 4*k
            &&& marked(words@, k-1) && clear(words@, k-1)
            &&& start + 4*k <= chunk.end
        }
    }),
{
    let index = parents::position(second) as usize;
    assert(index == second - 0x8000_0000);
    let (range, complete) = parents::view(chunk, index, paged).unwrap();
    let n = (range.end - range.start) / 4;
    let (prefix, _) = words.split_at(n);
    let len = parents::list(prefix);
    proof {
        assert forall|i: int| 0 <= i < n implies marked(prefix@, i) == marked(words@, i) by {};
        if len is Some {
            let last = len->Some_0 as int / 4 - 1;
            assert(marked(words@, last));
            assert forall|i: int| 0 <= i < last implies !marked(words@, i) by {
                assert(!marked(prefix@, i));
            }
        } else {
            assert forall|i: int| 0 <= i < n implies !marked(words@, i) by {
                assert(!marked(prefix@, i));
            }
        }
    }
    (len, complete && len.is_none())
}

spec fn chain(layers: Seq<Range<usize>>) -> bool {
    forall|i: int| 0 <= i < layers.len() ==> {
        &&& #[trigger] layers[i].start == if i == 0 { 0 } else { layers[i-1].end }
        &&& layers[i].start <= layers[i].end
    }
}

// Witness the partition_point contract with the production predicate. Empty
// layers have equal endpoints, so the first strictly greater end matters.
fn partition(layers: &[Range<usize>], pos: usize) -> (k: usize)
    requires chain(layers@),
    ensures k <= layers@.len(),
        forall|i: int| 0 <= i < k ==> #[trigger] layers@[i].end <= pos,
        forall|i: int| k <= i < layers@.len() ==> #[trigger] layers@[i].end > pos,
        k < layers@.len() ==> layers@[k as int].start <= pos < layers@[k as int].end,
{
    let mut k = 0;
    let length = layers.len();
    while k < length
        invariant chain(layers@), k <= length == layers@.len(),
            forall|i: int| 0 <= i < k ==> #[trigger] layers@[i].end <= pos,
        decreases length-k,
    {
        if !parents::before(layers[k].end, pos) {
            if k > 0 { assert(layers@[k-1].end <= pos); }
            assert forall|i: int| k <= i < layers@.len() implies #[trigger] layers@[i].end > pos by {
                if k < i { disjoint(layers@, k as int, i); }
            }
            return k;
        }
        k += 1;
    }
    k
}

proof fn disjoint(layers: Seq<Range<usize>>, a: int, b: int)
    requires chain(layers), 0 <= a < b < layers.len(),
    ensures layers[a].end <= layers[b].start,
    decreases b-a,
{
    if a+1 < b { disjoint(layers, a, b-1); }
}

fn resolve(layers: &[Range<usize>], pos: usize) -> (r: Option<(usize, usize)>)
    requires chain(layers@),
    ensures ({
        &&& (r is None <==> layers@.len() == 0 || layers@.last().end <= pos)
        &&& r is Some ==> {
            let (k, local) = r->Some_0;
            &&& k < layers@.len()
            &&& layers@[k as int].start + local == pos < layers@[k as int].end
            &&& forall|i: int| 0 <= i < layers@.len() && #[trigger] layers@[i].start <= pos < layers@[i].end ==> i == k
        }
    }),
{
    let k = partition(layers, pos);
    if k == layers.len() {
        if k > 0 { assert(layers@[k-1].end <= pos); }
        return None;
    }
    let local = parents::local(layers[k].start, pos).unwrap();
    proof {
        assert forall|i: int| 0 <= i < layers@.len() && #[trigger] layers@[i].start <= pos < layers@[i].end implies i == k by {
            if k < i { disjoint(layers@, k as int, i); }
        }
        assert(layers@[layers@.len()-1].end > pos);
    }
    Some((k, local))
}

// Choose any included parent, including the marked final one. Its global
// position must select a complete OID row of the corresponding layer.
fn check(chunk: &Range<usize>, second: u32, paged: bool, words: &[[u8; 4]], i: usize,
    layers: &[Range<usize>], ids: &[Range<usize>], width: usize)
    requires second >= 0x8000_0000,
        chunk.start + 4 * (second - 0x8000_0000) <= usize::MAX,
        words@.len() == remaining(chunk.end as int, chunk.start + 4 * (second - 0x8000_0000)),
        chain(layers@), ids@.len() == layers@.len(), width == 20 || width == 32,
        forall|j: int| 0 <= j < layers@.len() ==> #[trigger] ids@[j].end == ids@[j].start
            + (layers@[j].end - layers@[j].start)*width,
{
    let (Some(len), _) = scan(chunk, second, paged, words) else { return };
    if i >= len / 4 { return; }
    let bytes = words[i];
    let raw = u32::from(bytes[0])*16777216 + u32::from(bytes[1])*65536 + u32::from(bytes[2])*256 + u32::from(bytes[3]);
    let pos = parents::position(raw) as usize;
    assert(pos == raw - if i+1 == len / 4 { 0x8000_0000int } else { 0 }) by {
        if i+1 < len / 4 { assert(!marked(words@, i as int)); }
    }
    let Some((k, local)) = resolve(layers, pos) else { return };
    let row = bounds::row(&ids[k], local, width).unwrap();
    assert(row.start == ids@[k as int].start + (pos - layers@[k as int].start)*width);
    assert(row.end <= ids@[k as int].end);
}
}
