//! F104: interleave v4 expansion and compact validation in a single arena.
use super::{arena, fixed, flags, header, name, scan, walk};
use super::plain_validation::{word, zero};
use super::row_validation::{Error, Row, failure, step};
use std::ops::Range;
use vstd::prelude::*;

verus! {

#[derive(Clone, Copy)]
struct Last {
    len: usize,
    bits: u16,
    saved: usize,
    level: usize,
    sparse: bool,
}

enum Stop { Header(fixed::Failure), Name(name::Failure), Policy(Error) }

spec fn valid(names: Seq<u8>, last: Last) -> bool {
    &&& last.len <= names.len()
    &&& walk(names.skip(names.len() - last.len), 0, 0, 0) == Ok((last.saved, last.level))
}

spec fn policy(before: Seq<u8>, after: Seq<u8>, last: Last, h: header::Header,
    len: usize, result: Result<Last, Error>) -> bool {
    exists|prev: Row, row: Row| {
        &&& prev.path@ == before.skip(before.len() - last.len)
        &&& prev.bits == last.bits && prev.mode == 0 && prev.extra == 0
        &&& row.path@ == after.skip(before.len() as int) && row.path.len() == len
        &&& row.bits == h.bits && row.mode == h.mode && row.extra == h.extra
        &&& #[trigger] failure(prev, row, last.sparse) == match result {
            Err(e) => Some(e), Ok(_) => None,
        }
        &&& result is Ok ==> ({
            let next = result->Ok_0;
            &&& valid(after, next) && next.len == len && next.bits == h.bits
            &&& next.sparse == (last.sparse || h.mode == 0o040000)
        })
    }
}

// Reborrow both paths after the append, even if the allocation moved.
fn validate(names: &[u8], at: usize, len: usize, last: Last, h: header::Header)
    -> (ret: Result<Last, Error>)
    requires at + len == names.len(), valid(names@.take(at as int), last),
    ensures policy(names@.take(at as int), names@, last, h, len, ret),
        ret is Ok ==> valid(names@, ret->Ok_0) && ret->Ok_0.len == len,
{
    let prior = name::path(names, at - last.len, last.len).unwrap();
    let path = name::path(names, at, len).unwrap();
    let prev = Row { path: prior, bits: last.bits, mode: 0, extra: 0 };
    let row = Row { path, bits: h.bits, mode: h.mode, extra: h.extra };
    assert(prior@ =~= names@.take(at as int).skip(at - last.len));
    assert(path@ =~= names@.skip(at as int));
    match step(prev, row, last.saved, last.level, last.sparse) {
        Err(e) => Err(e),
        Ok((saved, level, sparse)) => Ok(Last { len, bits: h.bits, saved, level, sparse }),
    }
}

type State = (Seq<u8>, Seq<u8>, Last);

spec fn expanded(before: Seq<u8>, last: Last, h: header::Header, tail: Seq<u8>, limit: usize,
    rest: Seq<u8>, names: Seq<u8>, result: Result<Last, Stop>) -> bool {
    let expected = (h.bits & 4095) as usize;
    let n = (names.len() - before.len()) as usize;
    match result {
        Err(Stop::Name(e)) => arena::step(tail, rest, before, names, last.len, limit, expected, Err(e)),
        _ => {
            &&& arena::step(tail, rest, before, names, last.len, limit, expected, Ok((before.len() as usize, n)))
            &&& match result {
                Err(Stop::Policy(e)) => policy(before, names, last, h, n, Err(e)),
                Ok(next) => policy(before, names, last, h, n, Ok(next)),
                _ => false,
            }
        },
    }
}

spec fn transition(a: State, width: u8, limit: usize, rest: Seq<u8>, names: Seq<u8>,
    result: Result<Last, Stop>) -> bool {
    let (input, before, last) = a;
    if result is Err && result->Err_0 is Header {
        before == names && header::parsed(input, width as usize, Err(result->Err_0->Header_0), rest)
    } else {
        exists|h: header::Header, tail: Seq<u8>| {
            &&& header::parsed(input, width as usize, Ok(h), tail)
            &&& #[trigger] expanded(before, last, h, tail, limit, rest, names, result)
        }
    }
}

