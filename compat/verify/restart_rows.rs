//! F127: a v4 row and its IEOT record must describe the same boundary.
use super::{block, compressed, expanded_rows::{Entry, advance, clean, encoded, previous},
    output, records, row, stat_words, varint};
use vstd::prelude::*;

verus! {

pub(super) open spec fn starts(width: usize, i: int) -> bool {
    width > 0 && i % (width as int) == 0
}

pub(super) open spec fn prior(data: Seq<u8>, width: usize, i: int) -> Seq<u8> {
    if starts(width, i) { data.take(data.len() - 8) } else { data }
}

// Keep offsets relative to the start of the appended index, but slice
// the caller's original buffer at absolute coordinates.
#[verifier::opaque]
pub(super) open spec fn history(rows: Seq<Entry>, empty: &[u8], width: usize, base: usize,
    bytes: Seq<u8>, end: int, marks: Seq<u32>, data: Seq<u8>) -> bool
    decreases marks.len(),
{
    if marks.len() == 0 { end == base + 12 && data.len() == 0 }
    else {
        let i = marks.len() - 1;
        let start = base + marks[i];
        let before = prior(data, width, i);
        &&& marks.len() <= rows.len()
        &&& encoded(bytes, start, end, rows[i], previous(rows, i, empty), true, starts(width, i))
        &&& starts(width, i) ==> records::record(before, data, marks[i] as usize,
            records::count(width, rows.len() as usize, i as usize))
        &&& history(rows, empty, width, base, bytes, start, marks.drop_last(), before)
    }
}

pub(super) proof fn preserve(rows: Seq<Entry>, empty: &[u8], width: usize, base: usize,
    bytes: Seq<u8>, end: int, marks: Seq<u32>, data: Seq<u8>, longer: Seq<u8>)
    requires history(rows, empty, width, base, bytes, end, marks, data),
        bytes.len() <= longer.len(), longer.take(bytes.len() as int) == bytes,
    ensures history(rows, empty, width, base, longer, end, marks, data),
    decreases marks.len(),
{
    reveal_with_fuel(history, 2);
    if marks.len() > 0 {
        let i = marks.len() - 1;
        let start = base + marks[i];
        let name = start + row::width(rows[i].id@, rows[i].flags);
        assert(longer.subrange(start, name) =~= bytes.subrange(start, name));
        assert(longer.subrange(name, end) =~= bytes.subrange(name, end));
        preserve(rows, empty, width, base, bytes, start, marks.drop_last(), prior(data, width, i), longer);
    }
}

proof fn append(rows: Seq<Entry>, empty: &[u8], width: usize, base: usize,
    bytes: Seq<u8>, marks: Seq<u32>, data: Seq<u8>, longer: Seq<u8>, pairs: Seq<u8>)
    requires history(rows, empty, width, base, bytes, bytes.len() as int, marks, data),
        marks.len() < rows.len() <= u32::MAX, base <= bytes.len() <= base + u32::MAX,
        bytes.len() <= longer.len(), longer.take(bytes.len() as int) == bytes,
        encoded(longer, bytes.len() as int, longer.len() as int, rows[marks.len() as int],
            previous(rows, marks.len() as int, empty), true, starts(width, marks.len() as int)),
        if starts(width, marks.len() as int) {
            records::record(data, pairs, (bytes.len() - base) as usize,
                records::count(width, rows.len() as usize, marks.len() as usize))
        } else { pairs == data },
    ensures history(rows, empty, width, base, longer, longer.len() as int,
        marks.push((bytes.len() - base) as u32), pairs),
{
    preserve(rows, empty, width, base, bytes, bytes.len() as int, marks, data, longer);
    let next = marks.push((bytes.len() - base) as u32);
    assert(next.drop_last() =~= marks);
    assert(prior(pairs, width, marks.len() as int) == data);
    reveal_with_fuel(history, 2);
}

// The decoder gets no executable offset table. It consumes the preceding
// rows first, then compares its cursor with the recorded position.
pub(super) fn replay<'a>(disk: &'a [u8], rows: &[Entry], n: usize, empty: &[u8], base: usize, width: usize,
    Ghost(end): Ghost<int>, Ghost(marks): Ghost<Seq<u32>>, Ghost(data): Ghost<Seq<u8>>,
    positions: &mut Vec<u32>, decode: impl Fn([u8; 4]) -> u32 + Copy, find: impl Fn(&[u8]) -> Option<usize> + Copy)
    -> (tail: &'a [u8])
    requires old(positions).len() == 0, base + 12 <= disk.len(), n == marks.len() <= rows.len() <= u32::MAX, clean(rows@),
        history(rows@, empty, width, base, disk@, end, marks, data),
        forall|i: int| 0 <= i < rows.len() ==> #[trigger] rows@[i].stage <= 3,
        forall|a: [u8; 4]| #[trigger] decode.requires((a,)),
        forall|a: [u8; 4], v: u32| #[trigger] decode.ensures((a,), v) ==> v == stat_words::be(a@, 0),
        forall|s: &[u8]| #[trigger] find.requires((s,)),
        forall|s: &[u8], v: Option<usize>| #[trigger] find.ensures((s,), v) ==> compressed::first(s@, v),
    ensures tail@ == disk@.skip(end), base + 12 <= end <= disk.len(), final(positions)@ == marks,
    decreases n,
{
    reveal_with_fuel(history, 2);
    if n == 0 {
        assert(positions@ =~= marks);
        return &disk[base + 12..];
    }
    let i = n - 1;
    let ghost start = base + marks[i as int];
    let ghost before = prior(data, width, i as int);
    let cursor = replay(disk, rows, i, empty, base, width, Ghost(start), Ghost(marks.drop_last()),
        Ghost(before), positions, decode, find);
    let observed = output::position(base, disk.len() - cursor.len());
    assert(observed == marks[i as int]);
    positions.push(observed as u32);
    assert(positions@ =~= marks);
    let e = &rows[i];
    let prev = if i == 0 { empty } else { rows[i-1].path };
    let restart = width > 0 && i % width == 0;
    proof {
        if restart {
            assert(stat_words::be(data, before.len() as int) == observed);
            assert(stat_words::be(data, before.len() as int + 4) == records::count(width, rows.len(), i));
            let name = start + row::width(e.id@, e.flags);
            let field = disk@.subrange(name, end);
            let shared = choose|k: int| #[trigger] super::compress::shared(prev@, e.path@, true, k) &&
                field == (varint::encoded(prev@.len() - k, 0) + e.path@.skip(k)).push(0);
            assert(shared == 0);
            assert(field =~= (varint::encoded(prev@.len() as int, 0) + e.path@).push(0));
        }
    }
    advance(cursor, e, prev, true, Ghost(disk@), Ghost(start), Ghost(end), decode, find, restart)
}

pub(super) fn one(rows: &[Entry], base: usize, width: usize, empty: &[u8], out: &mut Vec<u8>,
    marks: &mut Vec<u32>, pairs: &mut Vec<u8>) -> (ok: bool)
    requires base <= old(out).len(), old(marks).len() < rows.len() <= u32::MAX,
        rows@[old(marks).len() as int].stage <= 3,
        history(rows@, empty, width, base, old(out)@, old(out).len() as int, old(marks)@, old(pairs)@),
    ensures ok ==> {
        &&& final(marks).len() == old(marks).len() + 1
        &&& old(out).len() <= final(out).len() && final(out)@.take(old(out).len() as int) == old(out)@
        &&& history(rows@, empty, width, base, final(out)@, final(out).len() as int, final(marks)@, final(pairs)@)
    },
        !ok ==> old(out).len() > base + u32::MAX && final(out)@ == old(out)@,
{
    let i = marks.len();
    let offset = output::position(base, out.len());
    if output::mark(marks, base, out.len()).is_none() { return false; }
    let (_, restart) = records::run(pairs, width, rows.len(), i, 1, offset).unwrap();
    let prev = if i == 0 { empty } else { rows[i-1].path };
    let e = &rows[i];
    row::write(out, e.stat, e.id, e.flags, e.stage, e.path, Some((prev, restart))).unwrap();
    proof {
        let name = old(out).len() + row::width(e.id@, e.flags);
        assert(out@.subrange(name, out.len() as int) =~= out@.skip(name));
        append(rows@, empty, width, base, old(out)@, old(marks)@, old(pairs)@, out@, pairs@);
    }
    true
}

pub(super) fn check(rows: &[Entry], mut out: Vec<u8>, base: usize, width: usize, empty: &[u8], n: usize)
    -> (r: Option<(Vec<u8>, Vec<u32>, Vec<u8>)>)
    requires base + 12 == out.len(), n <= rows.len() <= u32::MAX, empty.len() == 0,
        forall|i: int| 0 <= i < rows.len() ==> #[trigger] rows@[i].stage <= 3,
    ensures r is Some ==> {
        let (bytes, marks, pairs) = r->Some_0;
        &&& marks.len() == n
        &&& out.len() <= bytes.len() && bytes@.take(out.len() as int) == out@
        &&& history(rows@, empty, width, base, bytes@, bytes.len() as int, marks@, pairs@)
    },
{
    let mut pairs = Vec::new();
    let mut marks = Vec::new();
    let ghost prefix = out@;
    assert(out@.take(prefix.len() as int) =~= prefix);
    proof { reveal(history); }
    while marks.len() < n
        invariant marks.len() <= n <= rows.len() <= u32::MAX,
            base + 12 == prefix.len() <= out.len(), out@.take(prefix.len() as int) == prefix,
            history(rows@, empty, width, base, out@, out.len() as int, marks@, pairs@),
            forall|i: int| 0 <= i < rows.len() ==> #[trigger] rows@[i].stage <= 3,
        decreases rows.len() - marks.len(),
    {
        if !one(rows, base, width, empty, &mut out, &mut marks, &mut pairs) { return None; }
        assert(out@.take(prefix.len() as int) =~= prefix);
    }
    Some((out, marks, pairs))
}

fn complete(rows: &[Entry], out: Vec<u8>, base: usize, requested: usize, extensions: &[u8],
    decode: impl Fn([u8; 4]) -> u32 + Copy, find: impl Fn(&[u8]) -> Option<usize> + Copy)
    requires base + 12 == out.len(), rows.len() <= u32::MAX, clean(rows@),
        forall|i: int| 0 <= i < rows.len() ==> #[trigger] rows@[i].stage <= 3,
        forall|a: [u8; 4]| #[trigger] decode.requires((a,)),
        forall|a: [u8; 4], v: u32| #[trigger] decode.ensures((a,), v) ==> v == stat_words::be(a@, 0),
        forall|s: &[u8]| #[trigger] find.requires((s,)),
        forall|s: &[u8], v: Option<usize>| #[trigger] find.ensures((s,), v) ==> compressed::first(s@, v),
{
    let width = block::width(rows.len(), requested);
    let empty: &[u8] = &[];
    let Some((mut out, marks, pairs)) = check(rows, out, base, width, empty, rows.len()) else { return };
    let ghost end = out.len() as int;
    let ghost bytes = out@;
    out.extend_from_slice(extensions);
    assert(out@.take(end) =~= bytes);
    proof { preserve(rows@, empty, width, base, bytes, end, marks@, pairs@, out@); }
    let rest = replay(&out, rows, rows.len(), empty, base, width, Ghost(end), Ghost(marks@),
        Ghost(pairs@), &mut Vec::new(), decode, find);
    assert(rest@ =~= extensions@);
}
}
