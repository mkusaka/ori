//! F108: serialize the sources at F107's cuts with the production writer.
use super::{Flags, StatData, dispatch::Extension, expanded_envelope, expand, forward, origins, range, row,
    envelope, reparsed, sections, slot, stat_words, streaming, survivors};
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

spec fn from(x: Inputs, slots: Seq<Origin>, cuts: Seq<usize>, q: int, e: Disk) -> bool {
    0 <= q <= usize::MAX && exists|src: Source| #[trigger] origins::at(slots, cuts, x.start, q as usize, src) &&
        available(x, src) && matches(x, src, e)
}

proof fn witness(x: Inputs, slots: Seq<Origin>, cuts: Seq<usize>, q: usize, src: Source, e: Disk)
    requires origins::at(slots, cuts, x.start, q, src), available(x, src), matches(x, src, e),
    ensures from(x, slots, cuts, q as int, e),
{
    assert(origins::at(slots, cuts, x.start, (q as int) as usize, src));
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
        }
        assert(origins::at(slots@, cuts@, x.start, q, src));
    }
    let e = materialize(x, src);
    proof { witness(*x, slots@, cuts@, q, src, e); }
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

proof fn unchanged(before: Seq<u8>, old: Seq<u8>, new: Seq<u8>, e: Disk, prior: &[u8], v: u32)
    requires 12 <= before.len(), written(before, old, e, prior, v),
        old.len() == new.len(), new.take(4) == old.take(4), new.skip(12) == old.skip(12),
    ensures ({
        let prefix = new.take(before.len() as int);
        &&& prefix.len() == before.len() && prefix.take(4) == before.take(4)
        &&& prefix.skip(12) == before.skip(12) && written(prefix, new, e, prior, v)
    }),
{
    let end = before.len() as int;
    let prefix = new.take(end);
    assert(prefix.take(4) =~= before.take(4));
    assert(prefix.skip(12) =~= new.skip(12).take(end-12));
    assert(before.skip(12) =~= old.skip(12).take(end-12));
    let name = end + row::width(e.data.id@, e.data.flags);
    assert(new.subrange(end, name) =~= new.skip(12).subrange(end-12, name-12));
    assert(old.subrange(end, name) =~= old.skip(12).subrange(end-12, name-12));
    assert(new.skip(name) =~= new.skip(12).skip(name-12));
    assert(old.skip(name) =~= old.skip(12).skip(name-12));
}

// Unlike the running writer, the finished image starts with patched header words.
// Replacing those words must preserve the entire chain, not just the final row.
proof fn patch(x: Inputs, slots: Seq<Origin>, cuts: Seq<usize>, v: u32,
    n: int, old: Seq<u8>, prev: &[u8], new: Seq<u8>)
    requires 0 <= n, history(x, slots, cuts, v, n, old, prev),
        12 <= old.len() == new.len(), new.take(4) == old.take(4), new.skip(12) == old.skip(12),
    ensures history(x, slots, cuts, v, n, new, prev),
    decreases n,
{
    reveal_with_fuel(history, 2);
    if n == 0 { return; }
    let (before, prior, e) = choose|before: Seq<u8>, prior: &[u8], e: Disk|
        history(x, slots, cuts, v, n-1, before, prior) &&
        from(x, slots, cuts, n-1, e) && prev == e.path && #[trigger] written(before, old, e, prior, v);
    header(x, slots, cuts, v, n-1, before, prior);
    unchanged(before, old, new, e, prior, v);
    let prefix = new.take(before.len() as int);
    patch(x, slots, cuts, v, n-1, before, prior, prefix);
    advance(x, slots, cuts, v, n-1, prefix, prior, e, new);
}

proof fn header(x: Inputs, slots: Seq<Origin>, cuts: Seq<usize>, v: u32,
    n: int, bytes: Seq<u8>, prev: &[u8])
    requires 0 <= n, history(x, slots, cuts, v, n, bytes, prev),
    ensures bytes.len() >= 12, bytes.take(4) == seq![b'D', b'I', b'R', b'C'],
    decreases n,
{
    reveal_with_fuel(history, 2);
    if n == 0 { return; }
    let (before, prior, e) = choose|before: Seq<u8>, prior: &[u8], e: Disk|
        history(x, slots, cuts, v, n-1, before, prior) &&
        from(x, slots, cuts, n-1, e) && prev == e.path && #[trigger] written(before, bytes, e, prior, v);
    header(x, slots, cuts, v, n-1, before, prior);
    assert(bytes.take(4) =~= before.take(4));
}

