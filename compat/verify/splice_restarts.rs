//! F122: recover the generated restart ordinals from an IEOT payload.
use super::{block, records, splice_records::{chain, complete}, table};
use vstd::arithmetic::div_mod::{lemma_add_mod_noop_right, lemma_small_mod};
use vstd::prelude::*;

verus! {

pub(super) closed spec fn exact(starts: Seq<usize>, width: usize, end: int) -> bool {
    forall|q: usize| #[trigger] starts.contains(q) == (q < end && q % width == 0)
}

pub(super) closed spec fn agrees(written: Seq<u32>, observed: Seq<u32>, width: usize, end: int) -> bool {
    forall|q: usize| q < end && q % width == 0 ==>
        #[trigger] written[q as int] == observed[q as int]
}

proof fn interior(first: usize, q: usize, width: usize)
    requires width > 0, first % width == 0, first < q < first + width,
    ensures q % width != 0,
{
    let delta = q - first;
    lemma_add_mod_noop_right(delta, first as int, width as int);
    lemma_small_mod(delta as nat, width as nat);
}

proof fn extend(starts: Seq<usize>, offsets: Seq<u32>, observed: Seq<u32>, width: usize,
    first: usize, end: usize)
    requires width > 0, first % width == 0, first < end <= first + width,
        end <= offsets.len() == observed.len(), exact(starts, width, first as int),
    ensures exact(starts.push(first), width, end as int),
        agrees(offsets, observed, width, end as int) == (agrees(offsets, observed, width, first as int)
            && offsets[first as int] == observed[first as int]),
{
    let after = starts.push(first);
    assert forall|q: usize| #[trigger] after.contains(q) == (q < end && q % width == 0) by {
        if after.contains(q) {
            let j = choose|j: int| 0 <= j < after.len() && after[j] == q;
            if j < starts.len() { assert(starts[j] == q); }
            else { assert(q == first); }
        }
        if starts.contains(q) {
            let j = choose|j: int| 0 <= j < starts.len() && starts[j] == q;
            assert(after[j] == q);
        }
        assert(after[starts.len() as int] == first);
        assert(after.contains(q) == (starts.contains(q) || q == first));
        if first < q < end { interior(first, q, width); }
    }
    if agrees(offsets, observed, width, first as int) && offsets[first as int] == observed[first as int] {
        assert forall|q: usize| q < end && q % width == 0 implies
            #[trigger] offsets[q as int] == observed[q as int] by {
            if first < q { interior(first, q, width); }
        }
    }
}

#[verifier::prophetic]
spec fn checks<F: Fn(usize, usize) -> bool>(f: F, observed: Seq<u32>) -> bool {
    forall|i: usize, off: usize| i < observed.len() ==>
        (#[trigger] f.ensures((i, off), true) <==> observed[i as int] == off)
}

// The writer appends the last pair, whereas the reader consumes the
// first. Carry an arbitrary unread suffix through the induction.
proof fn replay<F: Fn(usize, usize) -> bool>(f: F, offsets: Seq<u32>, observed: Seq<u32>,
    width: usize, data: Seq<u8>, end: usize, tail: Seq<u8>) -> (starts: Seq<usize>)
    requires width > 0, end <= offsets.len() == observed.len() <= u32::MAX,
        checks(f, observed), chain(offsets, width, data, end as int),
    ensures data.len() == 8 * starts.len(), exact(starts, width, end as int),
        table::parse(data + tail, offsets.len() as usize, f, 0, Seq::empty()) ==
            if agrees(offsets, observed, width, end as int) {
                table::parse(tail, offsets.len() as usize, f, end, starts)
            } else { None },
    decreases data.len(),
{
    reveal_with_fuel(chain, 2);
    if end == 0 {
        assert(data + tail =~= tail);
        return Seq::empty();
    }
    let count = offsets.len() as usize;
    let prior = data.take(data.len() - 8);
    let first = choose|i: usize| i < offsets.len() && i % width == 0 &&
        end == i + records::count(width, count, i) &&
        records::record(prior, data, #[trigger] offsets[i as int] as usize, records::count(width, count, i)) &&
        chain(offsets, width, prior, i as int);
    let rest = data.skip(data.len() - 8) + tail;
    assert(data + tail =~= prior + rest);
    let prefix = replay(f, offsets, observed, width, prior, first, rest);
    extend(prefix, offsets, observed, width, first, end);
    assert(table::be(rest, 0) == offsets[first as int]);
    assert(table::be(rest, 4) == end - first);
    assert(rest.skip(8) =~= tail);
    assert(f.ensures((first, offsets[first as int] as usize), true) ==
        (observed[first as int] == offsets[first as int]));
    reveal_with_fuel(table::parse, 2);
    prefix.push(first)
}

pub(super) open spec fn recovered(offsets: Seq<u32>, observed: Seq<u32>, requested: usize,
    answer: Option<Vec<usize>>) -> bool {
    let blocks = if requested < offsets.len() { requested as int } else { offsets.len() as int };
    let width = ((offsets.len() - 1) / blocks + 1) as usize;
    &&& answer is Some <==> agrees(offsets, observed, width, offsets.len() as int)
    &&& answer is Some ==> exact(answer->Some_0@, width, offsets.len() as int) &&
        table::ordered(answer->Some_0@, offsets.len() as usize)
    &&& offsets == observed ==> answer is Some
}

// Use independent layout positions: only the restart positions are
// compared. No strict ordering assumption is needed for this lookup.
pub(super) fn read(payload: &[u8], offsets: &[u32], observed: &[u32], requested: usize)
    -> (answer: Option<Vec<usize>>)
    requires offsets.len() == observed.len() <= u32::MAX, offsets.len() > 1, requested > 1,
        payload.len() > 4, table::be(payload@, 0) == 1,
        complete(offsets@, requested, payload@.skip(4)),
    ensures recovered(offsets@, observed@, requested, answer),
{
    let count = offsets.len();
    let width = block::width(count, requested);
    let check = |i: usize, off: usize| -> (r: bool)
        requires i < observed.len(),
        ensures r == (observed@[i as int] == off),
    { observed[i] as usize == off };
    let result = table::read(payload, count, check);
    proof {
        assert(checks(check, observed@));
        let data = payload@.skip(4);
        let starts = replay(check, offsets@, observed@, width, data, count, Seq::empty());
        assert(data + Seq::empty() =~= data);
        assert((payload.len() - 4) % 8 == 0);
        reveal_with_fuel(table::parse, 2);
        assert(table::parse(Seq::empty(), count, check, count, starts) == Some(starts));
        if agrees(offsets@, observed@, width, count as int) {
            assert(result is Some && result->Some_0@ == starts);
        } else { assert(result is None); }
    }
    result
}
}
