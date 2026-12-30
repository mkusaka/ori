//! F44/F125: match accepted IEOT records to observed row positions.
use super::table;
use vstd::prelude::*;

verus! {
proof fn retained<F: Fn(usize, usize) -> bool>(data: Seq<u8>, entries: usize, check: F,
    pos: usize, before: Seq<usize>, rows: Seq<usize>)
    requires table::parse(data, entries, check, pos, before) == Some(rows),
    ensures before.len() <= rows.len(), rows.take(before.len() as int) == before,
        before.len() == rows.len() ==> pos == entries,
    decreases data.len(),
{
    reveal_with_fuel(table::parse, 2);
    if data.len() > 0 {
        let next = (pos + table::be(data, 4)) as usize;
        retained(data.skip(8), entries, check, next, before.push(pos), rows);
    }
    assert(rows.take(before.len() as int) =~= before);
}

// Look up any accepted record by its ordinal, not by the parser's cursor.
proof fn record<F: Fn(usize, usize) -> bool>(data: Seq<u8>, entries: usize, check: F,
    pos: usize, before: Seq<usize>, rows: Seq<usize>, i: int)
    requires table::parse(data, entries, check, pos, before) == Some(rows),
        before.len() <= i < rows.len(),
    ensures ({
        let at = 8 * (i - before.len());
        let end = if i+1 == rows.len() { entries } else { rows[i+1] };
        &&& at + 8 <= data.len()
        &&& check.ensures((rows[i], table::be(data, at) as usize), true)
        &&& rows[i] + table::be(data, at + 4) == end
        &&& i == before.len() ==> rows[i] == pos
    }),
    decreases data.len(),
{
    reveal_with_fuel(table::parse, 2);
    let next = (pos + table::be(data, 4)) as usize;
    let rest = data.skip(8);
    let prefix = before.push(pos);
    if i > before.len() {
        record(rest, entries, check, next, prefix, rows, i);
        let at = 8 * (i - before.len());
        assert(table::be(rest, at - 8) == table::be(data, at));
        assert(table::be(rest, at - 4) == table::be(data, at + 4));
    } else {
        retained(rest, entries, check, next, prefix, rows);
        assert(rows.take(i+1)[i] == pos);
        if i+1 < rows.len() {
            record(rest, entries, check, next, prefix, rows, i+1);
        }
    }
}

pub(super) open spec fn aligned(data: Seq<u8>, offsets: Seq<usize>, starts: Seq<usize>) -> bool {
    &&& starts.len() > 0 && starts[0] == 0
    &&& table::ordered(starts, offsets.len() as usize)
    &&& data.len() == 4 + 8 * starts.len()
    &&& forall|i: int| 0 <= i < starts.len() ==> {
        let p = #[trigger] starts[i];
        let end = if i + 1 == starts.len() { offsets.len() as int } else { starts[i+1] as int };
        &&& offsets[p as int] == table::be(data, 4 + 8*i)
        &&& p + table::be(data, 8 + 8*i) == end
    }
}

proof fn accepted<F: Fn(usize, usize) -> bool>(input: Seq<u8>, offsets: Seq<usize>, check: F, rows: Seq<usize>)
    requires offsets.len() <= usize::MAX, table::table(input, offsets.len() as usize, check) == Some(rows),
        table::ordered(rows, offsets.len() as usize), rows.len() > 0, input.len() == 4 + 8 * rows.len(),
        forall|i: usize, off: usize| i < offsets.len() && #[trigger] check.ensures((i, off), true) ==>
            offsets[i as int] == off,
    ensures aligned(input, offsets, rows),
{
    assert(rows[0] == 0);
    assert forall|i: int| 0 <= i < rows.len() implies {
        let p = #[trigger] rows[i];
        let end = if i + 1 == rows.len() { offsets.len() as int } else { rows[i+1] as int };
        &&& offsets[p as int] == table::be(input, 4 + 8*i)
        &&& p + table::be(input, 8 + 8*i) == end
    } by {
        record(input.skip(4), offsets.len() as usize, check, 0, Seq::empty(), rows, i);
        assert(table::be(input.skip(4), 8*i) == table::be(input, 4 + 8*i));
    }
}

pub(super) fn checked(input: &[u8], offsets: &[usize]) -> (answer: Option<Vec<usize>>)
    ensures answer is Some ==> aligned(input@, offsets@, answer->Some_0@),
{
    let check = |i: usize, off: usize| -> (r: bool)
        requires i < offsets.len(),
        ensures r == (offsets@[i as int] == off),
        { offsets[i] == off };
    let starts = table::read(input, offsets.len(), check);
    if let Some(ref rows) = starts {
        proof { accepted(input@, offsets@, check, rows@); }
    }
    starts
}
}
