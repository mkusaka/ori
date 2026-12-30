//! F78: link successive v4 header and strip decisions to the expanded names.
use super::{arena, compressed, envelope, find, fixed, flags, header, name, scan, storage, varint, word};
use std::ops::Range;
use vstd::prelude::*;
verus! {
#[derive(Clone, Copy)]
struct Cursor<'a> {
    data: &'a [u8],
    width: u8,
    used: usize,
    limit: usize,
}

#[derive(Clone, Copy)]
struct Row<'a> {
    ordinal: u32,
    remaining: usize,
    extra: u16,
    id: &'a [u8],
    bits: u16,
    field: &'a [u8],
    start: usize,
    len: usize,
}

spec fn previous(row: Option<Row>) -> usize {
    if row is Some { row->Some_0.len } else { 0usize }
}

proof fn suffix(s: Seq<u8>, acc: int)
    ensures ({
        let tail = varint::parse(s, acc).1;
        &&& tail.len() <= s.len()
        &&& tail == s.skip(s.len() - tail.len())
        &&& s.len() > 0 ==> tail.len() < s.len()
    }),
    decreases s.len(),
{
    reveal_with_fuel(varint::parse, 2);
    if s.len() > 0 {
        suffix(s.skip(1), acc * 128 + s[0] as int % 128 + 1);
    }
    let tail = varint::parse(s, acc).1;
    assert(tail =~= s.skip(s.len() - tail.len()));
}

spec fn path(field: Seq<u8>, prior: Seq<u8>) -> Seq<u8> {
    let (strip, tail) = varint::parse(field, 0);
    prior.take(prior.len() - strip->Some_0) + tail.take(compressed::zero(tail)->Some_0 as int)
}

spec fn accepted(c: Cursor, p: usize, row: Row, next: Cursor) -> bool {
    let s = c.data@;
    let at = 40 + c.width as int;
    let h = at + if row.bits & 0x4000 != 0 { 4int } else { 2int };
    let (strip, tail) = varint::parse(row.field@, 0);
    let end = compressed::zero(tail);
    &&& row.remaining == s.len()
    &&& row.extra == if row.bits & 0x4000 != 0 { fixed::word(s, at + 2) } else { 0u16 }
    &&& h < s.len() && row.field@ == s.skip(h)
    &&& row.id@ == s.subrange(40, at) && row.bits == fixed::word(s, at)
    &&& row.bits & 0x4000 != 0 ==> fixed::word(s, at + 2) & 0x9fff == 0
    &&& strip is Some && strip->Some_0 <= p <= c.used
    &&& end is Some && compressed::first(tail, end)
    &&& next.data@ == tail.skip(end->Some_0 + 1)
    &&& next.data@.len() < row.field@.len()
    &&& next.data@ == s.skip(s.len() - next.data@.len())
    &&& row.start == c.used && row.len == p - strip->Some_0 + end->Some_0
    &&& next.used == row.start + row.len <= c.limit
    &&& (row.bits & 4095) == if row.len < 4095 { row.len as int } else { 4095int }
}

spec fn rejected(c: Cursor, p: usize, rest: Seq<u8>) -> bool {
    ||| exists|e: fixed::Failure| #[trigger] header::parsed(c.data@, c.width as usize, Err(e), rest)
    ||| exists|h: header::Header, tail: Seq<u8>, e: name::Failure|
        #[trigger] header::parsed(c.data@, c.width as usize, Ok(h), tail) &&
        #[trigger] compressed::outcome(tail, c.used, p, c.limit, (h.bits & 4095) as usize, Err(e), rest)
}

