//! F69: split row emission, previous name and delta counters.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/bitmap/slot.rs"]
mod slot;
#[path = "../../crates/fori/index/src/split/merge.rs"]
mod merge;
#[path = "../../crates/fori/index/src/split/tally.rs"]
mod tally;
#[path = "../../crates/fori/index/src/split/walk.rs"]
mod walk;
#[path = "../../crates/fori/index/src/split/record.rs"]
mod record;
#[path = "../../crates/fori/index/src/split/emit.rs"]
mod emit;
#[path = "../../crates/fori/index/src/varint.rs"]
mod varint;
#[path = "../../crates/fori/index/src/compress.rs"]
mod compress;
use vstd::prelude::*;
use record::Row;
use emit::State;

verus! {
spec fn target(row: Row<&[u8]>, previous: Seq<u8>, named: bool,
    entry: &[u8], path: Seq<u8>, prior: Seq<u8>) -> bool {
    match row {
        Row::Skip => false,
        Row::Add(e) => named && entry == e && path == e@ && prior == previous,
        Row::Replace(e) => !named && entry == e && path.len() == 0 && prior.len() == 0,
    }
}

// Check the actual v4 name bytes on either stream. An anonymous update
// has a zero strip and an empty terminated suffix, even after an addition.
fn name_bytes(named: bool, entry: &[u8], path: &[u8], previous: &[u8])
    requires named ==> path@ == entry@,
        !named ==> path.len() == 0 && previous.len() == 0,
{
    let mut out = Vec::new();
    let ok = compress::write(&mut out, previous, path, false);
    assert(ok is Some);
    proof {
        let n = choose|n: int| #[trigger] compress::shared(previous@, path@, false, n) &&
            out@ == (Seq::<u8>::empty() + varint::encoded(previous@.len() - n, 0) + path@.skip(n)).push(0);
        if named {
            assert(previous@.take(n) + path@.skip(n) =~= entry@);
            assert(out@ =~= (varint::encoded(previous@.len() - n, 0) + entry@.skip(n)).push(0));
        } else {
            assert(n == 0);
            assert(varint::encoded(0, 0) =~= seq![0u8]);
            assert(out@ =~= seq![0u8, 0u8]);
        }
    }
}

fn step<'a>(s: State<'a>, row: Row<&'a [u8]>, error: Option<u8>) -> (r: Result<Option<State<'a>>, u8>)
    requires s.added <= s.count,
    ensures row is Skip ==> r == Ok(Some(s)),
        !(row is Skip) && error is Some ==> r == Err(error->Some_0),
        !(row is Skip) && error is None ==> r is Ok && (r->Ok_0 is Some <==> s.count < u32::MAX),
        r matches Ok(Some(t)) ==> {
            &&& t.count == s.count + if row is Skip { 0int } else { 1int }
            &&& t.added == s.added + if row is Add { 1int } else { 0int }
            &&& t.previous == match row { Row::Add(e) => e, _ => s.previous }
        },
{
    let ghost previous = s.previous@;
    let ghost event = row;
    let name = |entry: &'a [u8]| -> (path: &'a [u8])
        requires event == Row::Add(entry),
        ensures path == entry,
    { entry };
    let write = |named: bool, entry: &'a [u8], path: &'a [u8], prior: &'a [u8]| -> (res: Result<(), u8>)
        requires target(event, previous, named, entry, path@, prior@),
        ensures res == match error { Some(e) => Err(e), None => Ok(()) },
    {
        name_bytes(named, entry, path, prior);
        match error { Some(e) => Err(e), None => Ok(()) }
    };
    emit::push(s, row, name, write)
}

spec fn entries(rows: Seq<Row<&[u8]>>, end: int, named: bool) -> int
    decreases end,
{
    if end <= 0 { 0 } else {
        entries(rows, end - 1, named) + match rows[end - 1] {
            Row::Skip => 0int, Row::Add(_) => 1int, Row::Replace(_) => if named { 0int } else { 1int },
        }
    }
}

spec fn last(rows: Seq<Row<&[u8]>>, end: int) -> Seq<u8>
    decreases end,
{
    if end <= 0 { Seq::empty() } else {
        match rows[end - 1] { Row::Add(e) => e@, _ => last(rows, end - 1) }
    }
}

// Project any interleaving, not just a replacement prefix followed by additions.
fn sequence<'a>(rows: &[Row<&'a [u8]>]) -> (r: State<'a>)
    requires rows.len() <= u32::MAX,
    ensures r.count == entries(rows@, rows.len() as int, false),
        r.added == entries(rows@, rows.len() as int, true),
        r.previous@ == last(rows@, rows.len() as int),
{
    let mut state = emit::start();
    assert(state.previous@ =~= Seq::<u8>::empty());
    let mut i = 0usize;
    while i < rows.len()
        invariant i <= rows.len() <= u32::MAX,
            state.added <= state.count <= i,
            state.count == entries(rows@, i as int, false),
            state.added == entries(rows@, i as int, true),
            state.previous@ == last(rows@, i as int),
        decreases rows.len() - i,
    {
        let row = match &rows[i] {
            Row::Skip => Row::Skip,
            Row::Add(e) => Row::Add(*e),
            Row::Replace(e) => Row::Replace(*e),
        };
        assert(row == rows@[i as int]);
        state = step(state, row, None).unwrap().unwrap();
        i += 1;
    }
    state
}
}
