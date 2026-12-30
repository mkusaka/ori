//! F44: index entry offset table admission.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/offsets/table.rs"]
mod table;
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

fn checked(input: &[u8], offsets: &[usize]) {
    let check = |i: usize, off: usize| -> (r: bool)
        requires i < offsets.len(),
        ensures r == (offsets@[i as int] == off),
        { offsets[i] == off };
    let starts = table::read(input, offsets.len(), check);
    if let Some(rows) = starts {
        assert(rows@[0] == 0);
        assert forall|i: int| 0 <= i < rows@.len() implies {
            let p = #[trigger] rows@[i];
            let end = if i + 1 == rows@.len() { offsets.len() } else { rows@[i+1] };
            &&& offsets@[p as int] == table::be(input@, 4 + 8*i)
            &&& p + table::be(input@, 8 + 8*i) == end
        } by {
            record(input@.skip(4), offsets.len(), check, 0, Seq::empty(), rows@, i);
        }
    }
}
}