fn read<'a>(i: u32, prior: Option<Row<'a>>, c: &mut Cursor<'a>) -> (ret: Result<Row<'a>, u32>)
    ensures final(c).width == old(c).width, final(c).limit == old(c).limit,
        ret is Ok ==> ret->Ok_0.ordinal == i && accepted(*old(c), previous(prior), ret->Ok_0, *final(c)),
        ret is Err ==> ret->Err_0 == i && final(c).used == old(c).used &&
            (old(c).used <= old(c).limit ==> rejected(*old(c), previous(prior), final(c).data@)),
{
    if c.used > c.limit { return Err(i); }
    let remaining = c.data.len();
    let width = c.width as usize;
    let h = match header::read(&mut c.data, width, word) {
        Ok(h) => h,
        Err(e) => {
            assert(header::parsed(old(c).data@, width, Err(e), c.data@));
            return Err(i);
        },
    };
    let field = c.data;
    let start = c.used;
    let p = match prior { Some(row) => row.len, None => 0 };
    let expected = flags::expected(h.bits);
    let parts = match compressed::read(&mut c.data, start, p, c.limit, expected, find) {
        Ok(parts) => parts,
        Err(e) => {
            assert(header::parsed(old(c).data@, width, Ok(h), field@));
            assert(compressed::outcome(field@, start, p, c.limit, expected, Err(e), c.data@));
            return Err(i);
        },
    };
    let _ = field.len();
    proof {
        suffix(field@, 0);
        let tail = varint::parse(field@, 0).1;
        arena::delimiter(tail);
        assert(c.data@ =~= old(c).data@.skip(old(c).data@.len() - c.data@.len()));
    }
    c.used += parts.len;
    Ok(Row { ordinal: i, remaining, extra: h.extra, id: h.id, bits: h.bits, field, start, len: parts.len })
}

spec fn last_path(rows: Seq<Row>) -> Seq<u8>
    decreases rows.len(),
{
    if rows.len() == 0 { Seq::empty() } else { path(rows.last().field@, last_path(rows.drop_last())) }
}

spec fn bytes(rows: Seq<Row>) -> Seq<u8>
    decreases rows.len(),
{
    if rows.len() == 0 { Seq::empty() } else { bytes(rows.drop_last()) + last_path(rows) }
}

spec fn stored(rows: Seq<Row>, j: int) -> bool {
    let r = rows[j];
    &&& r.start + r.len <= bytes(rows).len()
    &&& bytes(rows).subrange(r.start as int, r.start + r.len) == last_path(rows.take(j + 1))
}

spec fn valid(rows: Seq<Row>, c: Cursor) -> bool {
    &&& bytes(rows).len() == c.used <= c.limit
    &&& last_path(rows).len() == previous(scan::last(rows)) <= c.used
    &&& bytes(rows).skip(c.used - last_path(rows).len()) == last_path(rows)
    &&& forall|j: int| 0 <= j < rows.len() ==> #[trigger] stored(rows, j)
}

proof fn grow(rows: Seq<Row>, c: Cursor, next: Cursor)
    requires rows.len() > 0, valid(rows.drop_last(), c), next.limit == c.limit,
        accepted(c, previous(scan::last(rows.drop_last())), rows.last(), next),
    ensures valid(rows, next),
        arena::step(rows.last().field@, next.data@, bytes(rows.drop_last()), bytes(rows),
            previous(scan::last(rows.drop_last())), c.limit, (rows.last().bits & 4095) as usize,
            Ok((rows.last().start, rows.last().len))),
{
    reveal_with_fuel(bytes, 2);
    reveal_with_fuel(last_path, 2);
    let prev = rows.drop_last();
    let r = rows.last();
    let p = last_path(prev);
    let (strip, tail) = varint::parse(r.field@, 0);
    let keep = p.len() - strip->Some_0;
    assert(bytes(prev).subrange(c.used - p.len(), c.used - strip->Some_0) =~= p.take(keep));
    assert(bytes(rows).take(c.used as int) =~= bytes(prev));
    assert(bytes(rows).skip(c.used as int) =~= last_path(rows));
    assert(bytes(rows) =~= bytes(prev) + p.take(keep) + tail.take(compressed::zero(tail)->Some_0 as int));
    assert forall|j: int| 0 <= j < rows.len() implies #[trigger] stored(rows, j) by {
        if j < prev.len() {
            assert(stored(prev, j));
            assert(rows.take(j + 1) =~= prev.take(j + 1));
            let old = rows[j];
            assert(bytes(rows).subrange(old.start as int, old.start + old.len) =~=
                bytes(prev).subrange(old.start as int, old.start + old.len));
        } else {
            assert(rows.take(j + 1) =~= rows);
            assert(bytes(rows).subrange(r.start as int, r.start + r.len) =~= last_path(rows));
        }
    }
}