proof fn join(a: State, width: u8, limit: usize, h: header::Header, tail: Seq<u8>,
    rest: Seq<u8>, names: Seq<u8>, result: Result<Last, Stop>)
    requires header::parsed(a.0, width as usize, Ok(h), tail),
        expanded(a.1, a.2, h, tail, limit, rest, names, result),
        !(result is Err && result->Err_0 is Header),
    ensures transition(a, width, limit, rest, names, result),
{
    assert(exists|x: header::Header, s: Seq<u8>| header::parsed(a.0, width as usize, Ok(x), s) &&
        #[trigger] expanded(a.1, a.2, x, s, limit, rest, names, result));
}

#[verifier::prophetic]
spec fn copies<F: Fn(&mut Vec<u8>, Range<usize>)>(copy: F, limit: usize) -> bool {
    &&& forall|v: &mut Vec<u8>, r: Range<usize>| r.start <= r.end <= v@.len() &&
        v@.len() + r.end - r.start <= limit ==> #[trigger] copy.requires((v, r))
    &&& forall|v: &mut Vec<u8>, r: Range<usize>| #[trigger] copy.ensures((v, r), ()) &&
        r.start <= r.end <= v@.len() && v@.len() + r.end - r.start <= limit ==>
        final(v)@ == v@ + v@.subrange(r.start as int, r.end as int)
}

fn read(data: &mut &[u8], names: &mut Vec<u8>, width: u8, limit: usize, last: Last,
    copy: impl Fn(&mut Vec<u8>, Range<usize>)) -> (ret: Result<Last, Stop>)
    requires old(names).len() <= limit, valid(old(names)@, last), copies(copy, limit),
    ensures transition(((*old(data))@, old(names)@, last), width, limit, (*final(data))@, final(names)@, ret),
        final(names).len() <= limit, ret is Ok ==> valid(final(names)@, ret->Ok_0),
        ret is Ok ==> final(names).len() == old(names).len() + ret->Ok_0.len &&
            final(names)@.take(old(names)@.len() as int) == old(names)@,
{
    let h = match header::read(data, width as usize, word) {
        Err(e) => return Err(Stop::Header(e)),
        Ok(h) => h,
    };
    let ghost tail = (*data)@;
    assert(header::parsed((*old(data))@, width as usize, Ok(h), tail));
    let expected = flags::expected(h.bits);
    let ghost a = ((*old(data))@, old(names)@, last);
    let (at, len) = match arena::expand(data, names, last.len, limit, expected, zero, copy) {
        Err(e) => {
            assert(arena::step(tail, (*data)@, old(names)@, names@, last.len, limit, expected, Err(e)));
            assert(expanded(a.1, last, h, tail, limit, (*data)@, names@, Err(Stop::Name(e))));
            proof { join(a, width, limit, h, tail, (*data)@, names@, Err(Stop::Name(e))); }
            return Err(Stop::Name(e));
        },
        Ok(pair) => pair,
    };
    assert(names@.take(at as int) == old(names)@);
    assert(arena::step(tail, (*data)@, old(names)@, names@, last.len, limit, expected, Ok((at, len))));
    let result = validate(names, at, len, last, h);
    assert(policy(old(names)@, names@, last, h, len, result));
    let out = match result {
        Err(e) => Err(Stop::Policy(e)),
        Ok(next) => Ok(next),
    };
    assert(expanded(a.1, last, h, tail, limit, (*data)@, names@, out));
    proof { join(a, width, limit, h, tail, (*data)@, names@, out); }
    out
}

spec fn link(a: State, b: State, width: u8, limit: usize) -> bool {
    transition(a, width, limit, b.0, b.1, Ok(b.2))
}

spec fn chain(input: Seq<u8>, width: u8, limit: usize, n: int, last: State, states: Seq<State>) -> bool {
    &&& states.len() == n+1 && states[n] == last
    &&& states[0] == (input, Seq::<u8>::empty(), Last { len: 0, bits: 0, saved: 0, level: 0, sparse: false })
    &&& forall|i: int| 0 <= i < n ==> #[trigger] link(states[i], states[i+1], width, limit)
}

spec fn prefix(input: Seq<u8>, width: u8, limit: usize, n: int, last: State) -> bool {
    exists|states: Seq<State>| #[trigger] chain(input, width, limit, n, last, states)
}

proof fn advance(input: Seq<u8>, width: u8, limit: usize, n: int, a: State, b: State)
    requires 0 <= n, prefix(input, width, limit, n, a), link(a, b, width, limit),
    ensures prefix(input, width, limit, n+1, b),
{
    let states = choose|s: Seq<State>| chain(input, width, limit, n, a, s);
    let next = states.push(b);
    assert forall|j: int| 0 <= j < n+1 implies #[trigger] link(next[j], next[j+1], width, limit) by {
        if j < n { assert(link(states[j], states[j+1], width, limit)); }
    }
    assert(chain(input, width, limit, n+1, b, next));
}

spec fn stopped(input: Seq<u8>, width: u8, limit: usize, i: int, rest: Seq<u8>, names: Seq<u8>, e: Stop) -> bool {
    exists|a: State| #[trigger] prefix(input, width, limit, i, a) &&
        transition(a, width, limit, rest, names, Err(e))
}

