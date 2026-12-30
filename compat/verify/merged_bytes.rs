//! F108: serialize the sources at F107's cuts with the production writer.
use super::{Flags, StatData, expand, origins, range, row, slot, streaming, survivors};
use origins::{Entry, Origin, Original, Source, bounded, position, projected, selected};
use survivors::{Survivor, layout, monotone};
use vstd::prelude::*;
verus! {

#[derive(Clone, Copy)]
struct Payload<'a> {
    stat: (StatData, u32),
    flags: Flags,
    id: &'a [u8],
}

struct Disk<'a> {
    path: &'a [u8],
    stage: u8,
    data: Payload<'a>,
}

struct Inputs<'a> {
    original: &'a [Original<'a>],
    delta: &'a [Entry<'a>],
    base_data: &'a [Payload<'a>],
    delta_data: &'a [Payload<'a>],
    start: usize,
}

spec fn valid(x: Inputs) -> bool {
    &&& x.original.len() == x.base_data.len()
    &&& x.start <= x.delta.len() == x.delta_data.len()
    &&& forall|i: int| 0 <= i < x.original.len() ==> {
        let b = #[trigger] x.original@[i];
        b.entry.path.len() > 0 && b.entry.stage <= 3 && b.comparisons.len() == x.delta.len()
    }
    &&& forall|i: int| 0 <= i < x.delta.len() ==> {
        let e = #[trigger] x.delta@[i];
        e.stage <= 3 && (e.path.len() == 0 <==> i < x.start)
    }
}

// An update takes only its name from the base, never its stage or object ID.
spec fn matches(x: Inputs, src: Source, e: Disk) -> bool {
    match src {
        Source::Base((i, change)) => {
            &&& e.path@ == x.original@[i as int].entry.path@
            &&& match change {
                None => e.stage == x.original@[i as int].entry.stage && e.data == x.base_data@[i as int],
                Some(k) => e.stage == x.delta@[k as int].stage && e.data == x.delta_data@[k as int],
            }
        },
        Source::Addition(k) => e.path@ == x.delta@[k as int].path@ &&
            e.stage == x.delta@[k as int].stage && e.data == x.delta_data@[k as int],
    }
}

spec fn available(x: Inputs, src: Source) -> bool {
    match src {
        Source::Base((i, k)) => i < x.original.len() && (k is Some ==> k->Some_0 < x.start),
        Source::Addition(k) => x.start <= k < x.delta.len(),
    }
}

