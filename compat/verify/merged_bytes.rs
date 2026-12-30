//! F108: serialize the sources at F107's cuts with the production writer.
use super::{Flags, StatData, dispatch::Extension, expanded_envelope, split_expand as expand, forward, origins, range, row,
    envelope, merged_reader as reader, name, reparsed, sections, slot, stat_words, storage, streaming, survivors};
use origins::{Entry, Origin, Original, Source, bounded, position, projected, selected};
use super::row_validation::{self as policy, Row};
use super::{extension::Failure, merged_monitor, metadata};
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

// F111: source names and object widths are known from the input indexes.
// The destination reader gets no entries or offsets from the merge.
spec fn readable(x: Inputs, width: u8) -> bool {
    &&& valid(x)
    &&& forall|i: int| 0 <= i < x.original.len() ==> {
        &&& reader::clean(#[trigger] x.original@[i].entry.path@)
        &&& x.base_data@[i].id.len() == width
    }
    &&& forall|i: int| 0 <= i < x.delta.len() ==> {
        &&& reader::clean(#[trigger] x.delta@[i].path@)
        &&& x.delta_data@[i].id.len() == width
    }
}

proof fn selected_field(x: Inputs, slots: Seq<Origin>, cuts: Seq<usize>, q: int, e: Disk, width: u8)
    requires readable(x, width), from(x, slots, cuts, q, e),
    ensures reader::clean(e.path@), e.data.id.len() == width,
{
    let src = choose|src: Source| #[trigger] origins::at(slots, cuts, x.start, q as usize, src) &&
        available(x, src) && matches(x, src, e);
    match src {
        Source::Base((i, change)) => {
            assert(reader::clean(x.original@[i as int].entry.path@));
            if let Some(k) = change { assert(reader::clean(x.delta@[k as int].path@)); }
        },
        Source::Addition(k) => { assert(reader::clean(x.delta@[k as int].path@)); },
    }
}

fn start_row<'a>(disk: &'a [u8], width: u8, v: Ghost<u32>, before: Ghost<Seq<u8>>, bytes: Ghost<Seq<u8>>,
    prior: Ghost<&[u8]>, entry: Ghost<Disk>, following: Ghost<Seq<u8>>) -> (r: (&'a [u8], usize, u16, u16))
    requires disk@ == bytes@.skip(before@.len() as int) + following@,
        written(before@, bytes@, entry@, prior@, v@), entry@.data.id.len() == width,
    ensures ({
        let e = entry@;
        let size = row::width(e.data.id@, e.data.flags);
        let field = bytes@.skip(before@.len() + size);
        &&& reader::persisted(r.2, r.3, e.data.flags, e.stage)
        &&& disk.len() == size + r.0.len() && r.0@ == field + following@
        &&& r.1 == if e.path.len() < 4095 { e.path.len() } else { 4095usize }
        &&& row::name(field, size, e.path@, if v@ == 4 { Some((prior@, false)) } else { None })
    }),
{
    let ghost e = entry@;
    let ghost at = before@.len() as int;
    let ghost name = at + row::width(e.data.id@, e.data.flags);
    let ghost h = bytes@.subrange(at, name);
    let ghost field = bytes@.skip(name);
    assert(disk@ =~= h + (field + following@));
    reader::fixed_fields(disk, width, Ghost(h), Ghost(field + following@),
        Ghost(e.data.stat), Ghost(e.data.id@), Ghost(e.data.flags), Ghost(e.stage), Ghost(e.path.len()))
}

fn consume<'a>(disk: &'a [u8], width: u8, compressed: bool, previous: usize, v: Ghost<u32>,
    before: Ghost<Seq<u8>>, bytes: Ghost<Seq<u8>>, prior: Ghost<&[u8]>, entry: Ghost<Disk>,
    following: Ghost<Seq<u8>>) -> (r: (&'a [u8], usize))
    requires disk@ == bytes@.skip(before@.len() as int) + following@,
        compressed == (v@ == 4), written(before@, bytes@, entry@, prior@, v@),
        previous == prior@.len() <= usize::MAX / 2,
        reader::clean(entry@.path@), entry@.data.id.len() == width,
    ensures r.0@ == following@, r.1 == entry@.path.len(),
{
    let ghost e = entry@;
    let ghost field = bytes@.skip(before@.len() + row::width(e.data.id@, e.data.flags));
    let (tail, expected, _, _) = start_row(disk, width, v, before, bytes, prior, entry, following);
    if compressed {
        reader::v4(tail, previous, expected, prior, Ghost(field), Ghost(e.path@), following)
    } else {
        reader::plain(tail, disk.len() - tail.len(), expected, Ghost(field), Ghost(e.path@), following)
    }
}

proof fn split_tail(bytes: Seq<u8>, before: Seq<u8>, following: Seq<u8>)
    requires 12 <= before.len() <= bytes.len(), bytes.take(before.len() as int) == before,
    ensures bytes.skip(12) + following == before.skip(12) + (bytes.skip(before.len() as int) + following),
{
    let k = before.len() as int;
    assert(bytes.skip(12).take(k-12) =~= before.skip(12));
    assert(bytes.skip(12).skip(k-12) =~= bytes.skip(k));
    assert(bytes.skip(12) =~= before.skip(12) + bytes.skip(k));
    assert((before.skip(12) + bytes.skip(k)) + following =~= before.skip(12) + (bytes.skip(k) + following));
}

proof fn peel<'a>(x: Inputs, slots: Seq<Origin>, cuts: Seq<usize>, v: u32, count: int,
    bytes: Seq<u8>, prev: &[u8], rows: Seq<u8>, following: Seq<u8>, width: u8)
    -> (r: (Seq<u8>, &'a [u8], Disk<'a>))
    requires readable(x, width), count > 0, history(x, slots, cuts, v, count, bytes, prev),
        rows == bytes.skip(12) + following,
    ensures ({
        let (before, prior, e) = r;
        &&& history(x, slots, cuts, v, count-1, before, prior)
        &&& from(x, slots, cuts, count-1, e)
        &&& written(before, bytes, e, prior, v) && prev == e.path
        &&& reader::clean(e.path@) && e.data.id.len() == width
        &&& rows == before.skip(12) + (bytes.skip(before.len() as int) + following)
    }),
{
    reveal_with_fuel(history, 2);
    let (before, prior, e) = choose|before: Seq<u8>, prior: &[u8], e: Disk|
        history(x, slots, cuts, v, count-1, before, prior) && from(x, slots, cuts, count-1, e) &&
        prev == e.path && #[trigger] written(before, bytes, e, prior, v);
    header(x, slots, cuts, v, count-1, before, prior);
    selected_field(x, slots, cuts, count-1, e, width);
    assert(before.len() <= bytes.len());
    split_tail(bytes, before, following);
    (before, prior, e)
}

// Induct on the recovered count. Each recursive call sees the entire input,
// including this row and all following bytes, not an already delimited field.
fn scan<'a>(rows: &'a [u8], count: usize, width: u8, compressed: bool,
    x: Ghost<Inputs>, slots: Ghost<Seq<Origin>>, cuts: Ghost<Seq<usize>>, v: Ghost<u32>,
    bytes: Ghost<Seq<u8>>, prev: Ghost<&[u8]>, following: Ghost<Seq<u8>>) -> (r: (&'a [u8], usize))
    requires readable(x@, width), compressed == (v@ == 4),
        history(x@, slots@, cuts@, v@, count as int, bytes@, prev@),
        rows@ == bytes@.skip(12) + following@,
    ensures r.0@ == following@, r.1 == prev@.len() <= usize::MAX / 2,
    decreases count,
{
    if count == 0 {
        proof { reveal(history); }
        assert(bytes@.skip(12).len() == 0);
        assert(rows@ =~= following@);
        return (rows, 0);
    }
    let ghost before;
    let ghost prior;
    let ghost e;
    proof {
        let r = peel(x@, slots@, cuts@, v@, count as int, bytes@, prev@, rows@, following@, width);
        before = r.0;
        prior = r.1;
        e = r.2;
    }
    let ghost tail = bytes@.skip(before.len() as int) + following@;
    let (disk, previous) = scan(rows, count - 1, width, compressed, x, slots, cuts, v,
        Ghost(before), Ghost(prior), Ghost(tail));
    consume(disk, width, compressed, previous, v, Ghost(before), bytes, Ghost(prior), Ghost(e), following)
}

// F112: an arena is the concatenation of the first n selected full names,
// not the compressed suffixes or the anonymous update names.
spec fn appended(before: Seq<u8>, e: Disk, names: Seq<u8>) -> bool {
    names == before + e.path@
}

#[verifier::opaque]
spec fn stored(x: Inputs, slots: Seq<Origin>, cuts: Seq<usize>, n: int, names: Seq<u8>) -> bool
    decreases n,
{
    if n <= 0 { n == 0 && names.len() == 0 } else {
        exists|before: Seq<u8>, e: Disk| stored(x, slots, cuts, n-1, before) &&
            from(x, slots, cuts, n-1, e) && #[trigger] appended(before, e, names)
    }
}

spec fn refused(x: Inputs, slots: Seq<Origin>, cuts: Seq<usize>, i: usize, names: Seq<u8>, limit: usize) -> bool {
    &&& stored(x, slots, cuts, i as int, names)
    &&& names.len() <= limit
    &&& exists|e: Disk| #[trigger] from(x, slots, cuts, i as int, e) && names.len() + e.path.len() > limit
}

proof fn charge(x: Inputs, slots: Seq<Origin>, cuts: Seq<usize>, i: usize, before: Seq<u8>, e: Disk, limit: usize)
    requires stored(x, slots, cuts, i as int, before), from(x, slots, cuts, i as int, e), before.len() <= limit,
    ensures if before.len() + e.path.len() <= limit {
        stored(x, slots, cuts, i+1, before + e.path@)
    } else { refused(x, slots, cuts, i, before, limit) },
{
    assert(appended(before, e, before + e.path@));
    reveal_with_fuel(stored, 2);
}

fn grow<'a>(disk: &'a [u8], width: u8, names: &mut Vec<u8>, previous: usize, limit: usize,
    before: Ghost<Seq<u8>>, bytes: Ghost<Seq<u8>>, prior: Ghost<&[u8]>, entry: Ghost<Disk>,
    following: Ghost<Seq<u8>>) -> (r: (&'a [u8], Result<(usize, usize), name::Failure>, u16, u16))
    requires disk@ == bytes@.skip(before@.len() as int) + following@,
        written(before@, bytes@, entry@, prior@, 4),
        previous == prior@.len() <= old(names)@.len() <= limit,
        old(names)@.skip(old(names)@.len() - previous) == prior@@,
        reader::clean(entry@.path@), entry@.data.id.len() == width,
    ensures r.0@ == following@, reader::persisted(r.2, r.3, entry@.data.flags, entry@.stage),
        if old(names)@.len() + entry@.path.len() <= limit {
            r.1 == Ok((old(names)@.len() as usize, entry@.path.len())) && final(names)@ == old(names)@ + entry@.path@
        } else { r.1 == Err(name::Failure::Limit) && final(names)@ == old(names)@ },
{
    let ghost e = entry@;
    let ghost field = bytes@.skip(before@.len() + row::width(e.data.id@, e.data.flags));
    let (tail, expected, bits, extra) = start_row(disk, width, Ghost(4u32), before, bytes, prior, entry, following);
    let (cursor, result) = reader::store(tail, names, previous, limit, expected, prior, Ghost(field), Ghost(e.path@), following);
    (cursor, result, bits, extra)
}

// F113: retain both coordinate systems until the whole arena has grown.
#[verifier::opaque]
spec fn points(body: Seq<u8>, names: Seq<u8>, width: u8, span: storage::Span, e: Disk) -> bool {
    let at = span.offset as int;
    let first = span.name as int;
    &&& 12 <= at && at + 42 + width <= body.len()
    &&& first + span.len <= names.len()
    &&& names.subrange(first, first + span.len) == e.path@
    &&& body.subrange(at + 40, at + 40 + width) == e.data.id@
    &&& stat_words::fields(body.subrange(at, at+40), 0, e.data.stat.0, e.data.stat.1)
    &&& reader::persisted(span.bits, span.extra, e.data.flags, e.stage)
}

spec fn located(x: Inputs, slots: Seq<Origin>, cuts: Seq<usize>, body: Seq<u8>, names: Seq<u8>,
    width: u8, spans: Seq<storage::Span>, i: int) -> bool {
    exists|e: Disk| from(x, slots, cuts, i, e) && #[trigger] points(body, names, width, spans[i], e)
}

spec fn table(x: Inputs, slots: Seq<Origin>, cuts: Seq<usize>, body: Seq<u8>, names: Seq<u8>,
    width: u8, spans: Seq<storage::Span>) -> bool {
    forall|i: int| 0 <= i < spans.len() ==> #[trigger] located(x, slots, cuts, body, names, width, spans, i)
}

proof fn retain(body: Seq<u8>, old_names: Seq<u8>, names: Seq<u8>, width: u8, span: storage::Span, e: Disk)
    requires points(body, old_names, width, span, e), old_names.len() <= names.len(),
        names.take(old_names.len() as int) == old_names,
    ensures points(body, names, width, span, e),
{
    reveal(points);
    let at = span.name as int;
    assert(names.subrange(at, at + span.len) =~= old_names.subrange(at, at + span.len));
}

proof fn extend_table(x: Inputs, slots: Seq<Origin>, cuts: Seq<usize>, body: Seq<u8>, old_names: Seq<u8>,
    names: Seq<u8>, width: u8, spans: Seq<storage::Span>, span: storage::Span, e: Disk)
    requires table(x, slots, cuts, body, old_names, width, spans), names == old_names + e.path@,
        from(x, slots, cuts, spans.len() as int, e), points(body, names, width, span, e),
    ensures table(x, slots, cuts, body, names, width, spans.push(span)),
{
    let next = spans.push(span);
    assert(names.take(old_names.len() as int) =~= old_names);
    assert forall|i: int| 0 <= i < next.len() implies #[trigger] located(x, slots, cuts, body, names, width, next, i) by {
        if i < spans.len() {
            assert(located(x, slots, cuts, body, old_names, width, spans, i));
            let prior = choose|p: Disk| from(x, slots, cuts, i, p) && #[trigger] points(body, old_names, width, spans[i], p);
            retain(body, old_names, names, width, spans[i], prior);
            assert(next[i] == spans[i]);
        } else { assert(next[i] == span); }
    }
}

proof fn locate(body: Seq<u8>, before: Seq<u8>, bytes: Seq<u8>, prior: &[u8], e: Disk, width: u8,
    old_names: Seq<u8>, names: Seq<u8>, span: storage::Span)
    requires written(before, bytes, e, prior, 4), e.data.id.len() == width,
        12 <= before.len() <= bytes.len() <= body.len(), body.take(bytes.len() as int) == bytes,
        span.offset == before.len(), span.name == old_names.len(), span.len == e.path.len(),
        names == old_names + e.path@, reader::persisted(span.bits, span.extra, e.data.flags, e.stage),
    ensures points(body, names, width, span, e),
{
    reveal(points);
    let at = before.len() as int;
    let h = bytes.subrange(at, at + row::width(e.data.id@, e.data.flags));
    assert(body.subrange(at, at+40) =~= h.take(40));
    assert(body.subrange(at+40, at+40+width) =~= h.subrange(40, 40+width));
    assert(names.subrange(span.name as int, span.name + span.len) =~= e.path@);
}

// F114: policy must see the projected replacement metadata and inherited path.
spec fn represents(row: Row, e: Disk) -> bool {
    row.path@ == e.path@ && row.mode == e.data.stat.1 &&
        reader::persisted(row.bits, row.extra, e.data.flags, e.stage)
}

spec fn sourced(x: Inputs, slots: Seq<Origin>, cuts: Seq<usize>, i: int, row: Row) -> bool {
    exists|e: Disk| from(x, slots, cuts, i, e) && #[trigger] represents(row, e)
}

fn project<'a>(body: &[u8], names: &'a [u8], width: u8, span: storage::Span, valid: bool, entry: Ghost<Disk>)
    -> (r: Row<'a>)
    requires points(body@, names@, width, span, entry@),
    ensures represents(r, entry@), r.bits == span.bits, r.extra == span.extra,
{
    proof { reveal(points); }
    let ghost e = entry@;
    let path = storage::path(span, names).unwrap();
    assert(path@ == e.path@);
    let fields = storage::fields(span, body, width as usize).unwrap();
    assert(fields.id@ == e.data.id@);
    let (stat, mode) = stat_words::read(fields.stat, reader::word).unwrap();
    assert(stat == e.data.stat.0 && mode == e.data.stat.1);
    let flags = super::flags::decode(span.bits, span.extra, valid);
    assert(flags.fsmonitor_valid == valid && flags.assume_valid == e.data.flags.assume_valid);
    assert(flags.intent_to_add == e.data.flags.intent_to_add && flags.skip_worktree == e.data.flags.skip_worktree);
    let stage = super::validate::stage(span.bits);
    assert(stage == e.stage);
    Row { path, bits: span.bits, extra: span.extra, mode }
}

fn inspect<'a>(body: &[u8], names: &'a [u8], width: u8, spans: &[storage::Span], valid: bool,
    x: Ghost<Inputs>, slots: Ghost<Seq<Origin>>, cuts: Ghost<Seq<usize>>) -> (rows: Vec<Row<'a>>)
    requires table(x@, slots@, cuts@, body@, names@, width, spans@),
    ensures rows.len() == spans.len(),
        forall|j: int| 0 <= j < rows.len() ==> sourced(x@, slots@, cuts@, j, #[trigger] rows@[j]),
{
    let mut rows = Vec::new();
    let mut i = 0usize;
    while i < spans.len()
        invariant i == rows.len() <= spans.len(), table(x@, slots@, cuts@, body@, names@, width, spans@),
            forall|j: int| 0 <= j < i ==> sourced(x@, slots@, cuts@, j, #[trigger] rows@[j]),
        decreases spans.len() - i,
    {
        assert(located(x@, slots@, cuts@, body@, names@, width, spans@, i as int));
        let ghost e = choose|e: Disk| from(x@, slots@, cuts@, i as int, e) &&
            #[trigger] points(body@, names@, width, spans@[i as int], e);
        let row = project(body, names, width, spans[i], valid, Ghost(e));
        assert(sourced(x@, slots@, cuts@, i as int, row));
        rows.push(row);
        i += 1;
    }
    rows
}

enum Stop { Policy(usize, policy::Error), Limit(usize) }

spec fn clean_prefix(rows: Seq<Row>, first: Row, n: int) -> bool {
    forall|j: int| 0 <= j < n ==> #[trigger] policy::issue(rows, first, j) is None
}

// Storage produced exactly the rows preceding its first refusal. A policy
// error on any of those rows wins; at the refused ordinal no policy runs.
fn decide<'a>(rows: &[Row<'a>], first: Row<'a>, total: usize) -> (r: Result<bool, Stop>)
    requires first.path.len() == 0, rows.len() <= total,
    ensures match r {
        Err(Stop::Policy(i, err)) => i < rows.len() && clean_prefix(rows@, first, i as int) &&
            policy::issue(rows@, first, i as int) == Some(err),
        Err(Stop::Limit(i)) => i == rows.len() < total && clean_prefix(rows@, first, i as int),
        Ok(seen) => rows.len() == total && clean_prefix(rows@, first, total as int) &&
            seen == policy::trees(rows@, total as int),
    },
{
    match policy::scan(rows, first) {
        Err((i, err)) => Err(Stop::Policy(i, err)),
        Ok(seen) => if rows.len() < total { Err(Stop::Limit(rows.len())) } else { Ok(seen) },
    }
}

// Anonymous updates borrow their base path. Only named delta entries can
// appear directly in the merged table, even when every base row is deleted.
proof fn named(x: Inputs, slots: Seq<Origin>, cuts: Seq<usize>, i: int, row: Row)
    requires valid(x), sourced(x, slots, cuts, i, row),
    ensures row.path.len() > 0,
{
    let e = choose|e: Disk| from(x, slots, cuts, i, e) && #[trigger] represents(row, e);
    let src = choose|s: Source| #[trigger] origins::at(slots, cuts, x.start, i as usize, s) &&
        available(x, s) && matches(x, s, e);
    match src {
        Source::Base((j, _)) => { assert(x.original@[j as int].entry.path.len() > 0); },
        Source::Addition(j) => { assert(x.delta@[j as int].path.len() > 0); },
    }
}

spec fn admitted_rows(x: Inputs, slots: Seq<Origin>, cuts: Seq<usize>, total: usize, sparse: bool,
    rows: Seq<Row>, first: Row) -> bool {
    &&& rows.len() == total && first.path.len() == 0
    &&& clean_prefix(rows, first, total as int) && sparse == policy::trees(rows, total as int)
    &&& forall|i: int| 0 <= i < total ==> sourced(x, slots, cuts, i, #[trigger] rows[i]) && rows[i].path.len() > 0
}

spec fn validated(x: Inputs, slots: Seq<Origin>, cuts: Seq<usize>, total: usize, sparse: bool) -> bool {
    exists|rows: Seq<Row>, first: Row| #[trigger] admitted_rows(x, slots, cuts, total, sparse, rows, first)
}

fn validate_prefix(body: &[u8], names: &[u8], width: u8, spans: &[storage::Span], total: usize, limit: usize,
    x: Ghost<Inputs>, slots: Ghost<Seq<Origin>>, cuts: Ghost<Seq<usize>>) -> (r: Option<bool>)
    requires valid(x@), table(x@, slots@, cuts@, body@, names@, width, spans@), spans.len() <= total,
        spans.len() < total ==> refused(x@, slots@, cuts@, spans.len(), names@, limit),
    ensures r is Some ==> spans.len() == total && validated(x@, slots@, cuts@, total, r->Some_0),
{
    let rows = inspect(body, names, width, spans, false, x, slots, cuts);
    let first = Row { path: &[], bits: 0, extra: 0, mode: 0 };
    match decide(rows.as_slice(), first, total) {
        Err(Stop::Policy(i, err)) => {
            assert(i < total && clean_prefix(rows@, first, i as int));
            assert(sourced(x@, slots@, cuts@, i as int, rows@[i as int]));
            assert(policy::issue(rows@, first, i as int) == Some(err));
            None
        },
        Err(Stop::Limit(i)) => {
            assert(i < total && refused(x@, slots@, cuts@, i, names@, limit));
            assert(clean_prefix(rows@, first, i as int));
            None
        },
        Ok(seen) => {
            assert(rows.len() == total && clean_prefix(rows@, first, total as int));
            assert(seen == policy::trees(rows@, total as int));
            proof {
                assert forall|i: int| 0 <= i < total implies #[trigger] rows@[i].path.len() > 0 by {
                    named(x@, slots@, cuts@, i, rows@[i]);
                }
                assert(admitted_rows(x@, slots@, cuts@, total, seen, rows@, first));
                assert(validated(x@, slots@, cuts@, total, seen));
            }
            Some(seen)
        },
    }
}

fn collect<'a>(rows: &'a [u8], count: usize, width: u8, limit: usize, names: &mut Vec<u8>,
    body: &[u8], spans: &mut Vec<storage::Span>,
    x: Ghost<Inputs>, slots: Ghost<Seq<Origin>>, cuts: Ghost<Seq<usize>>,
    bytes: Ghost<Seq<u8>>, prev: Ghost<&[u8]>, following: Ghost<Seq<u8>>)
    -> (r: Result<(&'a [u8], usize), usize>)
    requires readable(x@, width), old(names)@.len() == 0, old(spans)@.len() == 0,
        body@ == bytes@ + following@, body.len() <= u32::MAX, limit <= u32::MAX,
        history(x@, slots@, cuts@, 4, count as int, bytes@, prev@), rows@ == bytes@.skip(12) + following@,
    ensures match r {
        Ok((cursor, last)) => {
            &&& cursor@ == following@ && last == prev@.len() <= final(names)@.len() <= limit
            &&& final(names)@.skip(final(names)@.len() - last) == prev@@
            &&& stored(x@, slots@, cuts@, count as int, final(names)@)
            &&& final(spans)@.len() == count
            &&& table(x@, slots@, cuts@, body@, final(names)@, width, final(spans)@)
        },
        Err(i) => {
            &&& i < count && refused(x@, slots@, cuts@, i, final(names)@, limit)
            &&& final(spans)@.len() == i
            &&& table(x@, slots@, cuts@, body@, final(names)@, width, final(spans)@)
        },
    },
    decreases count,
{
    if count == 0 {
        proof { reveal(history); reveal(stored); }
        assert(rows@ =~= following@);
        assert(names@.skip(0) =~= prev@@);
        return Ok((rows, 0));
    }
    let ghost before;
    let ghost prior;
    let ghost e;
    proof {
        let r = peel(x@, slots@, cuts@, 4, count as int, bytes@, prev@, rows@, following@, width);
        before = r.0;
        prior = r.1;
        e = r.2;
    }
    let ghost tail = bytes@.skip(before.len() as int) + following@;
    assert(body@ =~= before + tail);
    let (disk, last) = collect(rows, count - 1, width, limit, names, body, spans, x, slots, cuts,
        Ghost(before), Ghost(prior), Ghost(tail))?;
    let ghost accepted = names@;
    let offset = body.len() - disk.len();
    let (cursor, result, bits, extra) = grow(disk, width, names, last, limit, Ghost(before), bytes, Ghost(prior), Ghost(e), following);
    proof { charge(x@, slots@, cuts@, (count-1) as usize, accepted, e, limit); }
    match result {
        Err(failure) => {
            assert(failure == name::Failure::Limit);
            Err(count - 1)
        },
        Ok((at, len)) => {
            assert(at == accepted.len() && len == e.path.len());
            assert(names@.skip(at as int) =~= e.path@);
            let span = storage::span(offset, at, len, bits, extra);
            proof {
                header(x@, slots@, cuts@, 4, count-1, before, prior);
                assert(body@.take(bytes@.len() as int) =~= bytes@);
                locate(body@, before, bytes@, prior, e, width, accepted, names@, span);
                extend_table(x@, slots@, cuts@, body@, accepted, names@, width, spans@, span, e);
            }
            spans.push(span);
            Ok((cursor, len))
        },
    }
}

fn check<'a>(d: &[u64], w: &[u64], x: Inputs<'a>, v: u32, source: &[u8], start: usize, end: usize,
    trailer: &[u8], tag: &[u8; 4], width: Option<u8>)
    requires width is Some ==> readable(x, width->Some_0),
        start <= end <= source.len(), valid(x), 2 <= v <= 4, origins::clean(d@, w@, x.original.len()),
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
    seal(x, &slots, &cuts, v, out, count, total, source, start, end, trailer, tag, width);
}

fn seal(x: Inputs, slots: &[Origin], cuts: &[usize], v: u32, mut out: expand::Plain,
    count: usize, total: usize, source: &[u8], start: usize, end: usize, trailer: &[u8], tag: &[u8; 4], width: Option<u8>)
    requires width is Some ==> readable(x, width->Some_0),
        start <= end <= source.len(), count == x.start,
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
    let mut sparse = None;
    let mut names = Vec::new();
    let mut spans = Vec::new();
    let unread = if let Some(size) = width {
        let ghost bytes = decoded.body@.take(stop as int);
        let ghost following = decoded.body@.skip(stop as int);
        assert(decoded.rows@ =~= bytes.skip(12) + following);
        let (cursor, last) = scan(decoded.rows, decoded.count, size, decoded.version == 4,
            Ghost(x), Ghost(slots@), Ghost(cuts@), Ghost(v), Ghost(bytes), Ghost(out.previous), Ghost(following));
        assert(last == out.previous.len());
        assert(cursor@ == forward::kept(ext@, source@, ext@.len() as int, true));
        if decoded.version == 4 {
            if let Some(limit) = storage::budget(decoded.body.len()) {
                assert(limit == if decoded.body.len() * 8 <= u32::MAX { decoded.body.len() * 8 } else { u32::MAX as int });
                assert(decoded.body@ =~= bytes + following);
                match collect(decoded.rows, decoded.count, size, limit, &mut names, decoded.body, &mut spans,
                    Ghost(x), Ghost(slots@), Ghost(cuts@), Ghost(bytes), Ghost(out.previous), Ghost(following)) {
                    Ok((rest, len)) => {
                        assert(rest@ == cursor@ && len == last);
                        assert(stored(x, slots@, cuts@, total as int, names@));
                        assert(spans.len() == total);
                    },
                    Err(i) => {
                        assert(i < total && refused(x, slots@, cuts@, i, names@, limit));
                        assert(spans.len() == i);
                    },
                }
                sparse = validate_prefix(decoded.body, names.as_slice(), size, spans.as_slice(), total, limit,
                    Ghost(x), Ghost(slots@), Ghost(cuts@));
            } else { assert(decoded.body.len() > u32::MAX); }
        }
        Some(cursor)
    } else { None };
    let ghost body = decoded.body@;
    let merged_count = decoded.count;
    let table = extensions(source, start, end, &ext, decoded.body, decoded.rows, stop, tag, unread);
    if let Some(seen) = sparse {
        assert(validated(x, slots@, cuts@, total, seen));
        let image = out.bytes.as_slice();
        assert(image@.take(body.len() as int) =~= body);
        let selected = admit(image, &table, seen, width.unwrap() as usize,
            Ghost(body), Ghost(source@), Ghost(ext@), Ghost(start), Ghost(end), Ghost(stop));
        assert(selection(source@, ext@, seen, selected));
        if let Ok(data) = selected {
            let result = merged_monitor::read(data, merged_count, spans.as_slice());
            assert(merged_monitor::outcome(metadata::payload(source@, ext@, [b'F', b'S', b'M', b'N']),
                total, spans@, result));
            if let Ok((_, flags)) = result {
                proof {
                    projected_flags(x, slots@, cuts@, body, names@, width->Some_0, spans@, flags@);
                }
            }
        }
    }
}

// A dirty bit changes only the monitor evidence, never the persisted flags
// belonging to the selected addition, original or anonymous replacement.
spec fn same_flags(f: Flags, e: Disk) -> bool {
    f.assume_valid == e.data.flags.assume_valid && f.skip_worktree == e.data.flags.skip_worktree &&
        f.intent_to_add == e.data.flags.intent_to_add
}

spec fn sourced_flags(x: Inputs, slots: Seq<Origin>, cuts: Seq<usize>, i: int, f: Flags) -> bool {
    exists|e: Disk| from(x, slots, cuts, i, e) && #[trigger] same_flags(f, e)
}

proof fn projected_flags(x: Inputs, slots: Seq<Origin>, cuts: Seq<usize>, body: Seq<u8>, names: Seq<u8>,
    width: u8, spans: Seq<storage::Span>, flags: Seq<Flags>)
    requires table(x, slots, cuts, body, names, width, spans), flags.len() == spans.len(),
        forall|i: int| 0 <= i < spans.len() ==> merged_monitor::projected(spans[i], #[trigger] flags[i], flags[i].fsmonitor_valid),
    ensures forall|i: int| 0 <= i < spans.len() ==> sourced_flags(x, slots, cuts, i, #[trigger] flags[i]),
{
    reveal(points);
    assert forall|i: int| 0 <= i < spans.len() implies sourced_flags(x, slots, cuts, i, #[trigger] flags[i]) by {
        assert(located(x, slots, cuts, body, names, width, spans, i));
        let e = choose|e: Disk| from(x, slots, cuts, i, e) && #[trigger] points(body, names, width, spans[i], e);
        assert(same_flags(flags[i], e));
    }
}

// F110: use the recovered row region, not a fresh copy of the extensions.
fn extensions(source: &[u8], start: usize, end: usize, ext: &[Extension],
    body: &[u8], rows: &[u8], stop: usize, tag: &[u8; 4], unread: Option<&[u8]>) -> (out: Vec<Extension>)
    requires unread is Some ==> unread->Some_0@ == body@.skip(stop as int),
        start <= end <= source.len(), 12 <= stop <= body.len(),
        sections::parse(source@.subrange(start as int, end as int), end, Seq::empty()) == Ok(ext@),
        sections::bounded(ext@, start as int, end as int),
        rows@ == body@.skip(12),
        rows@.skip(stop - 12) == forward::kept(ext@, source@, ext@.len() as int, true),
    ensures sections::bounded(out@, stop as int, body.len() as int),
        reparsed::retained(source@, ext@, body@, out@, true),
{
    let rest = &rows[stop - 12..];
    assert(rest@ =~= body@.skip(stop as int));
    let rest = match unread { Some(cursor) => cursor, None => rest };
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
    decoded
}

// F115: the real metadata reader receives the whole image, not just the
// body used to compute the offsets. An arbitrary trailer cannot change a hit.
proof fn trailer(body: Seq<u8>, image: Seq<u8>, rows: Seq<Extension>, stop: usize, tag: [u8; 4])
    requires body.len() <= image.len(), image.take(body.len() as int) == body,
        sections::bounded(rows, stop as int, body.len() as int),
    ensures metadata::payload(image, rows, tag) == metadata::payload(body, rows, tag),
{
    let i = choose|i: int| metadata::first(rows, tag, i);
    if metadata::first(rows, tag, i) {
        let range = rows[i].payload;
        let a = range.start as int;
        let b = range.end as int;
        assert(0 <= a <= b <= body.len());
        assert(image.subrange(a, b) =~= body.subrange(a, b));
    }
}

spec fn selection(source: Seq<u8>, ext: Seq<Extension>, sparse: bool,
    result: Result<Option<&[u8]>, Failure>) -> bool {
    let marker = metadata::payload(source, ext, [b's', b'd', b'i', b'r']);
    if sparse && marker is None { result == Err(Failure::Invalid) }
    else if marker is Some && marker->Some_0.len() > 0 { result == Err(Failure::SparsePayload) }
    else {
        result is Ok && metadata::view(result->Ok_0) == metadata::payload(source, ext, [b'F', b'S', b'M', b'N'])
    }
}

fn admit<'a>(image: &'a [u8], table: &[Extension], sparse: bool, width: usize,
    body: Ghost<Seq<u8>>, source: Ghost<Seq<u8>>, ext: Ghost<Seq<Extension>>,
    start: Ghost<usize>, end: Ghost<usize>, stop: Ghost<usize>) -> (r: Result<Option<&'a [u8]>, Failure>)
    requires body@.len() <= image.len(), image@.take(body@.len() as int) == body@,
        sections::bounded(ext@, start@ as int, end@ as int), end@ <= source@.len(),
        sections::bounded(table@, stop@ as int, body@.len() as int),
        reparsed::retained(source@, ext@, body@, table@, true),
    ensures selection(source@, ext@, sparse, r),
{
    proof {
        let link = [b'l', b'i', b'n', b'k'];
        let marker = [b's', b'd', b'i', b'r'];
        let monitor = [b'F', b'S', b'M', b'N'];
        reparsed::preserved(source@, start@, end@, ext@, body@, stop@, table@, true, link);
        reparsed::preserved(source@, start@, end@, ext@, body@, stop@, table@, true, marker);
        reparsed::preserved(source@, start@, end@, ext@, body@, stop@, table@, true, monitor);
        trailer(body@, image@, table@, stop@, link);
        trailer(body@, image@, table@, stop@, marker);
        trailer(body@, image@, table@, stop@, monitor);
        assert(metadata::payload(image@, table@, link) is None);
        assert(metadata::payload(image@, table@, marker) == metadata::payload(source@, ext@, marker));
        assert(metadata::payload(image@, table@, monitor) == metadata::payload(source@, ext@, monitor));
    }
    metadata::monitor(image, table, false, sparse, width)
}
}
