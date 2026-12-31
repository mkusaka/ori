//! F128: reuse a v4 run after clipping at old and new restart boundaries.
use super::{block, compress, compressed, expanded_rows::{self, Entry, advance, clean, previous},
    output, raw, row, stat_words, varint};
use vstd::prelude::*;

verus! {

#[verifier::opaque]
pub(super) open spec fn encoded(bytes: Seq<u8>, start: int, end: int, e: Entry, prev: &[u8], v4: bool, restart: bool) -> bool {
    expanded_rows::encoded(bytes, start, end, e, prev, v4, restart)
}

pub(super) open spec fn stop(marks: Seq<u32>, end: int, i: int) -> int {
    if i + 1 == marks.len() { end } else { marks[i+1] as int }
}

pub(super) open spec fn run(bytes: Seq<u8>, rows: Seq<Entry>, marks: Seq<u32>, end: int, prev: &[u8], restart: bool) -> bool {
    &&& 0 < rows.len() == marks.len()
    &&& end <= bytes.len()
    &&& forall|i: int| 0 <= i < rows.len() ==> {
        let at = #[trigger] marks[i];
        &&& marks[0] <= at < stop(marks, end, i) <= end
        &&& encoded(bytes, at as int, stop(marks, end, i), rows[i], previous(rows, i, prev), true, i == 0 && restart)
    }
}

// At source ordinal zero the predecessor is empty, so toggling the
// restart bit cannot change the compression decision.
proof fn reuse(bytes: Seq<u8>, start: int, end: int, e: Entry, old: &[u8], prev: &[u8],
    was: bool, restart: bool)
    requires encoded(bytes, start, end, e, old, true, was), old@ == prev@,
        old.len() == 0 || was == restart,
    ensures encoded(bytes, start, end, e, prev, true, restart),
{
    reveal(encoded);
    let field = bytes.subrange(start + row::width(e.id@, e.flags), end);
    let n = choose|k: int| #[trigger] compress::shared(old@, e.path@, was, k) &&
        field == (varint::encoded(old@.len()-k, 0) + e.path@.skip(k)).push(0);
    assert(compress::shared(prev@, e.path@, restart, n));
    assert(field == (varint::encoded(prev@.len()-n, 0) + e.path@.skip(n)).push(0));
    let mode = Some((prev, restart));
    assert(compress::shared(mode->Some_0.0@, e.path@, mode->Some_0.1, n));
    assert(row::name(field, row::width(e.id@, e.flags), e.path@, mode));
}

// Translate both endpoints by the displacement of the copied slice.
proof fn translate(source: Seq<u8>, out: Seq<u8>, from: int, to: int, dest: int,
    start: int, end: int, e: Entry, prev: &[u8], restart: bool)
    requires 0 <= from <= start < end <= to <= source.len(), 0 <= dest <= out.len(),
        out.skip(dest) == source.subrange(from, to), encoded(source, start, end, e, prev, true, restart),
    ensures encoded(out, dest + start - from, dest + end - from, e, prev, true, restart),
{
    reveal(encoded);
    let name = start + row::width(e.id@, e.flags);
    let delta = dest - from;
    assert(out.subrange(delta+start, delta+name) =~= out.skip(dest).subrange(start-from, name-from));
    assert(out.subrange(delta+name, delta+end) =~= out.skip(dest).subrange(name-from, end-from));
    assert(out.subrange(delta+start, delta+name) =~= source.subrange(start, name));
    assert(out.subrange(delta+name, delta+end) =~= source.subrange(name, end));
}

fn copy(origin: usize, out: &mut Vec<u8>, marks: &mut Vec<u32>, source: &[u8], positions: &[u32], from: usize, to: usize)
    -> (ok: bool)
    requires origin <= old(out).len(), from <= to <= source.len(),
        forall|j: int| 0 <= j < positions.len() ==> from <= #[trigger] positions@[j] < to,
    ensures ok ==> {
        &&& final(out)@ == old(out)@ + source@.subrange(from as int, to as int)
        &&& final(marks)@.len() == old(marks)@.len() + positions.len()
        &&& final(marks)@.take(old(marks)@.len() as int) == old(marks)@
        &&& forall|j: int| 0 <= j < positions.len() ==>
            #[trigger] final(marks)@[old(marks)@.len()+j] + from == old(out)@.len() - origin + positions@[j]
    },
        !ok ==> final(out)@ == old(out)@ && exists|j: int| 0 <= j < positions.len() &&
            old(out)@.len() - origin + #[trigger] positions@[j] > u32::MAX + from,
{
    let project = |v: &u32| -> (r: u32) ensures r == *v, { *v };
    let base = output::position(origin, out.len());
    let result = raw::relocate(positions, project, from, base, marks);
    proof {
        let n = marks.len() - old(marks)@.len();
        if result is None {
            assert(base + positions@[n] > u32::MAX + from);
        } else {
            assert forall|j: int| 0 <= j < positions.len() implies
                #[trigger] marks@[old(marks)@.len()+j] + from == base + positions@[j] by {
                assert(raw::shifted(positions@[j], project, from, base, marks@[old(marks)@.len()+j]));
            }
        }
    }
    if result.is_none() { return false; }
    output::copy(out, source, from, to).unwrap();
    true
}