// Retain the exact accepted transitions, not just their total byte count.
spec fn wire(rows: Seq<Row>, initial: Cursor, current: Cursor) -> bool
    decreases rows.len(),
{
    if rows.len() == 0 { current == initial } else {
        let prev = rows.drop_last();
        let r = rows.last();
        &&& arena::step(r.field@, current.data@, bytes(prev), bytes(rows), previous(scan::last(prev)),
            current.limit, (r.bits & 4095) as usize, Ok((r.start, r.len)))
        &&& exists|prior: Cursor| wire(prev, initial, prior) && prior.width == current.width &&
            prior.limit == current.limit && #[trigger] accepted(prior, previous(scan::last(prev)), r, current)
    }
}

proof fn prefix(rows: Seq<Row>, initial: Cursor, current: Cursor)
    requires scan::chain(read, rows, initial, current), rows.len() <= u32::MAX, initial.used == 0,
    ensures current.width == initial.width, current.limit == initial.limit,
        valid(rows, current), wire(rows, initial, current),
        current.data@.len() + rows.len() * (42 + initial.width) <= initial.data@.len(),
        current.data@ == initial.data@.skip(initial.data@.len() - current.data@.len()),
    decreases rows.len(),
{
    reveal_with_fuel(scan::chain, 2);
    reveal(scan::permits);
    reveal_with_fuel(wire, 2);
    if rows.len() == 0 {
        assert(initial.data@.skip(0) =~= initial.data@);
        assert(bytes(rows).skip(0) =~= last_path(rows));
        return;
    }
    let prev = rows.drop_last();
    let prior = choose|s| scan::chain(read, prev, initial, s) &&
        #[trigger] scan::permits(read, prev, s, current, Ok(rows.last()));
    prefix(prev, initial, prior);
    assert(accepted(prior, previous(scan::last(prev)), rows.last(), current));
    grow(rows, prior, current);
    assert(current.data@ =~= initial.data@.skip(initial.data@.len() - current.data@.len()));
    assert(rows.len() * (42 + initial.width) == prev.len() * (42 + initial.width) + 42 + initial.width)
        by (nonlinear_arith) requires rows.len() == prev.len() + 1;
}

pub(super) closed spec fn complete(input: &[u8], width: u8, count: usize, limit: usize, rest: &[u8]) -> bool {
    let initial = Cursor { data: input, width, used: 0, limit };
    exists|rows: Seq<Row>, current: Cursor| #[trigger] wire(rows, initial, current) &&
        rows.len() == count && current.data == rest && valid(rows, current)
}

