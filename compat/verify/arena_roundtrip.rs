//! F97: charge each decoded v4 name, not just the suffix stored on disk.
use super::{arena, compress, compressed, copy, envelope, fixed, name, storage, varint, varint_inverse};
use vstd::prelude::*;

verus! {

pub(super) struct Field<'a> {
    pub path: &'a [u8],
    pub restart: bool,
    pub following: &'a [u8],
}

pub(super) open spec fn clean(path: Seq<u8>) -> bool {
    forall|i: int| 0 <= i < path.len() ==> path[i] != 0
}

pub(super) open spec fn names(rows: Seq<Field>, n: int) -> Seq<u8>
    decreases n,
{
    if n <= 0 { Seq::empty() } else { names(rows, n-1) + rows[n-1].path@ }
}

pub(super) proof fn increasing(rows: Seq<Field>, a: int, b: int)
    requires 0 <= a <= b <= rows.len(),
    ensures names(rows, a).len() <= names(rows, b).len(),
        names(rows, b).take(names(rows, a).len() as int) == names(rows, a),
    decreases b-a,
{
    if a < b { increasing(rows, a, b-1); }
    assert(names(rows, b).take(names(rows, a).len() as int) =~= names(rows, a));
}

// The following bytes may contain another fixed header or arbitrary extensions.
pub(super) proof fn decode(input: Seq<u8>, previous: Seq<u8>, path: Seq<u8>, restart: bool, following: Seq<u8>, n: int)
    requires clean(path), previous.len() <= usize::MAX, path.len() <= usize::MAX,
        compress::shared(previous, path, restart, n),
        input == (varint::encoded(previous.len()-n, 0) + path.skip(n)).push(0) + following,
    ensures ({
        let (strip, tail) = varint::parse(input, 0);
        &&& strip == Some((previous.len()-n) as usize)
        &&& compressed::zero(tail) == Some((path.len()-n) as usize)
        &&& tail.take(path.len()-n) == path.skip(n)
        &&& tail.skip(path.len()-n+1) == following
        &&& previous.take(n) + path.skip(n) == path
    }),
{
    let suffix = path.skip(n);
    let tail = suffix.push(0) + following;
    assert(input =~= varint::encoded(previous.len()-n, 0) + tail);
    varint_inverse::inverse(previous.len()-n, 0, tail);
    assert forall|i: int| 0 <= i < suffix.len() implies #[trigger] tail[i] != 0 by {
        assert(tail[i] == path[n+i]);
    }
    assert(tail[suffix.len() as int] == 0);
    compressed::unique(tail, Some(suffix.len() as usize));
    assert(tail.take(path.len()-n) =~= suffix);
    assert(tail.skip(path.len()-n+1) =~= following);
    assert(previous.take(n) + suffix =~= path);
}

pub(super) proof fn restore(input: Seq<u8>, remaining: Seq<u8>, before: Seq<u8>, after: Seq<u8>,
    prior: Seq<u8>, row: Field, n: int, limit: usize, expected: usize, result: Result<(usize, usize), name::Failure>)
    requires clean(row.path@), prior.len() <= before.len() <= limit, row.path@.len() <= usize::MAX,
        before.skip(before.len() - prior.len()) == prior,
        compress::shared(prior, row.path@, row.restart, n),
        input == (varint::encoded(prior.len()-n, 0) + row.path@.skip(n)).push(0) + row.following@,
        expected == if row.path.len() < 4095 { row.path.len() } else { 4095usize },
        arena::step(input, remaining, before, after, prior.len() as usize, limit, expected, result),
    ensures remaining == row.following@,
        if before.len() + row.path.len() <= limit {
            result == Ok((before.len() as usize, row.path.len())) && after == before + row.path@
        } else {
            result == Err(name::Failure::Limit) && after == before
        },
{
    decode(input, prior, row.path@, row.restart, row.following@, n);
    if let Ok((start, len)) = result {
        let at = before.len() - prior.len();
        assert(before.subrange(at, at+n) =~= prior.take(n));
        assert(after =~= before + row.path@);
    }
}

pub(super) open spec fn encoded(input: Seq<u8>, prior: Seq<u8>, row: Field, n: int) -> bool {
    &&& compress::shared(prior, row.path@, row.restart, n)
    &&& input == (varint::encoded(prior.len()-n, 0) + row.path@.skip(n)).push(0) + row.following@
}

