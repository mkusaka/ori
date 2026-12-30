//! F103: read and validate each plain row before inspecting the next header.
use super::{compressed, fixed, flags, header, name, scan, stat_words, uncompressed, walk};
use super::row_validation::{Error, Row, failure, step};
use vstd::prelude::*;

verus! {

pub(super) enum Stop { Header(fixed::Failure), Name, Policy(Error) }

pub(super) fn word(a: [u8; 4]) -> (n: u32)
    ensures n == stat_words::be(a@, 0),
{
    a[0] as u32 * 0x1000000 + a[1] as u32 * 0x10000 + a[2] as u32 * 256 + a[3] as u32
}

pub(super) fn zero(s: &[u8]) -> (n: Option<usize>)
    ensures compressed::first(s@, n),
{
    let mut i = 0usize;
    while i < s.len()
        invariant i <= s.len(), forall|k: int| 0 <= k < i ==> #[trigger] s@[k] != 0,
        decreases s.len() - i,
    {
        if s[i] == 0 { return Some(i); }
        i += 1;
    }
    None
}

pub(super) closed spec fn field(s: Seq<u8>, width: u8, row: Row, rest: Seq<u8>) -> bool {
    exists|h: header::Header, tail: Seq<u8>| {
        let size = (s.len() - tail.len()) as usize;
        let n = row.path.len();
        &&& #[trigger] header::parsed(s, width as usize, Ok(h), tail)
        &&& row.bits == h.bits && row.extra == h.extra && row.mode == h.mode
        &&& uncompressed::accepts(tail, (h.bits & 4095) as usize, size, n)
        &&& row.path@ == tail.take(n as int)
        &&& rest == tail.skip(uncompressed::end(size, n))
    }
}

pub(super) closed spec fn rejected(s: Seq<u8>, width: u8, prev: Row, sparse: bool, rest: Seq<u8>, cause: Stop) -> bool {
    match cause {
        Stop::Header(e) => header::parsed(s, width as usize, Err(e), rest),
        Stop::Name => exists|h: header::Header| {
            &&& #[trigger] header::parsed(s, width as usize, Ok(h), rest)
            &&& forall|n: usize| !#[trigger] uncompressed::accepts(rest,
                (h.bits & 4095) as usize, (s.len() - rest.len()) as usize, n)
        },
        Stop::Policy(e) => exists|row: Row| #[trigger] field(s, width, row, rest) &&
            failure(prev, row, sparse) == Some(e),
    }
}

pub(super) fn read<'a>(data: &mut &'a [u8], width: u8, prev: Row, saved: usize, level: usize, sparse: bool)
    -> (result: Result<(Row<'a>, usize, usize, bool), Stop>)
    requires walk(prev.path@, 0, 0, 0) == Ok((saved, level)),
    ensures match result {
        Err(e) => rejected((*old(data))@, width, prev, sparse, (*final(data))@, e),
        Ok((row, end, depth, seen)) => {
            &&& field((*old(data))@, width, row, (*final(data))@)
            &&& failure(prev, row, sparse) is None
            &&& walk(row.path@, 0, 0, 0) == Ok((end, depth))
            &&& seen == (sparse || row.mode == 0o040000)
        },
    },
{
    let size = data.len();
    let h = match header::read(data, width as usize, word) {
        Err(e) => return Err(Stop::Header(e)),
        Ok(h) => h,
    };
    let tail = *data;
    assert(header::parsed((*old(data))@, width as usize, Ok(h), tail@));
    let header = size - tail.len();
    let bits = h.bits;
    let expected = flags::expected(bits);
    assert(bits & 4095u16 <= 4095u16) by (bit_vector);
    let length = uncompressed::read(data, expected, header,
        || -> (n: Option<usize>) ensures compressed::first(tail@, n), { zero(tail) });
    let Some(len) = length else {
        assert(rejected((*old(data))@, width, prev, sparse, tail@, Stop::Name));
        return Err(Stop::Name);
    };
    assert(uncompressed::accepts(tail@, expected, header, len));
    let path = name::path(tail, 0, len).unwrap();
    let row = Row { path, bits, extra: h.extra, mode: h.mode };
    assert(path@ =~= tail@.take(len as int));
    assert(field((*old(data))@, width, row, (*data)@));
    match step(prev, row, saved, level, sparse) {
        Err(e) => Err(Stop::Policy(e)),
        Ok((end, depth, seen)) => Ok((row, end, depth, seen)),
    }
}

// Each link witnesses one complete field and its acceptance, not just a
// successfully decoded name. No later row is needed to explain a refusal.
type State<'a> = (Seq<u8>, Row<'a>, bool);

spec fn link(width: u8, a: State, b: State) -> bool {
    &&& field(a.0, width, b.1, b.0)
    &&& failure(a.1, b.1, a.2) is None
    &&& b.2 == (a.2 || b.1.mode == 0o040000)
}

spec fn chain(input: Seq<u8>, width: u8, n: int, last: State, states: Seq<State>) -> bool {
    &&& states.len() == n + 1
    &&& states[0].0 == input && states[0].1.path.len() == 0 && !states[0].2
    &&& states[n] == last
    &&& forall|i: int| 0 <= i < n ==> #[trigger] link(width, states[i], states[i+1])
}

pub(super) closed spec fn prefix(input: Seq<u8>, width: u8, n: int, rest: Seq<u8>, prev: Row, sparse: bool) -> bool {
    exists|states: Seq<State>| #[trigger] chain(input, width, n, (rest, prev, sparse), states)
}

pub(super) proof fn advance(input: Seq<u8>, width: u8, i: int, before: Seq<u8>, prev: Row, sparse: bool,
    rest: Seq<u8>, row: Row, seen: bool)
    requires i >= 0, prefix(input, width, i, before, prev, sparse), field(before, width, row, rest),
        failure(prev, row, sparse) is None, seen == (sparse || row.mode == 0o040000),
    ensures prefix(input, width, i+1, rest, row, seen),
{
    let states = choose|s: Seq<State>| chain(input, width, i, (before, prev, sparse), s);
    let next = states.push((rest, row, seen));
    assert forall|j: int| 0 <= j < i+1 implies #[trigger] link(width, next[j], next[j+1]) by {
        if j < i { assert(link(width, states[j], states[j+1])); }
    }
    assert(chain(input, width, i+1, (rest, row, seen), next));
}

