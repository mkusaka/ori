//! F130: carry one output history through all windows of a raw v4 piece.
use super::{block, compressed, expanded_rows::{Entry, clean, previous}, raw_rows::{encoded, stop},
    raw_selection::{self, chunk, source}, restart_rows::{history, preserve, prior, replay, starts}, stat_words};
use vstd::prelude::*;

verus! {

proof fn push(rows: Seq<Entry>, empty: &[u8], width: usize, out: Seq<u8>, at: u32, end: int,
    marks: Seq<u32>, before: Seq<u8>, pairs: Seq<u8>)
    requires marks.len() < rows.len() <= u32::MAX,
        history(rows, empty, width, 0, out, at as int, marks, before),
        encoded(out, at as int, end, rows[marks.len() as int], previous(rows, marks.len() as int, empty),
            true, starts(width, marks.len() as int)),
        if starts(width, marks.len() as int) {
            super::records::record(before, pairs, at as usize,
                super::records::count(width, rows.len() as usize, marks.len() as usize))
        } else { before == pairs },
    ensures history(rows, empty, width, 0, out, end, marks.push(at), pairs),
{
    assert(marks.push(at).drop_last() =~= marks);
    assert(prior(pairs, width, marks.len() as int) == before);
    reveal(encoded);
    reveal_with_fuel(history, 2);
}

// Append the first n fields of this window to the same history used for
// reencoded rows. Only the first field can contribute a record.
proof fn extend(rows: Seq<Entry>, empty: &[u8], width: usize, bytes: Seq<u8>, data: Seq<u8>,
    marks: Seq<u32>, out: Seq<u8>, pairs: Seq<u8>, actual: Seq<u32>, n: int)
    requires history(rows, empty, width, 0, bytes, bytes.len() as int, marks, data),
        marks.len() + actual.len() <= rows.len() <= u32::MAX, 0 < n <= actual.len(),
        chunk(rows.subrange(marks.len() as int, marks.len() as int + actual.len()),
            previous(rows, marks.len() as int, empty), marks.len() as usize, rows.len() as usize, width,
            bytes, out, data, pairs, actual),
    ensures history(rows, empty, width, 0, out, stop(actual, out.len() as int, n-1),
        marks + actual.take(n), pairs),
    decreases n,
{
    let first = marks.len() as int;
    let part = rows.subrange(first, first + actual.len());
    let prev = previous(rows, first, empty);
    let j = n - 1;
    let i = first + j;
    let at = actual[j] as int;
    let end = stop(actual, out.len() as int, j);
    let all = marks + actual.take(n);
    assert(all[i] == actual[j]);
    assert(all.drop_last() =~= marks + actual.take(j));
    if j == 0 {
        preserve(rows, empty, width, 0, bytes, bytes.len() as int, marks, data, out);
        assert(all.drop_last() =~= marks);
        assert(prior(pairs, width, i) == data);
    } else {
        extend(rows, empty, width, bytes, data, marks, out, pairs, actual, j);
        assert(!starts(width, first + j));
        assert(stop(actual, out.len() as int, j-1) == at);
    }
    assert(history(rows, empty, width, 0, out, at, all.drop_last(), prior(pairs, width, i)));
    assert(previous(part, j, prev) == previous(rows, i, empty));
    assert(part[j] == rows[i]);
    assert(encoded(out, at, end, part[j], previous(part, j, prev), true, j == 0 && starts(width, first))) by {
        reveal(raw_selection::fields);
        assert(actual[j] < stop(actual, out.len() as int, j));
    }
    push(rows, empty, width, out, actual[j], end, all.drop_last(), prior(pairs, width, i), pairs);
    assert(all.drop_last().push(actual[j]) =~= all);
}

pub(super) open spec fn matches(rows: Seq<Entry>, from: usize, end: usize, image: Seq<Entry>, first: usize) -> bool {
    &&& from <= end <= rows.len()
    &&& first + (end - from) <= image.len() <= u32::MAX
    &&& image.subrange(first as int, first + (end - from)) == rows.subrange(from as int, end as int)
}

proof fn part(rows: Seq<Entry>, from: usize, end: usize, image: Seq<Entry>, first: usize,
    pos: usize, next: usize)
    requires matches(rows, from, end, image, first), from <= pos < next <= end,
    ensures image.subrange(first + (pos - from), first + (next - from)) == rows.subrange(pos as int, next as int),
        image[first + (next - from) - 1] == rows[next - 1],
{
    let range = rows.subrange(from as int, end as int);
    let start = first + (pos - from);
    let stop = first + (next - from);
    assert(image.subrange(start, stop) =~= range.subrange(pos - from, next - from));
    assert(rows.subrange(pos as int, next as int) =~= range.subrange(pos - from, next - from));
    assert(range[next - from - 1] == rows[next - 1]);
}

// Move between absolute byte ranges and the same history on the DIRC suffix.
proof fn rebase(rows: Seq<Entry>, empty: &[u8], width: usize, origin: usize, out: Seq<u8>,
    end: int, marks: Seq<u32>, pairs: Seq<u8>)
    requires origin <= out.len(),
    ensures history(rows, empty, width, origin, out, end, marks, pairs) ==
        history(rows, empty, width, 0, out.skip(origin as int), end-origin, marks, pairs),
    decreases marks.len(),
{
    reveal_with_fuel(history, 2);
    if marks.len() == 0 || marks.len() > rows.len() { return; }
    let i = marks.len()-1;
    let at = origin + marks[i];
    let name = at + super::row::width(rows[i].id@, rows[i].flags);
    rebase(rows, empty, width, origin, out, at, marks.drop_last(), prior(pairs, width, i));
    if at < name <= end <= out.len() {
        let image = out.skip(origin as int);
        assert(image.subrange(at-origin, name-origin) =~= out.subrange(at, name));
        assert(image.subrange(name-origin, end-origin) =~= out.subrange(name, end));
    }
}

// The input prefix may already contain converted or changed rows. The
// first comparison is supplied; every later predecessor comes from this piece.
pub(super) fn write<'a>(bytes: &[u8], rows: &[Entry<'a>], offsets: &[u32], cut: usize, old_starts: &[usize],
    empty: &'a [u8], from: usize, end: usize, image: &[Entry<'a>], width: usize, same: bool, origin: usize,
    out: &mut Vec<u8>, marks: &mut Vec<u32>, pairs: &mut Vec<u8>) -> (ok: bool)
    requires source(bytes@, rows@, offsets@, cut, old_starts@, empty),
        matches(rows@, from, end, image@, old(marks).len()),
        origin <= old(out).len(),
        history(image@, empty, width, origin, old(out)@, old(out).len() as int, old(marks)@, old(pairs)@),
        same == (previous(rows@, from as int, empty)@ == previous(image@, old(marks).len() as int, empty)@),
    ensures final(out).len() >= old(out).len(), final(out)@.take(old(out).len() as int) == old(out)@,
        ok ==> {
            &&& final(marks).len() == old(marks).len() + (end - from)
            &&& final(marks)@.take(old(marks).len() as int) == old(marks)@
            &&& history(image@, empty, width, origin, final(out)@, final(out).len() as int, final(marks)@, final(pairs)@)
        },
        !ok ==> final(out).len() - origin + cut > u32::MAX,
{
    let first = marks.len();
    let mut prev = if first == 0 { empty } else { image[first-1].path };
    let mut pos = from;
    assert(out@.take(out.len() as int) =~= out@);
    assert(marks@.take(first as int) =~= marks@);
    while pos < end
        invariant source(bytes@, rows@, offsets@, cut, old_starts@, empty),
            matches(rows@, from, end, image@, first), from <= pos <= end,
            first == old(marks).len(), marks.len() == first + (pos - from),
            out.len() >= old(out).len(), out@.take(old(out).len() as int) == old(out)@,
            marks@.take(first as int) == old(marks)@,
            origin <= old(out).len(), history(image@, empty, width, origin, out@, out.len() as int, marks@, pairs@),
            prev == previous(image@, marks.len() as int, empty),
            (pos > from || same) == (previous(rows@, pos as int, empty)@ == prev@),
        decreases end - pos,
    {
        if out.len() - origin > u32::MAX as usize { return false; }
        let ordinal = first + (pos - from);
        proof { rebase(image@, empty, width, origin, out@, out.len() as int, marks@, pairs@); }
        let ghost before = out@.skip(origin as int);
        let ghost prior_marks = marks@;
        let ghost data = pairs@;
        let Some((next, added)) = raw_selection::check(bytes, rows, offsets, cut, old_starts,
            empty, pos, end, ordinal, image.len(), width, prev, pos > from || same, origin, out, pairs)
            else {
                assert(out@.take(old(out).len() as int) =~= old(out)@);
                return false;
            };
        marks.extend_from_slice(&added);
        proof {
            part(rows@, from, end, image@, first, pos, next);
            let suffix = out@.skip(origin as int);
            extend(image@, empty, width, before, data, prior_marks, suffix, pairs@, added@, added.len() as int);
            assert(added@.take(added.len() as int) =~= added@);
            assert(stop(added@, out.len()-origin, added.len() - 1) == out.len()-origin);
            assert(marks@ =~= prior_marks + added@);
            assert(history(image@, empty, width, 0, suffix, out.len()-origin, marks@, pairs@));
            rebase(image@, empty, width, origin, out@, out.len() as int, marks@, pairs@);
            assert(out@.take(old(out).len() as int) =~= old(out)@);
            assert(marks@.take(first as int) =~= old(marks)@);
        }
        prev = rows[next-1].path;
        pos = next;
    }
    true
}

