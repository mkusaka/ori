//! F105: specialize the production collection loop to interleaved plain validation.
use super::{components, find, scan, walk};
use super::plain_validation::{advance, empty, field, prefix, read, rejected, stopped, Stop};
use super::row_validation::{failure, Row};
use vstd::prelude::*;

verus! {

#[derive(Clone, Copy)]
struct Record<'a> {
    ordinal: u32,
    before: &'a [u8],
    after: &'a [u8],
    row: Row<'a>,
    sparse: bool,
    saved: usize,
    level: usize,
}

type Cursor<'a> = (u8, Row<'a>, &'a [u8]);

spec fn prior<'a>(p: Option<Record<'a>>, initial: Row<'a>) -> Row<'a> {
    match p { None => initial, Some(r) => r.row }
}

spec fn seen(p: Option<Record>) -> bool { p is Some && p->Some_0.sparse }

spec fn ready(p: Option<Record>, initial: Row) -> bool {
    match p {
        None => initial.path.len() == 0,
        Some(r) => walk(r.row.path@, 0, 0, 0) == Ok((r.saved, r.level)),
    }
}

spec fn accepted(width: u8, initial: Row, i: int, p: Option<Record>, r: Record) -> bool {
    &&& r.ordinal == i
    &&& field(r.before@, width, r.row, r.after@)
    &&& failure(prior(p, initial), r.row, seen(p)) is None
    &&& r.sparse == (seen(p) || r.row.mode == 0o040000)
    &&& ready(Some(r), initial)
}

// collect requires a total callback even for impossible predecessor states.
// Rechecking the cached pair is harness-only. The chain rules out this exit.
fn next<'a>(i: u32, p: Option<Record<'a>>, cursor: &mut Cursor<'a>)
    -> (ret: Result<Record<'a>, Option<(u32, Stop)>>)
    ensures final(cursor).0 == old(cursor).0, final(cursor).1 == old(cursor).1,
        ready(p, old(cursor).1) ==> match ret {
            Ok(r) => r.before == old(cursor).2 && r.after == final(cursor).2 &&
                accepted(old(cursor).0, old(cursor).1, i as int, p, r),
            Err(e) => e is Some && (e->Some_0).0 == i && rejected(old(cursor).2@, old(cursor).0,
                prior(p, old(cursor).1), seen(p), final(cursor).2@, (e->Some_0).1),
        },
{
    let (prev, saved, level, sparse) = match p {
        None => {
            if !cursor.1.path.is_empty() { return Err(None); }
            (cursor.1, 0usize, 0usize, false)
        },
        Some(r) => {
            let _ = r.row.path.len();
            let Ok((end, depth)) = components::scan(r.row.path, 0, 0, find) else { return Err(None); };
            if end != r.saved || depth != r.level { return Err(None); }
            (r.row, r.saved, r.level, r.sparse)
        },
    };
    let before = cursor.2;
    match read(&mut cursor.2, cursor.0, prev, saved, level, sparse) {
        Err(e) => Err(Some((i, e))),
        Ok((row, saved, level, sparse)) => {
            Ok(Record { ordinal: i, before, after: cursor.2, row, sparse, saved, level })
        },
    }
}

spec fn predecessor<'a>(rows: Seq<Record<'a>>, i: int) -> Option<Record<'a>> {
    if i == 0 { None } else { Some(rows[i-1]) }
}

spec fn linked(initial: Cursor, rows: Seq<Record>, i: int) -> bool {
    let p = predecessor(rows, i);
    let row = rows[i];
    &&& accepted(initial.0, initial.1, i, p, row)
    &&& row.before == if i == 0 { initial.2 } else { rows[i-1].after }
}

spec fn collected(initial: Cursor, rows: Seq<Record>, current: Cursor) -> bool {
    let p = scan::last(rows);
    &&& current.0 == initial.0 && current.1 == initial.1
    &&& current.2 == if rows.len() == 0 { initial.2 } else { rows.last().after }
    &&& ready(p, initial.1)
    &&& prefix(initial.2@, initial.0, rows.len() as int, current.2@, prior(p, initial.1), seen(p))
    &&& forall|j: int| 0 <= j < rows.len() ==> #[trigger] linked(initial, rows, j)
}

proof fn trace<'a>(initial: Cursor<'a>, rows: Seq<Record<'a>>, current: Cursor<'a>)
    requires initial.1.path.len() == 0, rows.len() <= u32::MAX,
        scan::chain(next, rows, initial, current),
    ensures collected(initial, rows, current),
    decreases rows.len(),
{
    reveal_with_fuel(scan::chain, 2);
    if rows.len() == 0 {
        empty(initial.2@, initial.0, initial.1);
        return;
    }
    let earlier = rows.drop_last();
    let r = rows.last();
    let before = choose|c| scan::chain(next, earlier, initial, c) &&
        #[trigger] scan::permits(next, earlier, c, current, Ok(r));
    trace(initial, earlier, before);
    reveal(scan::permits);
    let p = scan::last(earlier);
    assert(ready(p, before.1));
    assert(accepted(initial.0, initial.1, earlier.len() as int, p, r));
    advance(initial.2@, initial.0, earlier.len() as int, before.2@, prior(p, initial.1),
        seen(p), current.2@, r.row, r.sparse);
    assert forall|j: int| 0 <= j < rows.len() implies #[trigger] linked(initial, rows, j) by {
        if j > 0 { assert(earlier[j-1] == rows[j-1]); }
        if j < earlier.len() {
            assert(earlier[j] == rows[j]);
            assert(linked(initial, earlier, j));
        } else {
            assert(predecessor(rows, j) == p);
        }
    }
}

fn check<'a>(input: &'a [u8], width: u8, count: usize, seed: Row<'a>, j: usize)
    requires input.len() <= u32::MAX, seed.path.len() == 0,
{
    let Some(total) = scan::admit(input.len(), width as usize, count) else {
        assert(count * (42 + width) > input.len());
        return;
    };
    let initial = (width, seed, input);
    let mut cursor = initial;
    let mut rows = Vec::new();
    let result = scan::collect(total, &mut rows, &mut cursor, next);
    proof {
        let n = rows@.len() as int;
        match &result {
            Ok(()) => {
                trace(initial, rows@, cursor);
                assert(n == count);
                assert(n == 0 ==> cursor.2 == input);
                assert(n > 0 ==> cursor.2 == rows@.last().after);
            },
            Err(error) => {
                let e = *error;
                let before = choose|c| scan::chain(next, rows@, initial, c) &&
                    #[trigger] scan::permits(next, rows@, c, cursor, Err(e));
                trace(initial, rows@, before);
                reveal(scan::permits);
                let p = scan::last(rows@);
                assert(ready(p, before.1));
                assert(e is Some && (e->Some_0).0 == n < count);
                let cause = (e->Some_0).1;
                assert(rejected(before.2@, width, prior(p, seed), seen(p), cursor.2@, cause));
                assert(stopped(input@, width, n, cursor.2@, cause));
                assert(n == 0 ==> before.2 == input);
                assert(n > 0 ==> before.2 == rows@.last().after);
            },
        }
    }
    if j < rows.len() {
        assert(linked(initial, rows@, j as int));
        let r = rows[j];
        assert(r.ordinal == j);
        assert(field(r.before@, width, r.row, r.after@));
        if j > 0 {
            let prev = rows[j-1];
            assert(prev.after == r.before);
            assert(failure(prev.row, r.row, prev.sparse) is None);
        }
    }
}
}