fn check(data: &mut &[u8], names: &mut Vec<u8>, width: u8, limit: usize, count: usize,
    copy: impl Fn(&mut Vec<u8>, Range<usize>) + Copy) -> (ret: Option<Result<Last, (usize, Stop)>>)
    requires (*old(data)).len() <= u32::MAX, old(names).len() == 0, copies(copy, limit),
    ensures final(names).len() <= limit,
        (ret is None <==> count * (42 + width) > (*old(data)).len()),
        ret is None ==> *final(data) == *old(data) && final(names).len() == 0,
        ret is Some && ret->Some_0 is Ok ==> prefix((*old(data))@, width, limit, count as int,
            ((*final(data))@, final(names)@, ret->Some_0->Ok_0)),
        ret is Some && ret->Some_0 is Err ==> ({
            let (i, e) = ret->Some_0->Err_0;
            i < count && stopped((*old(data))@, width, limit, i as int, (*final(data))@, final(names)@, e)
        }),
{
    let total = scan::admit(data.len(), width as usize, count)?;
    let mut last = Last { len: 0, bits: 0, saved: 0, level: 0, sparse: false };
    let ghost first = ((*data)@, names@, last);
    assert(names@ =~= Seq::<u8>::empty());
    assert(chain((*data)@, width, limit, 0, first, seq![first]));
    let mut i = 0usize;
    while i < total as usize
        invariant i <= total == count, count * (42 + width) <= (*old(data)).len(), copies(copy, limit),
            names.len() <= limit, valid(names@, last),
            prefix((*old(data))@, width, limit, i as int, ((*data)@, names@, last)),
        decreases count - i,
    {
        let ghost a = ((*data)@, names@, last);
        match read(data, names, width, limit, last, copy) {
            Err(e) => {
                assert(prefix((*old(data))@, width, limit, i as int, a));
                assert(transition(a, width, limit, (*data)@, names@, Err(e)));
                assert(stopped((*old(data))@, width, limit, i as int, (*data)@, names@, e));
                return Some(Err((i, e)));
            },
            Ok(next) => {
                proof { advance((*old(data))@, width, limit, i as int, a, ((*data)@, names@, next)); }
                last = next;
            },
        }
        i += 1;
    }
    Some(Ok(last))
}

// F106: carry the arena through the actual driver, not a second cursor model.
type Cursor<'a> = (u8, usize, &'a [u8], Vec<u8>);

#[derive(Clone, Copy)]
struct Record {
    ordinal: u32,
    start: usize,
    last: Last,
}

spec fn prior(p: Option<Record>) -> Last {
    match p {
        Some(r) => r.last,
        None => Last { len: 0, bits: 0, saved: 0, level: 0, sparse: false },
    }
}

spec fn state(c: Cursor, p: Option<Record>) -> State {
    (c.2@, c.3@, prior(p))
}

spec fn ready(c: Cursor, p: Option<Record>) -> bool {
    c.3.len() <= c.1 && valid(c.3@, prior(p))
}

// A checked witness for the native prefix copy, with no overlapping borrows.
fn append(names: &mut Vec<u8>, range: Range<usize>)
    requires range.start <= range.end <= old(names).len(),
        old(names).len() + range.end - range.start <= usize::MAX,
    ensures final(names)@ == old(names)@ + old(names)@.subrange(range.start as int, range.end as int),
{
    let mut i = range.start;
    while i < range.end
        invariant range.start <= i <= range.end <= old(names).len(),
            old(names).len() + range.end - range.start <= usize::MAX,
            names@ == old(names)@ + old(names)@.subrange(range.start as int, i as int),
        decreases range.end - i,
    {
        let b = names[i];
        assert(b == old(names)@[i as int]);
        names.push(b);
        i += 1;
        assert(names@ =~= old(names)@ + old(names)@.subrange(range.start as int, i as int));
    }
}

// As in F105 the generic callback must also handle unreachable arguments.
fn next(i: u32, p: Option<Record>, c: &mut Cursor) -> (ret: Result<Record, Option<(u32, Stop)>>)
    ensures final(c).0 == old(c).0, final(c).1 == old(c).1,
        ready(*old(c), p) ==> final(c).3.len() <= old(c).1 && match ret {
            Ok(r) => {
                &&& r.ordinal == i && r.start == old(c).3.len()
                &&& ready(*final(c), Some(r))
                &&& link(state(*old(c), p), state(*final(c), Some(r)), old(c).0, old(c).1)
                &&& final(c).3.len() == r.start + r.last.len
                &&& final(c).3@.take(r.start as int) == old(c).3@
            },
            Err(e) => e is Some && (e->Some_0).0 == i && transition(state(*old(c), p),
                old(c).0, old(c).1, final(c).2@, final(c).3@, Err((e->Some_0).1)),
        },
{
    let start = c.3.len();
    let last = match p {
        Some(r) => r.last,
        None => Last { len: 0, bits: 0, saved: 0, level: 0, sparse: false },
    };
    if start > c.1 || last.len > start { return Err(None); }
    let path = name::path(&c.3, start - last.len, last.len).unwrap();
    assert(path@ =~= c.3@.skip(start - last.len));
    let Ok((end, depth)) = super::components::scan(path, 0, 0, super::find) else { return Err(None); };
    if end != last.saved || depth != last.level { return Err(None); }
    match read(&mut c.2, &mut c.3, c.0, c.1, last, append) {
        Err(e) => Err(Some((i, e))),
        Ok(last) => Ok(Record { ordinal: i, start, last }),
    }
}