proof fn ordered(bytes: Seq<u8>, rows: Seq<Entry>, marks: Seq<u32>, end: int, prev: &[u8],
    restart: bool, i: int)
    requires run(bytes, rows, marks, end, prev, restart), 1 <= i < marks.len(),
    ensures marks[1] <= marks[i],
    decreases i,
{
    if i > 1 {
        ordered(bytes, rows, marks, end, prev, restart, i-1);
        assert(marks[i-1] < stop(marks, end, i-1));
    }
}

proof fn head_kept(head: Seq<u8>, out: Seq<u8>, start: int, e: Entry, prev: &[u8], restart: bool)
    requires head.len() <= out.len(), out.take(head.len() as int) == head,
        encoded(head, start, head.len() as int, e, prev, true, restart),
    ensures encoded(out, start, head.len() as int, e, prev, true, restart),
{
    reveal(encoded);
    let h = start + row::width(e.id@, e.flags);
    assert(out.subrange(start, h) =~= head.subrange(start, h));
    assert(out.subrange(h, head.len() as int) =~= head.subrange(h, head.len() as int));
}

spec fn shifted(marks: Seq<u32>, positions: Seq<u32>, from: int, dest: int, skip: int) -> bool {
    forall|i: int| skip <= i < positions.len() ==> #[trigger] marks[i] as int + from == dest + positions[i] && from <= positions[i]
}

proof fn shifted_tail(head: Seq<u32>, marks: Seq<u32>, positions: Seq<u32>, from: int, dest: int)
    requires head.len() <= positions.len() == marks.len(), marks.take(head.len() as int) == head,
        positions.len() > 0, head.len() == 0 && from == positions[0] || head.len() == 1,
        forall|j: int| 0 <= j < positions.len()-head.len() ==> from <= #[trigger] positions.skip(head.len() as int)[j],
        forall|j: int| 0 <= j < positions.len()-head.len() ==>
            #[trigger] marks[head.len()+j] + from == dest + positions.skip(head.len() as int)[j],
    ensures shifted(marks, positions, from, dest, head.len() as int),
        marks[0] == if head.len() == 0 { dest } else { head[0] as int },
{
    let skip = head.len() as int;
    let tail = positions.skip(skip);
    assert forall|i: int| skip <= i < positions.len() implies
        #[trigger] marks[i] as int + from == dest + positions[i] && from <= positions[i] by {
        assert(tail[i-skip] == positions[i]);
        assert(marks[head.len()+(i-skip)] + from == dest + tail[i-skip]);
    }
    assert(shifted(marks, positions, from, dest, skip));
    if skip == 1 { assert(marks.take(1)[0] == marks[0]); }
}