pub(super) fn serialize(prior: &[u8], row: &Field) -> (ret: (Vec<u8>, Ghost<int>))
    ensures encoded(ret.0@, prior@, *row, ret.1@),
{
    let mut wire = Vec::<u8>::new();
    let ghost empty = wire@;
    compress::write(&mut wire, prior, row.path, row.restart).unwrap();
    let ghost n = choose|n: int| #[trigger] compress::shared(prior@, row.path@, row.restart, n) &&
        wire@ == (empty + varint::encoded(prior@.len()-n, 0) + row.path@.skip(n)).push(0);
    assert(empty + varint::encoded(prior@.len()-n, 0) =~= varint::encoded(prior@.len()-n, 0));
    assert(wire@ == (varint::encoded(prior@.len()-n, 0) + row.path@.skip(n)).push(0));
    let ghost field = wire@;
    wire.extend_from_slice(row.following);
    assert(wire@ =~= field + row.following@);
    (wire, Ghost(n))
}

pub(super) fn one(out: &mut Vec<u8>, prior: &[u8], row: &Field, limit: usize,
    wire: &[u8], Ghost(n): Ghost<int>, find: impl Fn(&[u8]) -> Option<usize>)
    -> (result: Result<(usize, usize), name::Failure>)
    requires encoded(wire@, prior@, *row, n), clean(row.path@), prior.len() <= old(out)@.len() <= limit,
        old(out)@.skip(old(out)@.len() - prior.len()) == prior@,
        forall|s: &[u8]| #[trigger] find.requires((s,)),
        forall|s: &[u8], n: Option<usize>| #[trigger] find.ensures((s,), n) ==> compressed::first(s@, n),
    ensures if old(out)@.len() + row.path.len() <= limit {
        result == Ok((old(out)@.len() as usize, row.path.len())) && final(out)@ == old(out)@ + row.path@
    } else {
        result == Err(name::Failure::Limit) && final(out)@ == old(out)@
    },
{
    let mut data = wire;
    let expected = row.path.len().min(4095);
    let result = arena::expand(&mut data, out, prior.len(), limit, expected, find, copy);
    proof {
        restore(wire@, data@, old(out)@, out@, prior@, *row, n, limit, expected, result);
        assert(data@ == row.following@);
    }
    result
}

