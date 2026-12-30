//! F93–94: serialize merged split-index rows and recover the finished envelope.
use super::{Flags, StatData, envelope, expand::{self, Plain}, forward, row, sections, stat_words};
use vstd::prelude::*;
verus! {

struct Entry<'a> {
    stat: (StatData, u32),
    id: &'a [u8],
    flags: Flags,
    stage: u8,
    path: &'a [u8],
}

spec fn extended(rows: Seq<Entry>, n: int) -> bool {
    exists|i: int| 0 <= i < n && (#[trigger] rows[i].flags.intent_to_add || rows[i].flags.skip_worktree)
}

spec fn version(rows: Seq<Entry>, n: int, initial: u32) -> u32 {
    if initial == 2 && extended(rows, n) { 3u32 } else { initial }
}

spec fn previous<'a>(rows: Seq<Entry<'a>>, i: int, empty: &'a [u8]) -> &'a [u8] {
    if i == 0 { empty } else { rows[i-1].path }
}

#[verifier::opaque]
spec fn field(bytes: Seq<u8>, start: int, end: int, e: Entry, prev: &[u8], compressed: bool) -> bool {
    let width = row::width(e.id@, e.flags);
    let name = start + width;
    &&& 0 <= start < name <= end <= bytes.len()
    &&& row::header(bytes.subrange(start, name), e.stat, e.id@, e.flags, e.stage, e.path@.len() as usize)
    &&& row::name(bytes.subrange(name, end), width, e.path@, if compressed { Some((prev, false)) } else { None })
}

// Endpoints are proof witnesses; the writer has no offset table.
spec fn image(rows: Seq<Entry>, ends: Seq<int>, bytes: Seq<u8>, prefix: Seq<u8>, empty: &[u8], v: u32) -> bool {
    &&& 0 < ends.len() <= rows.len() + 1 && ends[0] == prefix.len() && ends.last() == bytes.len()
    &&& prefix.len() <= bytes.len() && bytes.take(prefix.len() as int) == prefix
    &&& forall|i: int| 0 <= i < ends.len()-1 ==> field(bytes, #[trigger] ends[i], ends[i+1],
        rows[i], previous(rows, i, empty), v == 4)
}

proof fn preserve(old: Seq<u8>, new: Seq<u8>, start: int, end: int, e: Entry, prev: &[u8], compressed: bool)
    requires old.len() <= new.len(), new.take(old.len() as int) == old, field(old, start, end, e, prev, compressed),
    ensures field(new, start, end, e, prev, compressed),
{
    reveal(field);
    let name = start + row::width(e.id@, e.flags);
    assert(new.subrange(start, name) =~= old.subrange(start, name));
    assert(new.subrange(name, end) =~= old.subrange(name, end));
}

proof fn grow(rows: Seq<Entry>, ends: Seq<int>, old: Seq<u8>, new: Seq<u8>, prefix: Seq<u8>, empty: &[u8], v: u32)
    requires image(rows, ends, old, prefix, empty, v), ends.len() <= rows.len(),
        old.len() <= new.len(), new.take(old.len() as int) == old,
        field(new, old.len() as int, new.len() as int, rows[ends.len()-1], previous(rows, ends.len()-1, empty), v == 4),
    ensures image(rows, ends.push(new.len() as int), new, prefix, empty, v),
{
    assert(prefix.len() <= old.len());
    assert(new.take(prefix.len() as int) =~= old.take(prefix.len() as int));
    let next = ends.push(new.len() as int);
    assert forall|i: int| 0 <= i < next.len()-1 implies field(new, #[trigger] next[i], next[i+1],
        rows[i], previous(rows, i, empty), v == 4) by {
        if i < ends.len()-1 {
            preserve(old, new, ends[i], ends[i+1], rows[i], previous(rows, i, empty), v == 4);
        }
    }
}

fn stream<'a>(rows: &[Entry<'a>], builder: Plain<'a>) -> (result: Result<Plain<'a>, usize>)
    requires builder.previous@.len() == 0, 2 <= builder.version <= 4, builder.count == 0,
        forall|i: int| 0 <= i < rows.len() ==> #[trigger] rows@[i].stage <= 3,
    ensures result is Ok <==> rows.len() <= u32::MAX &&
        (forall|i: int| 0 <= i < rows.len() ==> #[trigger] rows@[i].path@.len() > 0),
        result is Ok ==> {
            let out = result->Ok_0;
            &&& out.count == rows.len() && out.version == version(rows@, rows.len() as int, builder.version)
            &&& out.previous == previous(rows@, rows.len() as int, builder.previous)
            &&& exists|ends: Seq<int>| ends.len() == rows.len() + 1 &&
                #[trigger] image(rows@, ends, out.bytes@, builder.bytes@, builder.previous, builder.version)
        },
        result is Err ==> {
            let i = result->Err_0;
            &&& i < rows.len() && i <= u32::MAX && (i == u32::MAX || rows@[i as int].path@.len() == 0)
            &&& forall|k: int| 0 <= k < i ==> #[trigger] rows@[k].path@.len() > 0
        },
{
    let ghost bytes = builder.bytes;
    let ghost initial = builder.version;
    let ghost empty = builder.previous;
    let mut out = builder;
    let mut i = 0usize;
    let ghost mut ends = seq![bytes@.len() as int];
    assert(bytes@.take(bytes@.len() as int) =~= bytes@);
    while i < rows.len()
        invariant i <= rows.len(), i == out.count, 2 <= initial <= 4,
            out.previous == previous(rows@, i as int, empty), out.version == version(rows@, i as int, initial),
            ends.len() == i + 1, image(rows@, ends, out.bytes@, bytes@, empty, initial),
            forall|k: int| 0 <= k < rows.len() ==> #[trigger] rows@[k].stage <= 3,
            forall|k: int| 0 <= k < i ==> #[trigger] rows@[k].path@.len() > 0,
        decreases rows.len() - i,
    {
        let e = &rows[i];
        let ghost prior = out.bytes@;
        if expand::append(&mut out, e.stat, e.id, e.flags, e.stage, e.path).is_none() { return Err(i); }
        proof {
            let name = prior.len() + row::width(e.id@, e.flags);
            let end = out.bytes@.len() as int;
            assert(out.bytes@.subrange(name, end) =~= out.bytes@.skip(name));
            assert(field(out.bytes@, prior.len() as int, end, *e, previous(rows@, i as int, empty), initial == 4)) by {
                reveal(field);
            }
            grow(rows@, ends, prior, out.bytes@, bytes@, empty, initial);
            ends = ends.push(end);
            assert(extended(rows@, i+1) == (extended(rows@, i as int) || e.flags.intent_to_add || e.flags.skip_worktree));
        }
        i += 1;
    }
    Ok(out)
}

proof fn span(old: Seq<u8>, body: Seq<u8>, a: int, b: int)
    requires 12 <= a <= b <= old.len() <= body.len(), body.subrange(12, old.len() as int) == old.skip(12),
    ensures body.subrange(a, b) == old.subrange(a, b),
{
    assert(body.subrange(a, b) =~= body.subrange(12, old.len() as int).subrange(a-12, b-12));
    assert(old.subrange(a, b) =~= old.skip(12).subrange(a-12, b-12));
}

// Header backpatch and extension growth leave every field at its original endpoints.
proof fn retained(rows: Seq<Entry>, ends: Seq<int>, old: Seq<u8>, body: Seq<u8>, prefix: Seq<u8>,
    empty: &[u8], v: u32, i: int)
    requires image(rows, ends, old, prefix, empty, v), prefix.len() == 12,
        old.len() <= body.len(), body.subrange(12, old.len() as int) == old.skip(12),
        0 <= i < ends.len()-1,
    ensures 12 <= ends[i] < ends[i+1] <= old.len(),
        field(body, ends[i], ends[i+1], rows[i], previous(rows, i, empty), v == 4),
    decreases i,
{
    if i > 0 { retained(rows, ends, old, body, prefix, empty, v, i-1); }
    reveal(field);
    let start = ends[i];
    let end = ends[i+1];
    let name = start + row::width(rows[i].id@, rows[i].flags);
    assert(field(old, start, end, rows[i], previous(rows, i, empty), v == 4));
    span(old, body, start, name);
    span(old, body, name, end);
}

fn recover_body<'a>(buffer: &'a mut Vec<u8>, trailer: &[u8], v: u32, count: usize) -> (r: envelope::Envelope<'a>)
    requires old(buffer)@.len() >= 12, old(buffer)@.take(4) == seq![b'D', b'I', b'R', b'C'],
        2 <= v <= 4, stat_words::be(old(buffer)@, 4) == v, stat_words::be(old(buffer)@, 8) == count,
    ensures r.body@ == old(buffer)@, r.rows@ == old(buffer)@.skip(12), r.version == v, r.count == count,
        r.trailer@ == trailer@,
{
    let ghost original = buffer@;
    buffer.extend_from_slice(trailer);
    let body = buffer.as_slice();
    proof {
        assert(body@.take(original.len() as int) =~= original);
        assert(body@.skip(original.len() as int) =~= trailer@);
        assert(original.take(4)[0] == b'D' && original.take(4)[1] == b'I');
        assert(original.take(4)[2] == b'R' && original.take(4)[3] == b'C');
        assert(envelope::be(body@, 4) == v);
        assert(envelope::be(body@, 8) == count);
    }
    let result = envelope::read(body, trailer.len());
    assert(result is Ok);
    let decoded = result.ok().unwrap();
    assert(decoded.version == v && decoded.count == count);
    assert(decoded.body@ == original && decoded.trailer@ == trailer@);
    assert(decoded.rows@ =~= original.skip(12));
    decoded
}

spec fn clean(rows: Seq<Entry>) -> bool {
    forall|i: int, j: int| 0 <= i < rows.len() && 0 <= j < rows[i].path@.len() ==>
        #[trigger] rows[i].path@[j] != 0
}

// Only the reader's cursor advances. Neither the row end nor the extension offset
// is passed to a production decoder.
fn advance<'a>(disk: &'a [u8], e: &Entry, prev: &[u8], compressed: bool,
    bytes: Ghost<Seq<u8>>, start: Ghost<int>, end: Ghost<int>,
    decode: impl Fn([u8; 4]) -> u32, find: impl Fn(&[u8]) -> Option<usize>) -> (rest: &'a [u8])
    requires field(bytes@, start@, end@, *e, prev, compressed), disk@ == bytes@.skip(start@),
        e.stage <= 3, forall|j: int| 0 <= j < e.path@.len() ==> e.path@[j] != 0,
        forall|a: [u8; 4]| #[trigger] decode.requires((a,)),
        forall|a: [u8; 4], n: u32| #[trigger] decode.ensures((a,), n) ==> n == stat_words::be(a@, 0),
        forall|s: &[u8]| #[trigger] find.requires((s,)),
        forall|s: &[u8], n: Option<usize>| #[trigger] find.ensures((s,), n) ==> super::compressed::first(s@, n),
    ensures rest@ == bytes@.skip(end@), 0 <= start@ < end@ <= bytes@.len(),
{
    reveal(field);
    let _ = disk.len();
    let width = 42 + e.id.len() + if e.flags.skip_worktree || e.flags.intent_to_add { 2 } else { 0 };
    let (header, suffix) = disk.split_at(width);
    let ghost name = start@ + width;
    assert(header@ =~= bytes@.subrange(start@, name));
    assert(disk@ =~= header@ + suffix@);
    let (tail, expected) = super::recover(disk, header, suffix, e.stat, e.id, e.flags, e.stage, e.path.len(), false, decode);
    let ghost encoded = bytes@.subrange(name, end@);
    let ghost following = bytes@.skip(end@);
    assert(tail@ =~= encoded + following);
    if compressed {
        super::compressed_name(tail, Ghost(encoded), Ghost(following), expected, e.path, prev, false, prev, usize::MAX, find)
    } else {
        super::plain_name(tail, Ghost(encoded), Ghost(following), width, expected, e.path, find)
    }
}

fn scan<'a>(decoded: envelope::Envelope<'a>, rows: &[Entry], ends: Ghost<Seq<int>>, empty: &[u8],
    decode: impl Fn([u8; 4]) -> u32 + Copy, find: impl Fn(&[u8]) -> Option<usize> + Copy) -> (rest: &'a [u8])
    requires decoded.rows@ == decoded.body@.skip(12), decoded.count == rows.len(), clean(rows@),
        ends@.len() == rows.len()+1, ends@[0] == 12, ends@.last() <= decoded.body.len(),
        forall|i: int| 0 <= i < rows.len() ==> #[trigger] rows@[i].stage <= 3,
        forall|i: int| 0 <= i < rows.len() ==> field(decoded.body@, #[trigger] ends@[i], ends@[i+1],
            rows@[i], previous(rows@, i, empty), decoded.version == 4),
        forall|a: [u8; 4]| #[trigger] decode.requires((a,)),
        forall|a: [u8; 4], n: u32| #[trigger] decode.ensures((a,), n) ==> n == stat_words::be(a@, 0),
        forall|s: &[u8]| #[trigger] find.requires((s,)),
        forall|s: &[u8], n: Option<usize>| #[trigger] find.ensures((s,), n) ==> super::compressed::first(s@, n),
    ensures rest@ == decoded.body@.skip(ends@.last()),
{
    let mut cursor = decoded.rows;
    let mut prev = empty;
    let mut i = 0usize;
    while i < decoded.count
        invariant i <= decoded.count == rows.len(), clean(rows@), ends@.len() == rows.len()+1,
            prev == previous(rows@, i as int, empty), cursor@ == decoded.body@.skip(ends@[i as int]),
            forall|j: int| 0 <= j < rows.len() ==> #[trigger] rows@[j].stage <= 3,
            forall|j: int| 0 <= j < rows.len() ==> field(decoded.body@, #[trigger] ends@[j], ends@[j+1],
                rows@[j], previous(rows@, j, empty), decoded.version == 4),
            forall|a: [u8; 4]| #[trigger] decode.requires((a,)),
            forall|a: [u8; 4], n: u32| #[trigger] decode.ensures((a,), n) ==> n == stat_words::be(a@, 0),
            forall|s: &[u8]| #[trigger] find.requires((s,)),
            forall|s: &[u8], n: Option<usize>| #[trigger] find.ensures((s,), n) ==> super::compressed::first(s@, n),
        decreases decoded.count - i,
    {
        let e = &rows[i];
        cursor = advance(cursor, e, prev, decoded.version == 4, Ghost(decoded.body@),
            Ghost(ends@[i as int]), Ghost(ends@[i+1]), decode, find);
        prev = e.path;
        i += 1;
    }
    cursor
}

fn complete(rows: &[Entry], v: u32, source: &[u8], start: usize, end: usize,
    consumed: usize, expected: usize, trailer: &[u8], scan_rows: bool,
    decode: impl Fn([u8; 4]) -> u32 + Copy, find: impl Fn(&[u8]) -> Option<usize> + Copy)
    requires 2 <= v <= 4, start <= end <= source.len(),
        scan_rows ==> clean(rows@),
        forall|a: [u8; 4]| #[trigger] decode.requires((a,)),
        forall|a: [u8; 4], n: u32| #[trigger] decode.ensures((a,), n) ==> n == stat_words::be(a@, 0),
        forall|s: &[u8]| #[trigger] find.requires((s,)),
        forall|s: &[u8], n: Option<usize>| #[trigger] find.ensures((s,), n) ==> super::compressed::first(s@, n),
        forall|i: int| 0 <= i < rows.len() ==> #[trigger] rows@[i].stage <= 3,
{
    let Ok(ext) = sections::read(&source[start..end], end) else { return; };
    let builder = expand::start(v);
    let empty = builder.previous;
    let Ok(mut out) = stream(rows, builder) else { return; };
    let ghost prior = out.bytes@;
    let ok = expand::finish(&mut out, consumed, expected, &ext, source);
    assert(ok is Some <==> consumed == expected);
    if ok.is_none() {
        assert(out.bytes@ == prior);
        return;
    }
    let ghost ends = choose|ends: Seq<int>| ends.len() == rows.len() + 1 &&
        #[trigger] image(rows@, ends, prior, builder.bytes@, builder.previous, v);
    proof {
        assert(ends[0] == 12 && ends.last() == prior.len());
        assert forall|i: int| 0 <= i < rows.len() implies
            field(out.bytes@, #[trigger] ends[i], ends[i+1], rows@[i], previous(rows@, i, builder.previous), v == 4) by {
            retained(rows@, ends, prior, out.bytes@, builder.bytes@, builder.previous, v, i);
        }
        assert(out.bytes@.skip(ends.last()) == forward::kept(ext@, source@, ext@.len() as int, true));
        assert(out.bytes@.take(4) =~= builder.bytes@.take(4));
        assert(out.bytes@.take(4) == seq![b'D', b'I', b'R', b'C']);
        assert(out.version == version(rows@, rows.len() as int, v));
    }
    let decoded = recover_body(&mut out.bytes, trailer, out.version, rows.len());
    if scan_rows {
        let rest = scan(decoded, rows, Ghost(ends), empty, decode, find);
        assert(rest@ == forward::kept(ext@, source@, ext@.len() as int, true));
    }
}
}