// Start with a reencoded prefix, then emit the final raw piece without
// resetting the previous path, the block count or the decoder cursor.
fn check<'a>(bytes: &[u8], rows: &[Entry<'a>], offsets: &[u32], cut: usize, old_starts: &[usize],
    empty: &'a [u8], from: usize, end: usize, image: &[Entry<'a>], requested: usize, same: bool,
    header: Vec<u8>, first: usize, extensions: &[u8],
    decode: impl Fn([u8; 4]) -> u32 + Copy, find: impl Fn(&[u8]) -> Option<usize> + Copy)
    requires source(bytes@, rows@, offsets@, cut, old_starts@, empty),
        matches(rows@, from, end, image@, first), first + (end - from) == image.len(),
        clean(image@), header.len() == 12,
        same == (previous(rows@, from as int, empty)@ == previous(image@, first as int, empty)@),
        forall|i: int| 0 <= i < image.len() ==> #[trigger] image@[i].stage <= 3,
        forall|a: [u8; 4]| #[trigger] decode.requires((a,)),
        forall|a: [u8; 4], v: u32| #[trigger] decode.ensures((a,), v) ==> v == stat_words::be(a@, 0),
        forall|s: &[u8]| #[trigger] find.requires((s,)),
        forall|s: &[u8], v: Option<usize>| #[trigger] find.ensures((s,), v) ==> compressed::first(s@, v),
{
    let width = block::width(image.len(), requested);
    let Some((mut out, mut marks, mut pairs)) = super::restart_rows::check(image, header, 0, width, empty, first)
        else { return };
    if !write(bytes, rows, offsets, cut, old_starts, empty, from, end, image, width, same, 0,
        &mut out, &mut marks, &mut pairs) { return; }
    let ghost last = out.len() as int;
    let ghost body = out@;
    out.extend_from_slice(extensions);
    assert(out@.take(last) =~= body);
    proof { preserve(image@, empty, width, 0, body, last, marks@, pairs@, out@); }
    let tail = replay(&out, image, image.len(), empty, 0, width, Ghost(last), Ghost(marks@),
        Ghost(pairs@), &mut Vec::new(), decode, find);
    assert(tail@ =~= extensions@);
}
}
