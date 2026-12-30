//! F76: sequential index decoding, predecessor selection and cursor handoff.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/layout/scan.rs"]
mod scan;
use vstd::prelude::*;
verus! {
// Each token stands for a decoded row. None is a row that fails after consuming input.
type Row = (u32, u32);

fn read(i: u32, previous: Option<Row>, data: &mut &[Option<u32>]) -> (ret: Result<Row, u32>)
    ensures
        (*final(data))@ == (*old(data))@.skip(if (*old(data))@.len() == 0 { 0 } else { 1 }),
        ret is Ok <==> (if i == 0 { previous is None } else {
            previous is Some && previous->Some_0.0 + 1 == i
        }) && (*old(data))@.len() > 0 && (*old(data))@[0] is Some,
        ret is Ok ==> ret->Ok_0 == (i, (*old(data))@[0]->Some_0),
        ret is Err ==> ret->Err_0 == i,
{
    let Some((token, tail)) = data.split_first() else { return Err(i) };
    *data = tail;
    match previous {
        None => if i != 0 { return Err(i); },
        Some((j, _)) => if i == 0 || j != i - 1 { return Err(i); },
    }
    match token { Some(value) => Ok((i, *value)), None => Err(i) }
}

spec fn valid(input: Seq<Option<u32>>, rows: Seq<Row>) -> bool {
    &&& rows.len() <= input.len()
    &&& forall|j: int| 0 <= j < rows.len() ==> #[trigger] rows[j].0 == j && input[j] == Some(rows[j].1)
}

proof fn prefix(rows: Seq<Row>, input: &[Option<u32>], current: &[Option<u32>])
    requires scan::chain(read, rows, input, current), rows.len() <= u32::MAX,
    ensures valid(input@, rows), current@ == input@.skip(rows.len() as int),
    decreases rows.len(),
{
    reveal_with_fuel(scan::chain, 2);
    reveal(scan::permits);
    if rows.len() == 0 {
        assert(input@.skip(0) =~= input@);
    } else {
        let prev = rows.drop_last();
        let prior = choose|s| scan::chain(read, prev, input, s) &&
            #[trigger] scan::permits(read, prev, s, current, Ok(rows.last()));
        prefix(prev, input, prior);
        assert(prior@.len() > 0);
        assert(current@ =~= input@.skip(rows.len() as int));
        assert forall|j: int| 0 <= j < rows.len() implies #[trigger] rows[j].0 == j && input@[j] == Some(rows[j].1) by {
            if j < prev.len() { assert(prev[j] == rows[j]); }
            else { assert(prior@[0] == input@[j]); }
        }
    }
}

fn check(input: &[Option<u32>], count: u32) {
    let mut data = input;
    let mut rows = Vec::new();
    let result = scan::collect(count, &mut rows, &mut data, read);
    proof {
        let n = rows@.len();
        if result is Ok {
            prefix(rows@, input, data);
            assert(n == count && data@ == input@.skip(count as int));
        } else {
            let prior = choose|s| scan::chain(read, rows@, input, s) &&
                #[trigger] scan::permits(read, rows@, s, data, Err(result->Err_0));
            prefix(rows@, input, prior);
            reveal(scan::permits);
            if n > 0 { assert(rows@[n - 1].0 == n - 1); }
            assert(result->Err_0 == n < count);
            assert(n == input@.len() || input@[n as int] is None);
            assert(data@ =~= input@.skip(if n == input@.len() { n as int } else { n as int + 1 }));
        }
        assert(valid(input@, rows@));
    }
}
}