fn collect(input: &[u8], width: u8, count: usize, limit: usize) -> (ret: Option<(Vec<Row<'_>>, Cursor<'_>)>)
    requires input@.len() <= u32::MAX,
    ensures count == 0 ==> ret is Some && ret->Some_0.1.data == input,
        ret is Some ==> ({
            let (rows, current) = ret->Some_0;
            &&& rows.len() == count <= u32::MAX
            &&& scan::chain(read, rows@, Cursor { data: input, width, used: 0, limit }, current)
        }),
{
    let Some(total) = scan::admit(input.len(), width as usize, count) else { return None; };
    let initial = Cursor { data: input, width, used: 0, limit };
    let mut cursor = initial;
    let mut rows = Vec::new();
    let result = scan::collect(total, &mut rows, &mut cursor, read);
    proof {
        if result is Ok {
            prefix(rows@, initial, cursor);
            assert(rows@.len() == count && valid(rows@, cursor) && wire(rows@, initial, cursor));
        } else {
            let prior = choose|s| scan::chain(read, rows@, initial, s) &&
                #[trigger] scan::permits(read, rows@, s, cursor, Err(result->Err_0));
            prefix(rows@, initial, prior);
            reveal(scan::permits);
            assert(result->Err_0 == rows@.len() < count);
            assert(rejected(prior, last_path(rows@).len() as usize, cursor.data@));
            assert(valid(rows@, cursor));
        }
    }
    if result.is_err() { return None; }
    assert(complete(input, width, count, limit, cursor.data));
    Some((rows, cursor))
}

pub(super) fn check(input: &[u8], width: u8, count: usize, limit: usize) -> (ret: Option<&[u8]>)
    requires input@.len() <= u32::MAX,
    ensures count == 0 ==> ret == Some(input),
        ret is Some ==> complete(input, width, count, limit, ret->Some_0) &&
            ret->Some_0@.len() <= input@.len() && ret->Some_0@ == input@.skip(input@.len() - ret->Some_0@.len()),
{
    let (rows, cursor) = collect(input, width, count, limit)?;
    proof { prefix(rows@, Cursor { data: input, width, used: 0, limit }, cursor); }
    Some(cursor.data)
}

// F125: project each measured start before the final extension lookup.
pub(super) closed spec fn measured(input: &[u8], width: u8, limit: usize, at: Seq<usize>, rest: &[u8]) -> bool {
    let initial = Cursor { data: input, width, used: 0, limit };
    exists|rows: Seq<Row>, current: Cursor| #[trigger] wire(rows, initial, current) &&
        valid(rows, current) && current.data == rest && rows.len() == at.len() &&
        forall|j: int| 0 <= j < rows.len() ==> #[trigger] at[j] == 12 + input.len() - rows[j].remaining
}

pub(super) fn positions(input: &[u8], width: u8, count: usize, limit: usize)
    -> (ret: Option<(Vec<usize>, &[u8])>)
    requires 12 + input.len() <= u32::MAX, limit <= u32::MAX,
    ensures ret is Some ==> ({
        let (at, rest) = ret->Some_0;
        &&& at.len() == count && measured(input, width, limit, at@, rest)
        &&& rest.len() <= input.len() && rest@ == input@.skip(input.len() - rest.len())
    }),
{
    let (rows, current) = collect(input, width, count, limit)?;
    let initial = Cursor { data: input, width, used: 0, limit };
    proof { prefix(rows@, initial, current); }
    let mut at = Vec::new();
    while at.len() < count
        invariant
            12 + input.len() <= u32::MAX, limit <= u32::MAX,
            initial == (Cursor { data: input, width, used: 0, limit }),
            at.len() <= count == rows.len() <= u32::MAX,
            scan::chain(read, rows@, initial, current), valid(rows@, current), current.limit == limit,
            forall|j: int| 0 <= j < at.len() ==> #[trigger] at@[j] == 12 + input.len() - rows@[j].remaining,
        decreases count - at.len(),
    {
        let j = at.len();
        proof {
            locate(rows@, initial, current, j as int);
            assert(stored(rows@, j as int));
        }
        let row = rows[j];
        let start = 12 + input.len() - row.remaining;
        let span = storage::span(start, row.start, row.len, row.bits, row.extra);
        at.push(span.offset as usize);
    }
    assert(wire(rows@, initial, current));
    Some((at, current.data))
}

// F99: keep row starts relative to the end until the body is known.
spec fn after(rows: Seq<Row>, current: Cursor, j: int) -> int {
    if j+1 == rows.len() { current.data@.len() as int } else { rows[j+1].remaining as int }
}