fn check(rows: &[Field], limit: usize, find: impl Fn(&[u8]) -> Option<usize> + Copy)
    -> (result: (Vec<u8>, usize))
    requires forall|i: int| 0 <= i < rows.len() ==> clean(#[trigger] rows@[i].path@),
        forall|s: &[u8]| #[trigger] find.requires((s,)),
        forall|s: &[u8], n: Option<usize>| #[trigger] find.ensures((s,), n) ==> compressed::first(s@, n),
    ensures result.1 <= rows.len(), result.0@ == names(rows@, result.1 as int), result.0.len() <= limit,
        result.1 == rows.len() <==> names(rows@, rows.len() as int).len() <= limit,
        result.1 < rows.len() ==> names(rows@, result.1 + 1).len() > limit,
{
    let mut out = Vec::<u8>::new();
    let mut previous = 0usize;
    let mut i = 0usize;
    while i < rows.len()
        invariant i <= rows.len(), out@ == names(rows@, i as int), previous <= out.len() <= limit,
            out@.skip(out@.len()-previous) == if i == 0 { Seq::empty() } else { rows@[i-1].path@ },
            forall|j: int| 0 <= j < rows.len() ==> clean(#[trigger] rows@[j].path@),
            forall|s: &[u8]| #[trigger] find.requires((s,)),
            forall|s: &[u8], n: Option<usize>| #[trigger] find.ensures((s,), n) ==> compressed::first(s@, n),
        decreases rows.len() - i,
    {
        let row = &rows[i];
        let prior = if i == 0 { &[] as &[u8] } else { rows[i-1].path };
        assert(prior@ =~= out@.skip(out@.len()-previous));
        assert(prior.len() == previous);
        let ghost before = out@;
        let (wire, n) = serialize(prior, row);
        let result = one(&mut out, prior, row, limit, &wire, n, find);
        let Ok((start, len)) = result else {
            assert(result == Err(name::Failure::Limit));
            proof { increasing(rows@, i+1, rows.len() as int); }
            return (out, i);
        };
        assert(start == before.len());
        let borrowed = name::path(&out, start, len).unwrap();
        assert(borrowed@ =~= row.path@);
        assert(out@.skip(start as int) =~= row.path@);
        previous = len;
        i += 1;
    }
    (out, i)
}

// A failed run still has an exact, readable prefix. No later prefix can fit.
proof fn at(rows: Seq<Field>, bytes: Seq<u8>, accepted: int, limit: usize, i: int)
    requires 0 <= accepted <= rows.len(), bytes == names(rows, accepted), bytes.len() <= limit,
        accepted < rows.len() ==> names(rows, accepted+1).len() > limit, 0 <= i < rows.len(),
    ensures i < accepted <==> names(rows, i+1).len() <= limit,
        i < accepted ==> ({
            let start = names(rows, i).len() as int;
            &&& start + rows[i].path.len() <= bytes.len()
            &&& bytes.subrange(start, start + rows[i].path.len()) == rows[i].path@
        }),
{
    if i < accepted {
        increasing(rows, i+1, accepted);
        let start = names(rows, i).len() as int;
        let end = start + rows[i].path.len();
        assert(bytes.subrange(start, end) =~= names(rows, i+1).skip(start));
        assert(names(rows, i+1).skip(start) =~= rows[i].path@);
    } else {
        increasing(rows, accepted+1, i+1);
    }
}

// F98: offset always addresses the body, even when name addresses a separate arena.
fn project(body: &[u8], disk: &[u8], width: usize, names: &[u8], start: usize, len: usize)
    requires disk.len() <= body.len() <= u32::MAX,
        disk@ == body@.skip(body.len() - disk.len()), start + len <= names.len() <= u32::MAX,
{
    let offset = body.len() - disk.len();
    let Some(original) = fixed::split(disk, width) else { return; };
    let mut tail = original.tail;
    let Ok((bits, extra)) = fixed::read(&mut tail) else { return; };
    let row = storage::span(offset, start, len, bits, extra);
    let recovered = storage::fields(row, body, width).unwrap();
    assert(recovered.stat@ =~= original.stat@);
    assert(recovered.id@ =~= original.id@);
    assert(recovered.tail@ =~= original.tail@);
    let mut remaining = recovered.tail;
    let flags = fixed::read(&mut remaining);
    assert(flags == Ok((row.bits, row.extra)));
    assert(remaining@ == tail@);
    let path = storage::path(row, names).unwrap();
    assert(path@ == names@.subrange(start as int, start + len));
}

fn plain(body: &[u8], disk: &[u8], width: usize, len: usize)
    requires disk.len() <= body.len() <= u32::MAX, disk@ == body@.skip(body.len() - disk.len()),
{
    let Some(original) = fixed::split(disk, width) else { return; };
    let mut data = original.tail;
    if fixed::read(&mut data).is_err() { return; }
    let offset = body.len() - disk.len();
    let start = body.len() - data.len();
    if name::next(data, start - offset, len).is_none() { return; }
    assert(start + len <= body.len());
    project(body, disk, width, body, start, len);
    assert(body@.subrange(start as int, start + len) =~= data@.take(len as int));
}

// A source ordinal and its disk offset are supplied by the enclosing scan.
fn image(bytes: &[u8], width: usize, rows: &[Field], i: usize, offset: usize, plain_len: usize,
    find: impl Fn(&[u8]) -> Option<usize> + Copy)
    requires forall|j: int| 0 <= j < rows.len() ==> clean(#[trigger] rows@[j].path@),
        forall|s: &[u8]| #[trigger] find.requires((s,)),
        forall|s: &[u8], n: Option<usize>| #[trigger] find.ensures((s,), n) ==> compressed::first(s@, n),
{
    let Ok(e) = envelope::read(bytes, width) else { return; };
    let body = e.body;
    let size = body.len();
    assert(size == bytes.len() - width);
    let Some(limit) = storage::budget(size) else {
        assert(bytes.len() - width > u32::MAX);
        return;
    };
    assert(limit <= u32::MAX);
    if i >= e.count || offset > size { return; }
    let disk = &body[offset..];
    if e.version != 4 {
        plain(body, disk, width, plain_len);
        return;
    }
    if e.count != rows.len() { return; }
    let (arena, accepted) = check(rows, limit, find);
    proof {
        let total = names(rows@, rows.len() as int).len();
        assert(accepted == rows.len() <==> total <= 8 * (bytes.len() - width) && total <= u32::MAX);
        at(rows@, arena@, accepted as int, limit, i as int);
        let needed = names(rows@, i+1).len();
        assert(i < accepted <==> needed <= 8 * (bytes.len() - width) && needed <= u32::MAX);
    }
    if i >= accepted { return; }
    let mut start = 0usize;
    let mut j = 0usize;
    while j < i
        invariant j <= i < accepted <= rows.len(), start == names(rows@, j as int).len(),
            names(rows@, accepted as int).len() <= limit,
        decreases i-j,
    {
        proof { increasing(rows@, j+1, accepted as int); }
        start += rows[j].path.len();
        j += 1;
    }
    let len = rows[i].path.len();
    assert(arena@.subrange(start as int, start + len) == rows@[i as int].path@);
    project(body, disk, width, &arena, start, len);
}
}