fn materialize<'a>(x: &Inputs<'a>, src: Source) -> (e: Disk<'a>)
    requires valid(*x), available(*x, src),
    ensures matches(*x, src, e), e.path.len() > 0, e.stage <= 3,
{
    match src {
        Source::Addition(k) => {
            let a = &x.delta[k];
            Disk { path: a.path, stage: a.stage, data: x.delta_data[k] }
        },
        Source::Base((i, change)) => {
            let b = &x.original[i].entry;
            match change {
                None => Disk { path: b.path, stage: b.stage, data: x.base_data[i] },
                Some(k) => {
                    let update = &x.delta[k];
                    let path = slot::inherited(b.path, update.path).unwrap();
                    Disk { path, stage: update.stage, data: x.delta_data[k] }
                },
            }
        },
    }
}

spec fn at(slots: Seq<Origin>, cuts: Seq<usize>, start: usize, q: int, src: Source) -> bool {
    match src {
        Source::Base(o) => exists|j: int| 0 <= j < slots.len() &&
            #[trigger] position(cuts, start, j) == q && slots[j] == o,
        Source::Addition(k) => exists|n: int| 0 <= n <= slots.len() && k == start + q - n &&
            (n > 0 ==> position(cuts, start, n-1) < q) &&
            (n < slots.len() ==> #[trigger] position(cuts, start, n) > q),
    }
}

spec fn from(x: Inputs, slots: Seq<Origin>, cuts: Seq<usize>, q: int, e: Disk) -> bool {
    exists|src: Source| #[trigger] at(slots, cuts, x.start, q, src) && available(x, src) && matches(x, src, e)
}

fn pick<'a>(x: &Inputs<'a>, keys: &[Survivor], slots: &[Origin], cuts: &[usize], added: &[usize], q: usize)
    -> (e: Disk<'a>)
    requires valid(*x), bounded(slots@, x.original.len(), x.start as int),
        keys.len() == slots.len() == cuts.len(), layout(keys@, cuts@, x.start, x.delta.len()),
        added@ == range(x.start, x.delta.len()), q < slots.len() + added.len() <= usize::MAX,
    ensures from(*x, slots@, cuts@, q as int, e), e.path.len() > 0, e.stage <= 3,
{
    let src = origins::locate(keys, slots, cuts, added, x.start, x.delta.len(), q);
    proof {
        if src is Base {
            let j = choose|j: int| 0 <= j < slots.len() &&
                #[trigger] position(cuts@, x.start, j) == q && slots@[j] == src->Base_0;
            assert(slots@[j].0 < x.original.len());
            assert(position(cuts@, x.start, j) == q);
        } else {
            let n = choose|n: int| 0 <= n <= slots.len() && src->Addition_0 == x.start + q - n &&
                (n > 0 ==> position(cuts@, x.start, n-1) < q) &&
                (n < slots.len() ==> #[trigger] position(cuts@, x.start, n) > q);
            assert(n < slots.len() ==> position(cuts@, x.start, n) > q);
        }
        assert(at(slots@, cuts@, x.start, q as int, src));
    }
    let e = materialize(x, src);
    assert(matches(*x, src, e));
    e
}

spec fn written(before: Seq<u8>, after: Seq<u8>, e: Disk, prev: &[u8], v: u32) -> bool {
    let width = row::width(e.data.id@, e.data.flags);
    let end = before.len() + width;
    &&& end <= after.len() && after.take(before.len() as int) == before
    &&& row::header(after.subrange(before.len() as int, end), e.data.stat, e.data.id@,
        e.data.flags, e.stage, e.path.len())
    &&& row::name(after.skip(end), width, e.path@, if v == 4 { Some((prev, false)) } else { None })
}

// Each step witnesses its exact predecessor and the entire unchanged prefix.
#[verifier::opaque]
spec fn history(x: Inputs, slots: Seq<Origin>, cuts: Seq<usize>, v: u32,
    n: int, bytes: Seq<u8>, prev: &[u8]) -> bool
    decreases n,
{
    if n <= 0 {
        n == 0 && prev.len() == 0 && bytes.len() == 12 && bytes.take(4) == seq![b'D', b'I', b'R', b'C']
    } else {
        exists|before: Seq<u8>, prior: &[u8], e: Disk| {
            &&& history(x, slots, cuts, v, n-1, before, prior)
            &&& from(x, slots, cuts, n-1, e) && prev == e.path
            &&& #[trigger] written(before, bytes, e, prior, v)
        }
    }
}

proof fn advance(x: Inputs, slots: Seq<Origin>, cuts: Seq<usize>, v: u32, n: int,
    before: Seq<u8>, prior: &[u8], e: Disk, bytes: Seq<u8>)
    requires 0 <= n, history(x, slots, cuts, v, n, before, prior),
        from(x, slots, cuts, n, e), written(before, bytes, e, prior, v),
    ensures history(x, slots, cuts, v, n+1, bytes, e.path),
{
    reveal_with_fuel(history, 2);
}

fn write<'a>(x: &Inputs<'a>, keys: &[Survivor], slots: &[Origin], cuts: &[usize], added: &[usize], v: u32)
    -> (out: expand::Plain<'a>)
    requires valid(*x), bounded(slots@, x.original.len(), x.start as int), 2 <= v <= 4,
        keys.len() == slots.len() == cuts.len(), layout(keys@, cuts@, x.start, x.delta.len()),
        added@ == range(x.start, x.delta.len()), slots.len() + added.len() <= u32::MAX,
    ensures out.count == slots.len() + added.len(), out.version == 4 <==> v == 4,
        history(*x, slots@, cuts@, v, out.count as int, out.bytes@, out.previous),
{
    let mut out = expand::start(v);
    let total = slots.len() + added.len();
    let mut q = 0usize;
    assert(history(*x, slots@, cuts@, v, 0, out.bytes@, out.previous)) by { reveal(history); }
    while q < total
        invariant valid(*x), bounded(slots@, x.original.len(), x.start as int), 2 <= v <= 4,
            keys.len() == slots.len() == cuts.len(), layout(keys@, cuts@, x.start, x.delta.len()),
            added@ == range(x.start, x.delta.len()), total == slots.len() + added.len() <= u32::MAX,
            q == out.count <= total, (out.version == 4 <==> v == 4),
            history(*x, slots@, cuts@, v, q as int, out.bytes@, out.previous),
        decreases total - q,
    {
        let e = pick(x, keys, slots, cuts, added, q);
        let ghost before = out.bytes@;
        let ghost prev = out.previous;
        expand::append(&mut out, e.data.stat, e.data.id, e.data.flags, e.stage, e.path).unwrap();
        assert(written(before, out.bytes@, e, prev, v));
        proof { advance(*x, slots@, cuts@, v, q as int, before, prev, e, out.bytes@); }
        q += 1;
    }
    out
}

fn check<'a>(d: &[u64], w: &[u64], x: Inputs<'a>, v: u32)
    requires valid(x), 2 <= v <= 4, origins::clean(d@, w@, x.original.len()),
        x.start == super::base::rank(w@, x.original.len()),
        monotone(projected(x.original@, x.delta@, selected(d@, w@, x.original.len())), x.start, x.delta.len()),
{
    let n = x.original.len();
    let Ok((added, cuts, slots)) = streaming::check(d, w, x.original, x.delta, x.start) else { return; };
    let (reference, count) = origins::select(d, w, n).unwrap();
    assert(reference@ == slots@ && count == x.start);
    assert(bounded(slots@, n, x.delta.len() as int));
    let (keys, _) = match origins::resolve(x.original, x.delta, &slots) {
        Err(j) => {
            proof {
                let k = slots@[j as int].1->Some_0;
                assert(k < x.start && x.delta@[k as int].path.len() == 0);
            }
            return;
        },
        Ok(pair) => pair,
    };
    let Some(total) = slots.len().checked_add(added.len()) else { return; };
    if total > u32::MAX as usize { return; }
    let out = write(&x, &keys, &slots, &cuts, &added, v);
    assert(out.count == selected(d@, w@, n).len() + x.delta.len() - x.start);
    assert(history(x, selected(d@, w@, n), cuts@, v, total as int, out.bytes@, out.previous));
}
}