spec fn located(input: Seq<u8>, width: u8, r: Row, j: int, next: int) -> bool {
    let s = input.skip(input.len() - r.remaining);
    let at = 40 + width as int;
    let h = at + if r.bits & 0x4000 != 0 { 4int } else { 2int };
    let tail = varint::parse(r.field@, 0).1;
    let nul = compressed::zero(tail);
    &&& r.ordinal == j
    &&& j == 0 ==> r.remaining == input.len()
    &&& 0 <= next < r.remaining <= input.len()
    &&& h < s.len() && r.field@ == s.skip(h)
    &&& r.id@ == s.subrange(40, at)
    &&& r.bits == fixed::word(s, at)
    &&& r.extra == if r.bits & 0x4000 != 0 { fixed::word(s, at + 2) } else { 0u16 }
    &&& r.extra & 0x9fff == 0
    &&& nul is Some && next == tail.len() - nul->Some_0 - 1
}

proof fn locate(rows: Seq<Row>, initial: Cursor, current: Cursor, j: int)
    requires scan::chain(read, rows, initial, current), rows.len() <= u32::MAX, initial.used == 0,
        0 <= j < rows.len(),
    ensures located(initial.data@, initial.width, rows[j], j, after(rows, current, j)),
        current.data@.len() <= after(rows, current, j),
    decreases rows.len(),
{
    reveal_with_fuel(scan::chain, 2);
    reveal(scan::permits);
    let prev = rows.drop_last();
    let prior = choose|s| scan::chain(read, prev, initial, s) &&
        #[trigger] scan::permits(read, prev, s, current, Ok(rows.last()));
    prefix(prev, initial, prior);
    let r = rows.last();
    assert(accepted(prior, previous(scan::last(prev)), r, current));
    if j < prev.len() {
        locate(prev, initial, prior, j);
        assert(prev[j] == rows[j]);
        if j+1 < prev.len() { assert(prev[j+1] == rows[j+1]); }
        assert(after(rows, current, j) == after(prev, prior, j));
    } else {
        if j == 0 { assert(prior == initial); }
        assert(0u16 & 0x9fff == 0) by (bit_vector);
        assert(r.ordinal == j);
    }
}

