//! F100: translate a plain row partition to absolute compact spans.
use super::{Row, boundary, collect, envelope, fixed, flags, header, interval, name, partition,
    start, stat_words, storage, word};
use vstd::prelude::*;

verus! {

pub(super) fn positions<'a>(body: &[u8], input: &'a [u8], width: u8, count: usize)
    -> (ret: Option<(Vec<usize>, &'a [u8])>)
    requires 12 <= body.len() <= u32::MAX, input@ == body@.skip(12),
    ensures ret is Some ==> ({
        let (at, rest) = ret->Some_0;
        &&& at.len() == count
        &&& rest@.len() <= input.len() && rest@ == input@.skip(input.len() - rest.len())
        &&& exists|rows: Seq<Row>| #[trigger] partition(input@, width, rows, rest@) && rows.len() == count &&
            forall|j: int| 0 <= j < count ==> #[trigger] at@[j] == body.len() - rows[j].1
    }),
{
    let (rows, rest) = collect(input, width, count)?;
    let mut at = Vec::new();
    while at.len() < count
        invariant
            12 <= body.len() <= u32::MAX, input@ == body@.skip(12),
            at.len() <= count == rows.len(), partition(input@, width, rows@, rest@),
            forall|j: int| 0 <= j < at.len() ==> #[trigger] at@[j] == body.len() - rows@[j].1,
        decreases count - at.len(),
    {
        let span = project(body, width, &rows, rest, at.len(), false);
        at.push(span.offset as usize);
    }
    assert(partition(input@, width, rows@, rest@));
    Some((at, rest))
}

spec fn offset(body: Seq<u8>, row: Row) -> int { body.len() - row.1 }

spec fn header_len(width: u8, bits: u16) -> int {
    width + if bits & 0x4000 != 0 { 44int } else { 42int }
}

spec fn stop(body: Seq<u8>, rows: Seq<Row>, rest: Seq<u8>, j: int) -> int {
    12 + boundary(body.skip(12), rows, j, body.len() - 12 - rest.len())
}

spec fn located(body: Seq<u8>, width: u8, rows: Seq<Row>, rest: Seq<u8>, j: int) -> bool {
    let r = rows[j];
    let at = offset(body, r);
    let end = stop(body, rows, rest, j);
    let h = header_len(width, r.3);
    let path = at + h;
    &&& r.0 == j
    &&& 12 <= at < path <= path + r.4.len() < end <= body.len() - rest.len()
    &&& j == 0 ==> at == 12
    &&& j + 1 < rows.len() ==> end == offset(body, rows[j+1])
    &&& j + 1 == rows.len() ==> end == body.len() - rest.len()
    &&& (end - at) % 8 == 0
    &&& super::field(body.skip(at), width, r, body.skip(end))
    &&& body.subrange(at + 40, at + 40 + width) == r.2@
    &&& body.subrange(path, path + r.4.len()) == r.4@
}

proof fn separate(input: Seq<u8>, width: u8, rows: Seq<Row>, rest: Seq<u8>, i: int, j: int)
    requires partition(input, width, rows, rest), 0 <= i <= j < rows.len(),
    ensures boundary(input, rows, i, input.len() - rest.len()) <= input.len() - rest.len(),
        i < j ==> boundary(input, rows, i, input.len() - rest.len()) <= start(input, rows[j]),
    decreases rows.len() - i,
{
    let end = input.len() - rest.len();
    let b = boundary(input, rows, i, end);
    assert(interval(input, width, rows, i, b));
    if i+1 < rows.len() {
        let next = boundary(input, rows, i+1, end);
        assert(interval(input, width, rows, i+1, next));
        separate(input, width, rows, rest, i+1, if i < j { j } else { i+1 });
    }
}

proof fn locate(body: Seq<u8>, width: u8, rows: Seq<Row>, rest: Seq<u8>, j: int)
    requires 12 <= body.len(), partition(body.skip(12), width, rows, rest), 0 <= j < rows.len(),
    ensures located(body, width, rows, rest, j),
{
    let input = body.skip(12);
    let r = rows[j];
    let b = boundary(input, rows, j, input.len() - rest.len());
    assert(interval(input, width, rows, j, b));
    separate(input, width, rows, rest, j, j);
    let at = offset(body, r);
    let path = at + header_len(width, r.3);
    assert(body.skip(at) =~= input.skip(start(input, r)));
    assert(body.skip(12 + b) =~= input.skip(b));
    assert(body.subrange(at+40, at+40+width) =~= input.subrange(at+28, at+28+width));
    assert(body.subrange(path, path+r.4.len()) =~= input.subrange(path-12, path-12+r.4.len()));
}

fn project(body: &[u8], width: u8, rows: &[Row], rest: &[u8], j: usize, valid: bool)
    -> (span: storage::Span)
    requires 12 <= body.len() <= u32::MAX, partition(body@.skip(12), width, rows@, rest@), j < rows.len(),
    ensures ({
        let r = rows@[j as int];
        let end = stop(body@, rows@, rest@, j as int);
        &&& span.offset == offset(body@, r)
        &&& span.name == span.offset + header_len(width, r.3)
        &&& span.len == r.4.len() && span.bits == r.3
        &&& span.name + span.len < end <= body.len() - rest.len()
        &&& body@.subrange(span.name as int, span.name + span.len) == r.4@
        &&& body@.subrange(span.offset + 40, span.offset + 40 + width) == r.2@
    }),
{
    proof { locate(body@, width, rows@, rest@, j as int); }
    let r = rows[j];
    let at = body.len() - r.1;
    let mut tail = &body[at..];
    let ghost disk = tail@;
    let parsed = header::read(&mut tail, width as usize, word);
    proof {
        assert(0u16 & 0x9fff == 0) by (bit_vector);
        assert(super::field(disk, width, r, body@.skip(stop(body@, rows@, rest@, j as int))));
        assert(parsed is Ok);
    }
    let h = parsed.ok().unwrap();
    assert(h.bits == r.3 && h.id@ == r.2@);
    let first = body.len() - tail.len();
    let span = storage::span(at, first, r.4.len(), h.bits, h.extra);
    let fields = storage::fields(span, body, width as usize).unwrap();
    assert(fields.id@ == r.2@);
    assert(fields.stat@ =~= body@.skip(at as int).take(40));
    let (stat, mode) = stat_words::read(fields.stat, word).unwrap();
    assert(stat_words::fields(fields.stat@, 0, h.stat, h.mode));
    assert(stat == h.stat && mode == h.mode);
    let decoded = flags::decode(span.bits, span.extra, valid);
    assert(decoded.assume_valid == (r.3 & 0x8000 != 0));
    assert(decoded.intent_to_add == (h.extra & 0x2000 != 0));
    assert(decoded.skip_worktree == (h.extra & 0x4000 != 0));
    assert(decoded.fsmonitor_valid == valid);
    let path = storage::path(span, body).unwrap();
    assert(path@ == r.4@);
    let header = first - at;
    let next = name::next(tail, header, span.len as usize).unwrap();
    let ghost end = stop(body@, rows@, rest@, j as int);
    assert(next@ =~= body@.skip(end));
    span
}

fn image(bytes: &[u8], width: u8, i: usize, j: usize, valid: bool) {
    let Ok(e) = envelope::read(bytes, width as usize) else { return; };
    if e.version == 4 || storage::budget(e.body.len()).is_none() { return; }
    assert(e.rows@ =~= e.body@.skip(12));
    let Some((rows, rest)) = collect(e.rows, width, e.count) else { return; };
    let end = e.body.len() - rest.len();
    assert(rest@ =~= e.body@.skip(end as int));
    if rows.is_empty() { assert(end == 12); return; }
    if j >= rows.len() { return; }
    let right = project(e.body, width, &rows, rest, j, valid);
    if i < j {
        let left = project(e.body, width, &rows, rest, i, valid);
        proof {
            separate(e.rows@, width, rows@, rest@, i as int, j as int);
            assert(left.offset < left.name && left.name + left.len < right.offset);
        }
    }
    if let Ok((cut, extensions)) = envelope::finish(e.body.len(), rest) {
        assert(cut == end && right.name + right.len < cut);
        assert forall|k: int| 0 <= k < extensions.len() implies
            right.name + right.len < (#[trigger] extensions@[k]).payload.start - 8 by {}
    }
}
}