fn write<'a>(x: &Inputs<'a>, keys: &[Survivor], slots: &[Origin], cuts: &[usize], added: &[usize], v: u32)
    -> (out: expand::Plain<'a>)
    requires valid(*x), bounded(slots@, x.original.len(), x.start as int), 2 <= v <= 4,
        keys.len() == slots.len() == cuts.len(), layout(keys@, cuts@, x.start, x.delta.len()),
        added@ == range(x.start, x.delta.len()), slots.len() + added.len() <= u32::MAX,
    ensures out.count == slots.len() + added.len(), out.version == 4 <==> v == 4,
        v <= out.version <= 4, v != 2 ==> out.version == v,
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
            v <= out.version <= 4, v != 2 ==> out.version == v,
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

spec fn framed(x: Inputs, slots: Seq<Origin>, cuts: Seq<usize>, v: u32,
    body: Seq<u8>, stop: usize, prev: &[u8], version: u32, ext: Seq<Extension>, source: Seq<u8>) -> bool {
    let n = slots.len() + x.delta.len() - x.start;
    &&& 12 <= stop <= body.len()
    &&& history(x, slots, cuts, v, n, body.take(stop as int), prev)
    &&& stat_words::be(body, 4) == version && stat_words::be(body, 8) == n
    &&& body.skip(stop as int) == forward::kept(ext, source, ext.len() as int, true)
}

fn finish(x: &Inputs, slots: &[Origin], cuts: &[usize], v: u32, out: &mut expand::Plain,
    count: usize, ext: &[Extension], source: &[u8]) -> (stop: usize)
    requires count == x.start, old(out).count == slots.len() + x.delta.len() - x.start,
        history(*x, slots@, cuts@, v, old(out).count as int, old(out).bytes@, old(out).previous),
        forall|i: int| 0 <= i < ext.len() ==> {
            let r = #[trigger] ext@[i];
            8 <= r.payload.start <= r.payload.end <= source.len()
        },
    ensures stop == old(out).bytes.len(), final(out).previous == old(out).previous,
        final(out).count == old(out).count, final(out).version == old(out).version,
        framed(*x, slots@, cuts@, v, final(out).bytes@, stop, final(out).previous,
            final(out).version, ext@, source@),
{
    let stop = out.bytes.len();
    let ghost before = out.bytes@;
    proof { header(*x, slots@, cuts@, v, out.count as int, before, out.previous); }
    let done = expand::finish(out, count, x.start, ext, source);
    assert(done is Some);
    proof {
        let patched = out.bytes@.take(stop as int);
        assert(patched.take(4) =~= before.take(4));
        assert(patched.skip(12) =~= before.skip(12));
        patch(*x, slots@, cuts@, v, out.count as int, before, out.previous, patched);
    }
    stop
}

fn check<'a>(d: &[u64], w: &[u64], x: Inputs<'a>, v: u32, source: &[u8], start: usize, end: usize,
    trailer: &[u8], tag: &[u8; 4])
    requires start <= end <= source.len(), valid(x), 2 <= v <= 4, origins::clean(d@, w@, x.original.len()),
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
    seal(x, &slots, &cuts, v, out, count, total, source, start, end, trailer, tag);
}

fn seal(x: Inputs, slots: &[Origin], cuts: &[usize], v: u32, mut out: expand::Plain,
    count: usize, total: usize, source: &[u8], start: usize, end: usize, trailer: &[u8], tag: &[u8; 4])
    requires start <= end <= source.len(), count == x.start,
        total == out.count == slots.len() + x.delta.len() - x.start,
        2 <= out.version <= 4, out.version == 4 <==> v == 4,
        history(x, slots@, cuts@, v, total as int, out.bytes@, out.previous),
{
    let Ok(ext) = sections::read(&source[start..end], end) else { return; };
    let stop = finish(&x, slots, cuts, v, &mut out, count, &ext, source);
    proof {
        header(x, slots@, cuts@, v, total as int, out.bytes@.take(stop as int), out.previous);
        assert(out.bytes@.take(4) =~= out.bytes@.take(stop as int).take(4));
    }
    let decoded = expanded_envelope::recover_body(&mut out.bytes, trailer, out.version, total);
    assert(decoded.count == slots.len() + x.delta.len() - x.start);
    assert(decoded.version == 4 <==> v == 4);
    assert(history(x, slots@, cuts@, v, decoded.count as int,
        decoded.body@.take(stop as int), out.previous));
    assert(decoded.rows@.skip(stop - 12) =~= decoded.body@.skip(stop as int));
    assert(decoded.rows@.skip(stop - 12) == forward::kept(ext@, source@, ext@.len() as int, true));
    extensions(source, start, end, &ext, decoded.body, decoded.rows, stop, tag);
}

// F110: use the recovered row region, not a fresh copy of the extensions.
fn extensions(source: &[u8], start: usize, end: usize, ext: &[Extension],
    body: &[u8], rows: &[u8], stop: usize, tag: &[u8; 4])
    requires start <= end <= source.len(), 12 <= stop <= body.len(),
        sections::parse(source@.subrange(start as int, end as int), end, Seq::empty()) == Ok(ext@),
        sections::bounded(ext@, start as int, end as int),
        rows@ == body@.skip(12),
        rows@.skip(stop - 12) == forward::kept(ext@, source@, ext@.len() as int, true),
{
    let rest = &rows[stop - 12..];
    let result = envelope::finish(body.len(), rest);
    proof {
        assert(rest@ =~= body@.skip(stop as int));
        let expected = reparsed::destination(source@, start, end, ext@, body@, stop, body.len(), true);
        assert(result is Ok);
        assert(result->Ok_0.1@ == expected);
    }
    let (cut, decoded) = result.ok().unwrap();
    assert(cut == stop);
    assert(reparsed::packed(decoded@, stop as int, body.len() as int));
    assert(reparsed::retained(source@, ext@, body@, decoded@, true));
    proof {
        reparsed::preserved(source@, start, end, ext@, body@, cut, decoded@, true, *tag);
    }
    reparsed::compare::<true>(source, ext, body, &decoded, tag);
}
}