spec fn spans(rows: Seq<Record>, names: Seq<u8>, j: int) -> bool {
    let r = rows[j];
    &&& r.ordinal == j
    &&& r.start == if j == 0 { 0int } else { rows[j-1].start + rows[j-1].last.len }
    &&& r.start + r.last.len <= names.len()
    &&& walk(names.subrange(r.start as int, r.start + r.last.len), 0, 0, 0) == Ok((r.last.saved, r.last.level))
}

proof fn trace(initial: Cursor, rows: Seq<Record>, current: Cursor)
    requires initial.3.len() == 0, rows.len() <= u32::MAX, scan::chain(next, rows, initial, current),
    ensures current.0 == initial.0, current.1 == initial.1, ready(current, scan::last(rows)),
        prefix(initial.2@, initial.0, initial.1, rows.len() as int, state(current, scan::last(rows))),
        rows.len() == 0 ==> current.3.len() == 0,
        rows.len() > 0 ==> current.3.len() == rows.last().start + rows.last().last.len,
        forall|j: int| 0 <= j < rows.len() ==> #[trigger] spans(rows, current.3@, j),
    decreases rows.len(),
{
    reveal_with_fuel(scan::chain, 2);
    if rows.len() == 0 {
        let first = state(initial, None);
        assert(initial.3@ =~= Seq::<u8>::empty());
        assert(chain(initial.2@, initial.0, initial.1, 0, first, seq![first]));
        return;
    }
    let earlier = rows.drop_last();
    let r = rows.last();
    let before = choose|s| scan::chain(next, earlier, initial, s) &&
        #[trigger] scan::permits(next, earlier, s, current, Ok(r));
    trace(initial, earlier, before);
    reveal(scan::permits);
    let a = state(before, scan::last(earlier));
    let b = state(current, Some(r));
    assert(link(a, b, initial.0, initial.1));
    advance(initial.2@, initial.0, initial.1, earlier.len() as int, a, b);
    assert forall|j: int| 0 <= j < rows.len() implies #[trigger] spans(rows, current.3@, j) by {
        if j > 0 { assert(earlier[j-1] == rows[j-1]); }
        if j < earlier.len() {
            assert(spans(earlier, before.3@, j));
            let old_row = earlier[j];
            assert(old_row == rows[j]);
            let lo = old_row.start as int;
            let hi = lo + old_row.last.len;
            assert(current.3@.subrange(lo, hi) =~= before.3@.subrange(lo, hi));
        } else {
            assert(current.3@.subrange(r.start as int, r.start + r.last.len) =~=
                current.3@.skip(current.3@.len() - r.last.len));
        }
    }
}

fn driver(input: &[u8], width: u8, limit: usize, count: usize, j: usize)
    requires input.len() <= u32::MAX,
{
    let Some(total) = scan::admit(input.len(), width as usize, count) else {
        assert(count * (42 + width) > input.len());
        return;
    };
    let mut c = (width, limit, input, Vec::<u8>::new());
    let ghost initial = c;
    let mut rows = Vec::new();
    let result = scan::collect(total, &mut rows, &mut c, next);
    proof {
        let n = rows@.len() as int;
        match &result {
            Ok(()) => {
                trace(initial, rows@, c);
                assert(n == count);
                assert(prefix(input@, width, limit, n, state(c, scan::last(rows@))));
            },
            Err(error) => {
                let e = *error;
                let before = choose|s| scan::chain(next, rows@, initial, s) &&
                    #[trigger] scan::permits(next, rows@, s, c, Err(e));
                trace(initial, rows@, before);
                reveal(scan::permits);
                assert(e is Some && (e->Some_0).0 == n < count);
                let cause = (e->Some_0).1;
                let a = state(before, scan::last(rows@));
                assert(transition(a, width, limit, c.2@, c.3@, Err(cause)));
                assert(stopped(input@, width, limit, n, c.2@, c.3@, cause));
            },
        }
        assert(c.3.len() <= limit);
    }
    if result.is_ok() && j < rows.len() {
        assert(spans(rows@, c.3@, j as int));
        let r = rows[j];
        let path = name::path(&c.3, r.start, r.last.len).unwrap();
        assert(r.ordinal == j);
        assert(walk(path@, 0, 0, 0) == Ok((r.last.saved, r.last.level)));
    }
}
}
