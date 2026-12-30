//! F78: link successive v4 header and strip decisions to the expanded names.
use super::{arena, compressed, find, fixed, flags, header, name, scan, varint, word};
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
        ret is Ok ==> accepted(*old(c), previous(prior), ret->Ok_0, *final(c)),
        ret is Err ==> ret->Err_0 == i && final(c).used == old(c).used &&
            (old(c).used <= old(c).limit ==> rejected(*old(c), previous(prior), final(c).data@)),
{
    if c.used > c.limit { return Err(i); }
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
    Ok(Row { id: h.id, bits: h.bits, field, start, len: parts.len })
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

pub(super) fn check(input: &[u8], width: u8, count: usize, limit: usize) -> (ret: Option<&[u8]>)
    requires input@.len() <= u32::MAX,
    ensures count == 0 ==> ret == Some(input),
        ret is Some ==> complete(input, width, count, limit, ret->Some_0) &&
            ret->Some_0@.len() <= input@.len() && ret->Some_0@ == input@.skip(input@.len() - ret->Some_0@.len()),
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
    Some(cursor.data)
}
}
