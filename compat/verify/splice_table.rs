//! F119: select the emitted monitor through the index extension table.
use super::{dispatch, dispatch::Extension, envelope, frame, metadata, retained_rows::{self, find}, sections};
use vstd::prelude::*;

verus! {

#[derive(Clone, Copy)]
pub(super) struct Around<'a> {
    pub cut: usize,
    pub tail: &'a [u8],
    pub trailer: &'a [u8],
    pub sparse: bool,
    pub digest: Option<&'a [u8]>,
}

pub(super) open spec fn monitor() -> [u8; 4] { [b'F', b'S', b'M', b'N'] }
spec fn link() -> [u8; 4] { [b'l', b'i', b'n', b'k'] }
pub(super) open spec fn marker() -> [u8; 4] { [b's', b'd', b'i', b'r'] }

// IEOT, TREE, REUC and UNTR before the monitor, EOIE after it. Allow
// other optional records; payload bytes never participate in dispatch.
pub(super) open spec fn neighbors(s: Seq<u8>) -> bool
    decreases s.len(),
{
    s.len() == 0 || {
        &&& s.len() >= 8
        &&& 65 <= s[0] <= 90
        &&& !dispatch::same(sections::tag(s), monitor())
        &&& 8 + sections::length(s) <= s.len()
        &&& neighbors(s.skip(8 + sections::length(s)))
    }
}

pub(super) open spec fn suffix(t: Seq<u8>, sparse: bool) -> bool {
    if sparse {
        t.len() >= 8 && sections::tag(t) == marker() && sections::length(t) == 0 && neighbors(t.skip(8))
    } else { neighbors(t) }
}

pub(super) open spec fn valid(before: Seq<u8>, a: Around) -> bool {
    &&& a.cut <= before.len()
    &&& neighbors(before.skip(a.cut as int))
    &&& suffix(a.tail@, a.sparse)
    &&& a.digest is Some ==> a.cut <= u32::MAX && a.digest->Some_0@.len() + 4 <= u32::MAX
}

// The original single-extension case remains available for every prefix.
fn alone(before: &[u8]) -> (a: Around<'static>)
    ensures valid(before@, a), a.cut == before.len(), a.tail.len() == 0, a.trailer.len() == 0,
{
    Around { cut: before.len(), tail: &[], trailer: &[], sparse: false, digest: None }
}

pub(super) open spec fn framed(wire: Seq<u8>) -> bool {
    &&& wire.len() >= 8
    &&& wire.take(4) == seq![b'F', b'S', b'M', b'N']
    &&& frame::be(wire, 4) == wire.len() - 8
}

spec fn absent(rows: Seq<Extension>, key: [u8; 4]) -> bool {
    forall|i: int| 0 <= i < rows.len() ==> !dispatch::same(#[trigger] rows[i].tag, key)
}

proof fn missing(image: Seq<u8>, rows: Seq<Extension>, key: [u8; 4])
    requires absent(rows, key),
    ensures metadata::payload(image, rows, key) is None,
{
    let i = choose|i: int| metadata::first(rows, key, i);
    assert(!metadata::first(rows, key, i));
}

// Advance the production parse relation by a whole sequence of records.
// An index in the retained table counts known tags, not wire headers.
proof fn advance(s: Seq<u8>, tail: Seq<u8>, body: usize, rows: Seq<Extension>) -> (r: Seq<Extension>)
    requires neighbors(s), s.len() + tail.len() <= body,
    ensures sections::parse(s + tail, body, rows) == sections::parse(tail, body, r),
        rows.len() <= r.len(),
        forall|j: int| 0 <= j < rows.len() ==> #[trigger] r[j] == rows[j],
        forall|j: int| rows.len() <= j < r.len() ==> {
            let t = #[trigger] r[j].tag;
            !dispatch::same(t, monitor()) && !dispatch::same(t, link()) && !dispatch::same(t, marker())
        },
    decreases s.len(),
{
    if s.len() == 0 {
        assert(s + tail =~= tail);
        return rows;
    }
    reveal_with_fuel(neighbors, 2);
    reveal_with_fuel(sections::parse, 2);
    let t = sections::tag(s);
    let n = sections::length(s);
    assert(sections::tag(s + tail) == t && sections::length(s + tail) == n);
    let start = body - s.len() - tail.len() + 8;
    let row = Extension { tag: t, payload: start as usize..(start + n) as usize };
    let next = if dispatch::known(t) { rows.push(row) } else { rows };
    assert((s + tail).skip(8 + n) =~= s.skip(8 + n) + tail);
    let result = advance(s.skip(8 + n), tail, body, next);
    assert forall|j: int| 0 <= j < rows.len() implies #[trigger] result[j] == rows[j] by {
        assert(next[j] == rows[j]);
    }
    if dispatch::known(t) { assert(result[rows.len() as int] == row); }
    result
}

proof fn finish(tail: Seq<u8>, body: usize, sparse: bool, rows: Seq<Extension>) -> (r: Seq<Extension>)
    requires tail.len() <= body,
        if sparse { tail.len() >= 8 && sections::tag(tail) == marker() && sections::length(tail) == 0 &&
            neighbors(tail.skip(8)) } else { neighbors(tail) },
        absent(rows, marker()), absent(rows, link()),
    ensures sections::parse(tail, body, rows) == Ok(r), absent(r, link()),
        rows.len() <= r.len(), forall|j: int| 0 <= j < rows.len() ==> #[trigger] r[j] == rows[j],
        sparse ==> metadata::first(r, marker(), rows.len() as int) &&
            r[rows.len() as int].payload.start == r[rows.len() as int].payload.end <= body,
        !sparse ==> absent(r, marker()),
{
    reveal_with_fuel(sections::parse, 2);
    let pos = (body - tail.len() + 8) as usize;
    let next = if sparse { rows.push(Extension { tag: marker(), payload: pos..pos }) } else { rows };
    let rest = if sparse { tail.skip(8) } else { tail };
    let result = advance(rest, Seq::empty(), body, next);
    assert(rest + Seq::empty() =~= rest);
    assert forall|j: int| 0 <= j < rows.len() implies #[trigger] result[j] == rows[j] by {
        assert(next[j] == rows[j]);
    }
    if sparse { assert(result[rows.len() as int] == next[rows.len() as int]); }
    result
}