proof fn joined(source: Seq<u8>, rows: Seq<Entry>, positions: Seq<u32>, to: int, prior: &[u8], was: bool,
    prev: &[u8], restart: bool, head: Seq<u8>, start: int, skip: int, from: int, out: Seq<u8>, marks: Seq<u32>)
    requires run(source, rows, positions, to, prior, was),
        0 <= start <= head.len() <= out.len(), out.take(head.len() as int) == head,
        0 <= from <= to, out.skip(head.len() as int) == source.subrange(from, to),
        marks.len() == rows.len(), marks[0] == start,
        shifted(marks, positions, from, head.len() as int, skip),
        (skip == 0 && from == positions[0] && encoded(source, from, stop(positions, to, 0), rows[0], prev, true, restart)) ||
        (skip == 1 && start < head.len() && from == stop(positions, to, 0) && encoded(head, start, head.len() as int, rows[0], prev, true, restart)),
    ensures run(out, rows, marks, out.len() as int, prev, restart),
{
    let dest = head.len() as int;
    assert(to <= source.len());
    assert(source.subrange(from, to).len() == to - from);
    assert(out.skip(dest).len() == out.len() - dest);
    assert(out.len() == dest + to - from);
    assert forall|i: int| 0 <= i < rows.len() implies {
        let p = #[trigger] marks[i];
        &&& marks[0] <= p < stop(marks, out.len() as int, i) <= out.len()
        &&& encoded(out, p as int, stop(marks, out.len() as int, i), rows[i],
            previous(rows, i, prev), true, i == 0 && restart)
    } by {
        if i+1 < rows.len() {
            assert(marks[i+1] + from == dest + positions[i+1]);
            assert(stop(marks, out.len() as int, i) == marks[i+1]);
            assert(stop(positions, to, i) == positions[i+1]);
        } else {
            assert(i+1 == marks.len() && i+1 == positions.len());
            assert(stop(marks, out.len() as int, i) == out.len());
            assert(stop(positions, to, i) == to);
        }
        assert(stop(marks, out.len() as int, i) + from == dest + stop(positions, to, i));
        if i < skip {
            assert(stop(marks, out.len() as int, i) == dest);
            head_kept(head, out, start, rows[0], prev, restart);
        } else {
            let p = positions[i] as int;
            let end = stop(positions, to, i);
            assert(marks[i] + from == dest + positions[i]);
            assert(from <= p && p < end <= to);
            assert(stop(marks, out.len() as int, i) == dest + end - from);
            translate(source, out, from, to, dest, p, end, rows[i], previous(rows, i, prev), i == 0 && restart);
        }
        assert(marks[0] <= marks[i]);
        assert(marks[i] < stop(marks, out.len() as int, i) <= out.len());
        assert(encoded(out, marks[i] as int, stop(marks, out.len() as int, i), rows[i],
            previous(rows, i, prev), true, i == 0 && restart));
    }
}

fn rewrite(out: &mut Vec<u8>, e: &Entry, prev: &[u8], restart: bool)
    requires e.stage <= 3,
    ensures old(out)@.len() < final(out)@.len(), final(out)@.take(old(out)@.len() as int) == old(out)@,
        encoded(final(out)@, old(out)@.len() as int, final(out)@.len() as int, *e, prev, true, restart),
{
    row::write(out, e.stat, e.id, e.flags, e.stage, e.path, Some((prev, restart))).unwrap();
    proof {
        let h = old(out)@.len() + row::width(e.id@, e.flags);
        assert(out@.subrange(h, out.len() as int) =~= out@.skip(h));
        reveal(encoded);
    }
}

proof fn relative(head: Seq<u8>, origin: int, start: int, e: Entry, prev: &[u8], restart: bool)
    requires 0 <= origin <= start, encoded(head, start, head.len() as int, e, prev, true, restart),
    ensures encoded(head.skip(origin), start-origin, head.len()-origin, e, prev, true, restart),
{
    reveal(encoded);
    let h = start + row::width(e.id@, e.flags);
    assert(head.skip(origin).subrange(start-origin, h-origin) =~= head.subrange(start, h));
    assert(head.skip(origin).subrange(h-origin, head.len()-origin) =~= head.subrange(h, head.len() as int));
}