pub(super) open spec fn stopped(input: Seq<u8>, width: u8, n: int, rest: Seq<u8>, cause: Stop) -> bool {
    exists|before: Seq<u8>, prev: Row, sparse: bool| {
        &&& #[trigger] prefix(input, width, n, before, prev, sparse)
        &&& rejected(before, width, prev, sparse, rest, cause)
    }
}

pub(super) proof fn empty(input: Seq<u8>, width: u8, initial: Row)
    requires initial.path.len() == 0,
    ensures prefix(input, width, 0, input, initial, false),
{
    assert(chain(input, width, 0, (input, initial, false), seq![(input, initial, false)]));
}

fn check<'a>(data: &mut &'a [u8], width: u8, count: usize, initial: Row<'a>)
    -> (ret: Option<Result<(Row<'a>, bool), (usize, Stop)>>)
    requires (*old(data)).len() <= u32::MAX, initial.path.len() == 0,
    ensures (ret is None <==> count * (42 + width) > (*old(data)).len()),
        ret is None ==> *final(data) == *old(data),
        ret is Some && ret->Some_0 is Err ==> ({
            let (i, cause) = ret->Some_0->Err_0;
            i < count && stopped((*old(data))@, width, i as int, (*final(data))@, cause)
        }),
        ret is Some && ret->Some_0 is Ok ==> prefix((*old(data))@, width, count as int,
            (*final(data))@, (ret->Some_0->Ok_0).0, (ret->Some_0->Ok_0).1),
{
    let total = scan::admit(data.len(), width as usize, count)?;
    let mut prev = initial;
    let mut saved = 0usize;
    let mut level = 0usize;
    let mut sparse = false;
    let mut i = 0usize;
    proof { empty((*data)@, width, prev); }
    while i < total as usize
        invariant i <= total == count, count * (42 + width) <= (*old(data)).len(),
            walk(prev.path@, 0, 0, 0) == Ok((saved, level)),
            prefix((*old(data))@, width, i as int, (*data)@, prev, sparse),
        decreases count - i,
    {
        let ghost before = (*data)@;
        match read(data, width, prev, saved, level, sparse) {
            Err(cause) => {
                assert(prefix((*old(data))@, width, i as int, before, prev, sparse));
                assert(stopped((*old(data))@, width, i as int, (*data)@, cause));
                return Some(Err((i, cause)));
            },
            Ok((row, end, depth, seen)) => {
                proof { advance((*old(data))@, width, i as int, before, prev, sparse, (*data)@, row, seen); }
                prev = row;
                saved = end;
                level = depth;
                sparse = seen;
            },
        }
        i += 1;
    }
    assert(i == count);
    assert(prefix((*old(data))@, width, count as int, (*data)@, prev, sparse));
    Some(Ok((prev, sparse)))
}
}