pub(super) open spec fn leading(s: Seq<u8>) -> bool {
    &&& 8 <= s.len()
    &&& sections::tag(s) == [b'I', b'E', b'O', b'T']
    &&& 8 + sections::length(s) <= s.len()
}

pub(super) open spec fn selected(before: Seq<u8>, cut: usize, value: Option<&[u8]>) -> bool {
    let s = before.skip(cut as int);
    leading(s) ==> metadata::view(value) == Some(s.subrange(8, 8 + sections::length(s)))
}

pub(super) open spec fn restart(s: Seq<u8>) -> Option<Seq<u8>> {
    find(s, [b'I', b'E', b'O', b'T'])
}

// Skip whole records, not byte strings inside their payloads. An empty
// matching payload is still a match and blocks fallback to the suffix.
pub(super) proof fn concatenate(s: Seq<u8>, tail: Seq<u8>)
    requires super::eoie::complete(s),
    ensures restart(s + tail) == if restart(s) is Some { restart(s) } else { restart(tail) },
    decreases s.len(),
{
    reveal_with_fuel(super::eoie::complete, 2);
    reveal_with_fuel(find, 2);
    if s.len() == 0 {
        assert(s + tail =~= tail);
    } else {
        let end = 8 + sections::length(s);
        assert(end == super::eoie::span(s));
        assert(sections::length(s + tail) == sections::length(s));
        assert(sections::tag(s + tail) == sections::tag(s));
        assert((s + tail).subrange(8, end) =~= s.subrange(8, end));
        assert((s + tail).skip(end) =~= s.skip(end) + tail);
        concatenate(s.skip(end), tail);
    }
}

#[verifier::opaque]
pub(super) open spec fn choice(before: Seq<u8>, a: Around, value: Option<&[u8]>) -> bool {
    let prior = restart(before.skip(a.cut as int));
    metadata::view(value) == if prior is Some { prior } else { restart(a.tail@) }
}

proof fn selection(image: Seq<u8>, body: usize, rest: Seq<u8>, before: Seq<u8>,
    wire: Seq<u8>, a: Around, rows: Seq<Extension>, value: Option<&[u8]>)
    requires valid(before, a), framed(wire), a.cut <= body <= image.len(),
        rest == image.subrange(a.cut as int, body as int),
        rest == before.skip(a.cut as int) + (wire + a.tail@),
        sections::parse(rest, body, Seq::empty()) == Ok(rows),
        metadata::view(value) == metadata::payload(image, rows, [b'I', b'E', b'O', b'T']),
    ensures selected(before, a.cut, value), choice(before, a, value),
{
    let key = [b'I', b'E', b'O', b'T'];
    reveal(choice);
    retained_rows::resolve(image, body, rest, Seq::empty(), rows, key);
    let prefix = before.skip(a.cut as int);
    super::splice_offsets::join(prefix, Seq::empty());
    assert(prefix + Seq::empty() =~= prefix);
    concatenate(prefix, wire + a.tail@);
    reveal_with_fuel(find, 2);
    assert(sections::tag(wire + a.tail@) == monitor());
    assert(8 + sections::length(wire + a.tail@) == wire.len());
    assert((wire + a.tail@).skip(wire.len() as int) =~= a.tail@);
    assert(restart(wire + a.tail@) == restart(a.tail@));
}