pub(super) fn splice(origin: usize, out: &mut Vec<u8>, source: &[u8], rows: &[Entry], positions: &[u32], to: usize,
    first: usize, prior: &[u8], prev: &[u8], same: bool, was: bool, restart: bool)
    -> (result: Option<Vec<u32>>)
    requires origin <= old(out).len(), run(source@, rows@, positions@, to as int, prior, was), rows@[0].stage <= 3,
        same == (prior@ == prev@), first == 0 ==> prior.len() == 0,
    ensures old(out).len() <= final(out).len(), final(out)@.take(old(out).len() as int) == old(out)@,
        result is Some ==> {
            let marks = result->Some_0@;
            &&& marks[0] == old(out).len() - origin
            &&& run(final(out)@.skip(origin as int), rows@, marks, final(out).len() - origin, prev, restart)
        },
        result is None ==> final(out).len() - origin + to > u32::MAX,
{
    let mut marks = Vec::new();
    let change = block::rewrite(same, first, restart, was);
    let at = positions[0] as usize;
    let mut from = at;
    let mut skip = 0usize;
    if change {
        let start = out.len();
        if output::mark(&mut marks, origin, start).is_none() {
            assert(out@.take(start as int) =~= old(out)@);
            return None;
        }
        rewrite(out, &rows[0], prev, restart);
        proof { relative(out@, origin as int, start as int, rows@[0], prev, restart); }
        from = if positions.len() == 1 { to } else { positions[1] as usize };
        skip = 1;
    } else {
        proof {
            reuse(source@, at as int, stop(positions@, to as int, 0), rows@[0], prior, prev, was, restart);
            assert(out@.take(out.len() as int) =~= out@);
        }
    }
    let ghost head = out@;
    let dest = out.len();
    let tail = &positions[skip..];
    proof {
        assert forall|j: int| 0 <= j < tail.len() implies from <= #[trigger] tail@[j] < to by {
            assert(tail@[j] == positions@[skip+j]);
            if change { ordered(source@, rows@, positions@, to as int, prior, was, skip+j); }
        }
    }
    let ghost initial = marks@;
    if !copy(origin, out, &mut marks, source, tail, from, to) { return None; }
    proof {
        assert(out@.take(dest as int) =~= head);
        assert(out@.take(old(out)@.len() as int) =~= old(out)@);
        assert(out@.skip(dest as int) =~= source@.subrange(from as int, to as int));
        assert(tail@ =~= positions@.skip(skip as int));
        let image = out@.skip(origin as int);
        assert(image.take(dest-origin) =~= head.skip(origin as int));
        assert(image.skip(dest-origin) =~= out@.skip(dest as int));
        shifted_tail(initial, marks@, positions@, from as int, dest-origin);
        assert(marks@[0] == old(out)@.len()-origin);
        joined(source@, rows@, positions@, to as int, prior, was, prev, restart, head.skip(origin as int),
            old(out)@.len()-origin, skip as int, from as int, image, marks@);
    }
    Some(marks)
}

// Decode from the append point. Marks witness the cursor, never steer it.
// A separate solver: after a refuted splice the shared one exceeds its limit here.
#[verifier::spinoff_prover]
fn check(mut out: Vec<u8>, source: &[u8], rows: &[Entry], positions: &[u32], to: usize,
    first: usize, prior: &[u8], prev: &[u8], same: bool, was: bool, restart: bool,
    decode: impl Fn([u8; 4]) -> u32 + Copy, find: impl Fn(&[u8]) -> Option<usize> + Copy)
    requires run(source@, rows@, positions@, to as int, prior, was), clean(rows@),
        same == (prior@ == prev@), first == 0 ==> prior.len() == 0,
        forall|i: int| 0 <= i < rows.len() ==> #[trigger] rows@[i].stage <= 3,
        forall|a: [u8; 4]| #[trigger] decode.requires((a,)),
        forall|a: [u8; 4], v: u32| #[trigger] decode.ensures((a,), v) ==> v == stat_words::be(a@, 0),
        forall|s: &[u8]| #[trigger] find.requires((s,)),
        forall|s: &[u8], v: Option<usize>| #[trigger] find.ensures((s,), v) ==> compressed::first(s@, v),
{
    let start = out.len();
    let Some(marks) = splice(0, &mut out, source, rows, positions, to, first, prior, prev, same, was, restart)
        else { return };
    assert(out@.skip(0) =~= out@);
    let mut cursor = &out[start..];
    let mut i = 0usize;
    while i < rows.len()
        invariant i <= rows.len(), clean(rows@), run(out@, rows@, marks@, out.len() as int, prev, restart),
            cursor@ == out@.skip(if i == rows.len() { out.len() as int } else { marks@[i as int] as int }),
            forall|j: int| 0 <= j < rows.len() ==> #[trigger] rows@[j].stage <= 3,
            forall|a: [u8; 4]| #[trigger] decode.requires((a,)),
            forall|a: [u8; 4], v: u32| #[trigger] decode.ensures((a,), v) ==> v == stat_words::be(a@, 0),
            forall|s: &[u8]| #[trigger] find.requires((s,)),
            forall|s: &[u8], v: Option<usize>| #[trigger] find.ensures((s,), v) ==> compressed::first(s@, v),
        decreases rows.len() - i,
    {
        let prior = if i == 0 { prev } else { rows[i-1].path };
        let ghost at = marks@[i as int] as int;
        let ghost end = stop(marks@, out.len() as int, i as int);
        assert(out.len() - cursor.len() == at);
        proof { reveal(encoded); }
        cursor = advance(cursor, &rows[i], prior, true, Ghost(out@), Ghost(at), Ghost(end), decode, find, i == 0 && restart);
        i += 1;
    }
    assert(cursor.len() == 0);
}
}
