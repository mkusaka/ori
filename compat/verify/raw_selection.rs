//! F129: derive the v4 copy window from old starts and the new output ordinal.
use super::{expanded_rows::{Entry, previous}, old_restarts, output, restart_rows::starts as boundary,
    raw_rows::{encoded, run, splice, stop}, records};
use vstd::arithmetic::div_mod::{lemma_add_mod_noop_right, lemma_mod_self_0, lemma_small_mod};
use vstd::prelude::*;

verus! {

proof fn distance(width: usize, ordinal: usize, n: int)
    requires width > 0, 0 < n <= width - ordinal % width,
    ensures boundary(width, ordinal + n) == (n == width - ordinal % width),
{
    let remainder = ordinal % width + n;
    lemma_add_mod_noop_right(n, ordinal as int, width as int);
    if remainder == width { lemma_mod_self_0(width as int); }
    else { lemma_small_mod(remainder as nat, width as nat); }
}

// The old block list and the new width use different coordinate systems.
spec fn window(starts: Seq<usize>, pos: usize, end: usize, ordinal: usize, width: usize,
    next: usize, was: bool, restart: bool) -> bool {
    &&& pos < next <= end
    &&& was == starts.contains(pos)
    &&& restart == boundary(width, ordinal as int)
    &&& next == end || starts.contains(next) || boundary(width, ordinal + (next - pos))
    &&& forall|q: usize| pos < q < next ==> !#[trigger] starts.contains(q) &&
        !boundary(width, ordinal + (q - pos))
}

fn select(starts: &[usize], entries: usize, pos: usize, end: usize, ordinal: usize,
    total: usize, width: usize, offset: usize, pairs: &mut Vec<u8>) -> (r: (usize, bool, bool))
    requires old_restarts::sorted(starts@, entries), pos < end <= entries,
        ordinal + (end - pos) <= total <= u32::MAX, offset <= u32::MAX,
    ensures window(starts@, pos, end, ordinal, width, r.0, r.1, r.2),
        if r.2 { records::record(old(pairs)@, final(pairs)@, offset, records::count(width, total, ordinal)) }
        else { final(pairs)@ == old(pairs)@ },
{
    let i = old_restarts::search(starts, entries, pos);
    let (cap, was) = old_restarts::clip(starts, i, pos, end, entries);
    let (n, restart) = records::run(pairs, width, total, ordinal, cap - pos, offset).unwrap();
    let next = pos + n;
    proof {
        if next < cap {
            assert(width > 0 && n == width - ordinal % width);
            distance(width, ordinal, n as int);
        }
        assert forall|q: usize| pos < q < next implies !#[trigger] starts@.contains(q) &&
            !boundary(width, ordinal + (q - pos)) by {
            if starts@.contains(q) {
                let j = choose|j: int| 0 <= j < starts.len() && starts@[j] == q;
                assert(!(pos < starts@[j] < cap));
            }
            if width > 0 { distance(width, ordinal, q - pos); }
        }
    }
    (next, was, restart)
}

// The entire source is encoded according to its own table. Do not assume
// the clipped subrange already satisfies the single-run contract.
pub(super) open spec fn source(bytes: Seq<u8>, rows: Seq<Entry>, marks: Seq<u32>, cut: usize,
    starts: Seq<usize>, empty: &[u8]) -> bool {
    &&& rows.len() == marks.len() <= usize::MAX
    &&& cut <= bytes.len() && empty.len() == 0
    &&& old_restarts::sorted(starts, rows.len() as usize)
    &&& forall|i: int| 0 <= i < rows.len() ==> #[trigger] field(bytes, rows, marks, cut, starts, empty, i)
}

pub(super) open spec fn field(bytes: Seq<u8>, rows: Seq<Entry>, marks: Seq<u32>, cut: usize,
    starts: Seq<usize>, empty: &[u8], i: int) -> bool {
    &&& marks[i] < stop(marks, cut as int, i) <= cut
    &&& rows[i].stage <= 3
    &&& encoded(bytes, marks[i] as int, stop(marks, cut as int, i), rows[i],
        previous(rows, i, empty), true, starts.contains(i as usize))
}

proof fn increasing(bytes: Seq<u8>, rows: Seq<Entry>, marks: Seq<u32>, cut: usize,
    starts: Seq<usize>, empty: &[u8], a: int, b: int)
    requires 0 <= a <= b < marks.len(), source(bytes, rows, marks, cut, starts, empty),
    ensures marks[a] <= marks[b],
    decreases b - a,
{
    if a < b {
        increasing(bytes, rows, marks, cut, starts, empty, a, b-1);
        assert(field(bytes, rows, marks, cut, starts, empty, b-1));
        assert(marks[b-1] < stop(marks, cut as int, b-1));
    }
}

proof fn slice(bytes: Seq<u8>, rows: Seq<Entry>, marks: Seq<u32>, cut: usize, starts: Seq<usize>,
    empty: &[u8], pos: usize, next: usize, was: bool)
    requires source(bytes, rows, marks, cut, starts, empty), pos < next <= rows.len(),
        was == starts.contains(pos), forall|q: usize| pos < q < next ==> !#[trigger] starts.contains(q),
    ensures stop(marks, cut as int, next - 1) <= cut,
        run(bytes, rows.subrange(pos as int, next as int), marks.subrange(pos as int, next as int),
        stop(marks, cut as int, next - 1), previous(rows, pos as int, empty), was),
{
    let part = rows.subrange(pos as int, next as int);
    let offsets = marks.subrange(pos as int, next as int);
    let to = stop(marks, cut as int, next - 1);
    let prior = previous(rows, pos as int, empty);
    assert(field(bytes, rows, marks, cut, starts, empty, next-1));
    assert(marks[next-1] < to <= cut);
    assert forall|i: int| 0 <= i < part.len() implies {
        let at = #[trigger] offsets[i];
        &&& offsets[0] <= at < stop(offsets, to, i) <= to
        &&& encoded(bytes, at as int, stop(offsets, to, i), part[i], previous(part, i, prior), true, i == 0 && was)
    } by {
        let j = pos + i;
        assert(field(bytes, rows, marks, cut, starts, empty, j));
        increasing(bytes, rows, marks, cut, starts, empty, pos as int, j);
        if j+1 < next { increasing(bytes, rows, marks, cut, starts, empty, j+1, next-1); }
        assert(stop(offsets, to, i) == stop(marks, cut as int, j));
        assert(previous(part, i, prior) == previous(rows, j, empty));
        assert(starts.contains(j as usize) == (i == 0 && was));
        assert(offsets[i] == marks[j]);
    }
}

#[verifier::opaque]
pub(super) open spec fn fields(out: Seq<u8>, rows: Seq<Entry>, actual: Seq<u32>, prev: &[u8], restart: bool) -> bool {
    run(out, rows, actual, out.len() as int, prev, restart)
}

pub(super) open spec fn chunk(rows: Seq<Entry>, prev: &[u8], ordinal: usize, total: usize, width: usize,
    before: Seq<u8>, out: Seq<u8>, data: Seq<u8>, pairs: Seq<u8>, actual: Seq<u32>) -> bool {
    &&& 0 < actual.len() == rows.len()
    &&& actual[0] == before.len() <= out.len() && out.take(before.len() as int) == before
    &&& fields(out, rows, actual, prev, boundary(width, ordinal as int))
    &&& forall|i: int| 0 < i < actual.len() ==> !#[trigger] boundary(width, ordinal + i)
    &&& if boundary(width, ordinal as int) {
        records::record(data, pairs, actual[0] as usize, records::count(width, total, ordinal))
    } else { pairs == data }
}

pub(super) fn check(bytes: &[u8], rows: &[Entry], marks: &[u32], cut: usize, starts: &[usize],
    empty: &[u8], pos: usize, end: usize, ordinal: usize, total: usize, width: usize,
    prev: &[u8], same: bool, origin: usize, out: &mut Vec<u8>, pairs: &mut Vec<u8>) -> (r: Option<(usize, Vec<u32>)>)
    requires source(bytes@, rows@, marks@, cut, starts@, empty), pos < end <= rows.len(),
        ordinal + (end - pos) <= total <= u32::MAX, origin <= old(out).len() <= origin + u32::MAX,
        same == (previous(rows@, pos as int, empty)@ == prev@),
    ensures old(out).len() <= final(out).len(), final(out)@.take(old(out).len() as int) == old(out)@,
        r is Some ==> {
            let (next, actual) = r->Some_0;
            &&& pos < next <= end
            &&& chunk(rows@.subrange(pos as int, next as int), prev, ordinal, total, width,
                old(out)@.skip(origin as int), final(out)@.skip(origin as int), old(pairs)@, final(pairs)@, actual@)
        },
        r is None ==> final(out).len() - origin + cut > u32::MAX,
{
    let offset = output::position(origin, out.len());
    let ghost before = pairs@;
    let (next, was, restart) = select(starts, rows.len(), pos, end, ordinal, total, width, offset, pairs);
    let prior = if pos == 0 { empty } else { rows[pos-1].path };
    let to = if next == rows.len() { cut } else { marks[next] as usize };
    let part = &rows[pos..next];
    let positions = &marks[pos..next];
    proof {
        slice(bytes@, rows@, marks@, cut, starts@, empty, pos, next, was);
        assert(to == stop(marks@, cut as int, next-1));
        assert(field(bytes@, rows@, marks@, cut, starts@, empty, pos as int));
        assert(part@[0] == rows@[pos as int]);
    }
    let Some(actual) = splice(origin, out, bytes, part, positions, to, pos, prior, prev, same, was, restart)
        else { return None };
    proof {
        assert forall|i: int| 0 < i < actual.len() implies !#[trigger] boundary(width, ordinal + i) by {
            assert(!starts@.contains((pos+i) as usize));
        }
        assert(actual@[0] == offset);
        if restart {
            assert(records::record(before, pairs@, actual@[0] as usize, records::count(width, total, ordinal)));
        } else { assert(pairs@ == before); }
        reveal(fields);
        let image = out@.skip(origin as int);
        assert(image.take(offset as int) =~= old(out)@.skip(origin as int));
        assert forall|i: int| 0 <= i < part.len() implies encoded(image, #[trigger] actual@[i] as int,
            stop(actual@, out.len() - origin, i), part@[i], previous(part@, i, prev), true,
            boundary(width, ordinal + i)) by {
            assert(starts@.contains((pos+i) as usize) == (i == 0 && was));
            assert(boundary(width, ordinal + i) == (i == 0 && restart));
        }
    }
    Some((next, actual))
}
}