fn project<'a>(body: &[u8], width: u8, r: Row, j: usize, next: Ghost<int>, arena: &'a [u8]) -> (value: &'a [u8])
    requires 12 <= body.len() <= u32::MAX, located(body@.skip(12), width, r, j as int, next@),
        r.start + r.len <= arena.len() <= u32::MAX,
    ensures value@ == arena@.subrange(r.start as int, r.start + r.len),
{
    let offset = body.len() - r.remaining;
    let span = storage::span(offset, r.start, r.len, r.bits, r.extra);
    let fields = storage::fields(span, body, width as usize).unwrap();
    let ghost disk = body@.skip(12).skip(body.len() - 12 - r.remaining);
    let ghost at = 40 + width as int;
    assert(disk =~= body@.skip(offset as int));
    assert(fields.stat@ =~= disk.take(40));
    assert(fields.id@ =~= disk.subrange(40, at));
    assert(fields.id@ == r.id@);
    assert(fields.tail@ =~= disk.skip(at));
    assert(fixed::word(fields.tail@, 0) == fixed::word(disk, at));
    if flags::extended(span.bits) {
        assert(fixed::word(fields.tail@, 2) == fixed::word(disk, at+2));
    }
    let mut tail = fields.tail;
    let flags = fixed::read(&mut tail);
    assert(flags == Ok((span.bits, span.extra)));
    assert(tail@ =~= r.field@);
    let path = storage::path(span, arena).unwrap();
    assert(path@ == arena@.subrange(r.start as int, r.start + r.len));
    assert(r.ordinal == j && 12 <= span.offset < body.len() - next@);
    path
}

// Replay the measured transitions through the real arena expander. Only the
// proof harness needs two passes; the production scan builds spans in place.
fn build(rows: &[Row], initial: Ghost<Cursor>, current: Ghost<Cursor>, limit: usize,
    copy: impl FnOnce(&mut Vec<u8>, Range<usize>) + Copy) -> (out: Vec<u8>)
    requires wire(rows@, initial@, current@), current@.limit == limit, initial@.used == 0,
        forall|v: &mut Vec<u8>, r: Range<usize>| r.start <= r.end <= v@.len() && v@.len() + r.end - r.start <= limit
            ==> #[trigger] copy.requires((v, r)),
        forall|v: &mut Vec<u8>, r: Range<usize>| #[trigger] copy.ensures((v, r), ()) &&
            r.start <= r.end <= v@.len() && v@.len() + r.end - r.start <= limit ==>
            final(v)@ == v@ + v@.subrange(r.start as int, r.end as int),
    ensures out@ == bytes(rows@), out.len() == current@.used <= limit,
    decreases rows.len(),
{
    reveal_with_fuel(wire, 2);
    if rows.is_empty() { return Vec::new(); }
    let (prev, last) = rows.split_at(rows.len()-1);
    let r = last[0];
    assert(prev@ =~= rows@.drop_last());
    let ghost prior = choose|c: Cursor| wire(prev@, initial@, c) && c.width == current@.width &&
        c.limit == current@.limit && #[trigger] accepted(c, previous(scan::last(prev@)), r, current@);
    let mut arena = build(prev, initial, Ghost(prior), limit, copy);
    let p = if prev.is_empty() { 0 } else { prev[prev.len()-1].len };
    assert(p == previous(scan::last(prev@)));
    let expected = flags::expected(r.bits);
    let mut data = r.field;
    let result = arena::expand(&mut data, &mut arena, p, limit, expected, find, copy);
    proof {
        assert(accepted(prior, p, r, current@));
        assert(result is Ok);
        assert(data@ == current@.data@);
        assert(arena@ == bytes(rows@));
        assert(result == Ok((r.start, r.len)));
    }
    arena
}

fn image(bytes_on_disk: &[u8], width: u8, j: usize,
    copy: impl FnOnce(&mut Vec<u8>, Range<usize>) + Copy)
    requires forall|v: &mut Vec<u8>, r: Range<usize>| r.start <= r.end <= v@.len() && v@.len() + r.end - r.start <= usize::MAX
            ==> #[trigger] copy.requires((v, r)),
        forall|v: &mut Vec<u8>, r: Range<usize>| #[trigger] copy.ensures((v, r), ()) &&
            r.start <= r.end <= v@.len() && v@.len() + r.end - r.start <= usize::MAX ==>
            final(v)@ == v@ + v@.subrange(r.start as int, r.end as int),
{
    let Ok(e) = envelope::read(bytes_on_disk, width as usize) else { return; };
    if e.version != 4 { return; }
    let Some(limit) = storage::budget(e.body.len()) else { return; };
    assert(e.rows@ =~= e.body@.skip(12));
    let Some((rows, current)) = collect(e.rows, width, e.count, limit) else { return; };
    if j >= rows.len() { return; }
    let initial = Cursor { data: e.rows, width, used: 0, limit };
    let ghost next = after(rows@, current, j as int);
    proof {
        prefix(rows@, initial, current);
        locate(rows@, initial, current, j as int);
        assert(stored(rows@, j as int));
        assert(j == 0 ==> e.body.len() - rows@[j as int].remaining == 12);
        assert(e.body.len() - next <= e.body.len() - current.data.len());
    }
    let arena = build(&rows, Ghost(initial), Ghost(current), limit, copy);
    let path = project(e.body, width, rows[j], j, Ghost(next), &arena);
    assert(path@ == last_path(rows@.take(j+1)));
}
}