proof fn table(image: Seq<u8>, before: Seq<u8>, wire: Seq<u8>, a: Around, body: usize)
    requires valid(before, a), framed(wire), image == before + wire + a.tail@ + a.trailer@,
        body == before.len() + wire.len() + a.tail@.len(),
    ensures ({
        let result = sections::parse(image.subrange(a.cut as int, body as int), body, Seq::empty());
        let rows = result->Ok_0;
        &&& result is Ok
        &&& metadata::payload(image, rows, monitor()) == Some(wire.skip(8))
        &&& metadata::payload(image, rows, link()) is None
        &&& metadata::payload(image, rows, marker()) == if a.sparse { Some(Seq::empty()) } else { None }
    }),
{
    let prefix = before.skip(a.cut as int);
    let rest = wire + a.tail@;
    assert(image.subrange(a.cut as int, body as int) =~= prefix + rest);
    let prior = advance(prefix, rest, body, Seq::empty());
    let i = prior.len() as int;
    let start = before.len() + 8;
    let end = before.len() + wire.len();
    assert(sections::tag(rest) == monitor());
    assert(sections::length(rest) == wire.len() - 8);
    assert(rest.skip(wire.len() as int) =~= a.tail@);
    let row = Extension { tag: monitor(), payload: start as usize..end as usize };
    let next = prior.push(row);
    let rows = finish(a.tail@, body, a.sparse, next);
    reveal_with_fuel(sections::parse, 2);
    assert(sections::parse(rest, body, prior) == Ok(rows));
    assert(rows[i] == row);
    assert forall|j: int| 0 <= j < i implies !dispatch::same(#[trigger] rows[j].tag, monitor()) by {
        assert(next[j] == prior[j]);
    }
    metadata::unique(rows, monitor(), i);
    assert(image.subrange(start as int, end as int) =~= wire.skip(8));
    missing(image, rows, link());
    if a.sparse {
        metadata::unique(rows, marker(), i+1);
        let p = rows[i+1].payload.start as int;
        assert(image.subrange(p, p) =~= Seq::<u8>::empty());
    } else { missing(image, rows, marker()); }
}

fn lookup<'a>(out: &'a [u8], rows: &[Extension]) -> (data: Option<&'a [u8]>)
    ensures metadata::view(data) == metadata::payload(out@, rows@, [b'I', b'E', b'O', b'T']),
{
    metadata::get(out, rows, &[b'I', b'E', b'O', b'T'])
}

fn resolve<'a>(image: &'a [u8], body: usize, rest: &[u8], a: Around,
    Ghost(before): Ghost<Seq<u8>>, Ghost(wire): Ghost<Seq<u8>>)
    -> (data: (&'a [u8], Option<&'a [u8]>))
    requires valid(before, a), framed(wire), image@ == before + wire + a.tail@ + a.trailer@,
        body == before.len() + wire.len() + a.tail@.len(),
        rest@ == image@.subrange(a.cut as int, body as int),
    ensures data.0@ == wire.skip(8), selected(before, a.cut, data.1), choice(before, a, data.1),
{
    proof { table(image@, before, wire, a, body); }
    let (cut, rows) = envelope::finish(body, rest).ok().unwrap();
    assert(cut == a.cut);
    let result = metadata::monitor(image, &rows, false, a.sparse, a.trailer.len());
    let index = lookup(image, &rows);
    proof {
        let prefix = before.skip(cut as int);
        assert(rest@ =~= prefix + (wire + a.tail@));
        selection(image@, body, rest@, before, wire, a, rows@, index);
    }
    (result.ok().unwrap().unwrap(), index)
}

pub(super) fn select<'a>(out: &'a mut Vec<u8>, base: usize, a: Around)
    -> (data: (&'a [u8], Option<&'a [u8]>))
    requires base <= old(out)@.len(), valid(old(out)@.take(base as int), a),
        framed(old(out)@.skip(base as int)),
    ensures data.0@ == old(out)@.skip(base as int).skip(8),
        selected(old(out)@.take(base as int), a.cut, data.1),
        choice(old(out)@.take(base as int), a, data.1),
{
    let ghost before = out@.take(base as int);
    let ghost wire = out@.skip(base as int);
    assert(out@ =~= before + wire);
    let end = out.len();
    if let Some(digest) = a.digest {
        super::splice_offsets::seal(out, base, a, digest);
    } else {
        out.extend_from_slice(a.tail);
        assert(out@ =~= before + wire + a.tail@);
        assert(out@.skip(end as int) =~= a.tail@);
    }
    assert(out@.take(end as int) =~= before + wire);
    let body = out.len();
    let ghost complete = out@;
    out.extend_from_slice(a.trailer);
    let (content, _) = out.as_slice().split_at(body);
    let (_, tail) = content.split_at(end);
    proof {
        assert(content@ =~= complete);
        assert(tail@ =~= complete.skip(end as int));
        assert(complete =~= before + wire + tail@);
        assert(out@ =~= complete + a.trailer@);
    }
    let (_, rest) = content.split_at(a.cut);
    assert(rest@ =~= out@.subrange(a.cut as int, body as int));
    let result = resolve(out, body, rest, Around { tail, digest: None, ..a }, Ghost(before), Ghost(wire));
    proof { reveal(choice); }
    result
}
}
