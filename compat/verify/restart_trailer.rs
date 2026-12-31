//! F136–138: relate a full record walk to the seek cursor's cheaper trailer check.
use super::block::{advance, count, frame, framed, take, valid, validate, word};
use vstd::prelude::*;

verus! {

// Positions relative to the records slice, paired with decoded prefix lengths.
pub(super) type Row = (usize, usize);

pub(super) open spec fn trace(records: Seq<u8>, rows: Seq<Row>, base: usize) -> bool {
    forall|i: int| 0 <= i < rows.len() ==> {
        let (pos, prefix) = #[trigger] rows[i];
        &&& pos < records.len() && base + pos <= usize::MAX
        &&& i > 0 ==> rows[i-1].0 < pos
        &&& (prefix == 0) == (records[pos as int] == 0)
    }
}

// Every three-byte word must match a distinct zero-prefix record, in order.
pub(super) open spec fn aligned(rows: Seq<Row>, offsets: Seq<u8>, base: usize) -> bool
    decreases rows.len(),
{
    if offsets.len() == 0 { true }
    else if rows.len() == 0 || offsets.len() < 3 { false }
    else if base + rows[0].0 == word(offsets) {
        rows[0].1 == 0 && aligned(rows.skip(1), offsets.skip(3), base)
    } else { aligned(rows.skip(1), offsets, base) }
}

spec fn pending(offsets: Seq<u8>, next: Option<usize>, tail: Seq<u8>) -> bool {
    if offsets.len() == 0 { next is None && tail.len() == 0 }
    else { offsets.len() >= 3 && next is Some && next->Some_0 == word(offsets) && tail == offsets.skip(3) }
}

fn walk(rows: &[Row], next: Option<usize>, tail: &[u8], base: usize,
    Ghost(records): Ghost<Seq<u8>>, Ghost(offsets): Ghost<Seq<u8>>, Ghost(prev): Ghost<Option<usize>>)
    -> (ok: bool)
    requires trace(records, rows@, base), pending(offsets, next, tail@), offsets.len() % 3 == 0,
        prev is Some && rows.len() > 0 ==> prev->Some_0 < rows@[0].0,
        prev is None ==> next == Some(base),
    ensures ok == aligned(rows@, offsets, base), ok ==> valid(records, offsets, base, prev),
    decreases rows.len(),
{
    if rows.is_empty() { return next.is_none(); }
    let (pos, prefix) = rows[0];
    let offset = base + pos;
    let Some((after, rest)) = advance(next, tail, offset, prefix) else { return false };
    let later = &rows[1..];
    proof {
        assert(later@ =~= rows@.skip(1));
        assert forall|i: int| 0 <= i < later.len() implies {
            let (p, n) = #[trigger] later@[i];
            &&& p < records.len() && base + p <= usize::MAX
            &&& i > 0 ==> later@[i-1].0 < p
            &&& (n == 0) == (records[p as int] == 0)
        } by {
            assert(later@[i] == rows@[i+1]);
            if i > 0 { assert(later@[i-1] == rows@[i]); }
        }
        if later.len() > 0 { assert(later@[0] == rows@[1]); }
    }
    if next == Some(offset) {
        walk(later, after, rest, base, Ghost(records), Ghost(offsets.skip(3)), Ghost(Some(pos)))
    } else {
        walk(later, after, rest, base, Ghost(records), Ghost(offsets), Ghost(prev))
    }
}

// Find the record for an arbitrary trailer ordinal, not just the first two.
pub(super) fn locate(rows: &[Row], offsets: &[u8], base: usize, q: usize) -> (i: usize)
    requires aligned(rows@, offsets@, base), 3*q + 3 <= offsets.len(),
    ensures i < rows.len(), rows@[i as int].1 == 0,
        base + rows@[i as int].0 == word(offsets@.skip(3*q)),
    decreases rows.len(),
{
    let (offset, tail) = take(offsets).unwrap();
    let later = &rows[1..];
    if offset.checked_sub(base) == Some(rows[0].0) {
        if q == 0 {
            assert(offsets@.skip(0) =~= offsets@);
            return 0;
        }
        let j = locate(later, tail, base, q-1);
        assert(tail@.skip(3*(q-1)) =~= offsets@.skip(3*q));
        j + 1
    } else {
        locate(later, offsets, base, q) + 1
    }
}

pub(super) fn verify(records: &[u8], offsets: &[u8], rows: &[Row], base: usize) -> (ok: bool)
    requires trace(records@, rows@, base), offsets.len() >= 3, offsets.len() % 3 == 0,
    ensures ok == (word(offsets@) == base && aligned(rows@, offsets@, base)),
        ok ==> valid(records@, offsets@, base, None),
{
    let loaded = validate(records, offsets, base);
    let (first, tail) = take(offsets).unwrap();
    if first != base { return false; }
    let full = walk(rows, Some(first), tail, base, Ghost(records@), Ghost(offsets@), Ghost(None));
    assert(full ==> loaded is Some);
    full
}

fn check(payload: &[u8], rows: &[Row], base: usize, q: usize, key: &mut Vec<u8>, suffix: &[u8])
    -> (accepted: bool)
    requires framed(payload@) ==> trace(payload@.take(payload.len()-2-3*count(payload@)), rows@, base),
    ensures accepted == (framed(payload@) && {
        let offsets = payload@.subrange(payload.len()-2-3*count(payload@), payload.len()-2);
        word(offsets) == base && aligned(rows@, offsets, base)
    }),
        accepted && q < count(payload@) && suffix.len() <= 65536 ==> final(key)@ == suffix@,
        !accepted || q >= count(payload@) || suffix.len() > 65536 ==> final(key)@ == old(key)@,
{
    let Some((records, offsets)) = frame(payload) else { return false };
    let full = verify(records, offsets, rows, base);
    if full && q < offsets.len() / 3 {
        let i = locate(rows, offsets, base, q);
        let rebuilt = super::block::rebuild(key, rows[i].1, suffix);
        assert(rebuilt == (suffix.len() <= 65536));
        if rebuilt { assert(key@ =~= suffix@); }
    }
    full
}
}
