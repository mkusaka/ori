//! F60–61, F63 and F67: bitmap, FSMN and paired split-link round trips.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/bitmap/marker.rs"]
mod marker;
#[path = "../../crates/fori/index/src/bitmap/stream.rs"]
mod stream;
#[path = "../../crates/fori/index/src/bitmap/frame.rs"]
mod frame;
#[path = "../../crates/fori/index/src/bitmap/expand.rs"]
mod expand;
#[path = "../../crates/fori/index/src/bitmap/encode.rs"]
mod encode;
#[path = "../../crates/fori/index/src/bitmap/decode.rs"]
mod decode;
#[path = "../../crates/fori/index/src/bitmap/fsmn.rs"]
mod fsmn;
#[path = "../../crates/fori/index/src/bitmap/extension.rs"]
mod fsmn_write;
#[path = "../../crates/fori/index/src/dispatch.rs"]
mod dispatch;
#[path = "../../crates/fori/index/src/extension.rs"]
mod extension;
#[path = "../../crates/fori/index/src/sections.rs"]
mod sections;
#[path = "../../crates/fori/index/src/metadata.rs"]
mod metadata;
#[path = "../../crates/fori/index/src/envelope.rs"]
mod envelope;
#[path = "../../crates/fori/index/src/stat.rs"]
mod stat;
#[path = "../../crates/fori/index/src/stat_words.rs"]
mod stat_words;
#[path = "../../crates/fori/index/src/offsets/block.rs"]
mod block;
#[path = "../../crates/fori/index/src/offsets/records.rs"]
mod records;
#[path = "../../crates/fori/index/src/offsets/eoie.rs"]
mod eoie;
mod eoie_headers;
mod retained_rows;
mod splice_table;
mod splice_offsets;
mod splice_records;
#[path = "../../crates/fori/index/src/offsets/table.rs"]
mod table;
mod splice_restarts;
#[path = "../../crates/fori/index/src/split/delta.rs"]
mod delta;
#[path = "../../crates/fori/index/src/split/link.rs"]
mod link;
#[path = "../../crates/fori/index/src/bitmap/slot.rs"]
mod slot;
#[path = "../../crates/fori/index/src/bitmap/dirty.rs"]
mod dirty;
#[path = "../../crates/fori/index/src/splice/plan.rs"]
mod plan;
#[path = "../../crates/fori/index/src/splice/visit.rs"]
mod visit;
mod splice_monitor;
mod splice_wire;
use vstd::prelude::*;
verus! {
// Walk the writer's groups in the same direction as the independent reader.
proof fn fits(bytes: Seq<u8>, before: Seq<u64>, words: Seq<u64>, offset: int,
    previous: int, last: usize, bits: usize)
    requires encode::encoded(bytes, words, offset, last as int),
        before.len() + words.len() == (bits + 63) / 64,
        bits % 64 == 0 || (before + words).last() >> (bits % 64) == 0,
    ensures expand::fits(bytes, before, offset, previous, bits, last),
        decode::unpack(bytes) == words,
    decreases bytes.len(),
{
    reveal(encode::encoded);
    let control = expand::value(bytes.take(8));
    let run = ((control >> 1) & 0xffff_ffff) as nat;
    let n = (control >> 33) as nat;
    let size = 8 + 8 * n as int;
    let fill = if control & 1 == 0 { 0u64 } else { u64::MAX };
    let runs = Seq::new(run, |_: int| fill);
    let literals = Seq::new(n, |i: int| expand::value(bytes.subrange(8 + 8*i, 16 + 8*i)));
    let block = words.subrange(run as int, (run + n) as int);
    let rest = words.skip((run + n) as int);
    assert(runs =~= words.take(run as int));
    assert forall|i: int| 0 <= i < n implies #[trigger] literals[i] == block[i] by {
        assert(bytes.subrange(8, size).subrange(8*i, 8*i+8) =~= bytes.subrange(8+8*i, 16+8*i));
        assert(block[i] == expand::value(bytes.subrange(8, size).subrange(8*i, 8*i+8)));
    }
    assert(literals =~= block);
    let after = before + runs + literals;
    assert(after + rest =~= before + words);
    if size == bytes.len() {
        assert(after =~= before + words);
        assert(expand::fits(bytes.skip(size), after, offset + 1 + n, offset, bits, last));
    } else {
        fits(bytes.skip(size), after, rest, offset + 1 + n, offset, last, bits);
    }
    assert(decode::unpack(bytes.skip(size)) =~= rest);
    assert(decode::unpack(bytes) =~= words);
}

fn read_back(s: &[u8], words: &[u64], limit: usize)
    requires encode::frame(s@, words@), stream::bits(words@) <= limit,
        words.len() == 0 || words@.last() != 0,
        s.len() <= usize::MAX,
{
    let bits = stream::length(words).unwrap();
    let mut rest = s;
    let f = frame::read(&mut rest, limit).unwrap();
    proof {
        let end = 8 + 8 * f.words as int;
        assert(f.bits == bits && rest.len() == 0);
        assert(f.last@[0] == s@[end]);
        assert(f.last@[1] == s@[end+1]);
        assert(f.last@[2] == s@[end+2]);
        assert(f.last@[3] == s@[end+3]);
        let last = frame::be(f.last@, 0) as usize;
        assert(last == frame::be(s@, end));
        if words.len() > 0 {
            let top = f.bits - (words.len() - 1) * 64;
            assert(stream::high(words@.last(), top));
            if f.bits % 64 != 0 { assert(f.bits % 64 == top); }
        }
        assert(Seq::<u64>::empty() + words@ =~= words@);
        fits(f.encoded@, Seq::empty(), words@, 0, 0, last, f.bits);
    }
}

proof fn unique(input: Seq<u64>, a: Seq<u64>, b: Seq<u64>)
    requires stream::trimmed(input, a), stream::trimmed(input, b),
    ensures a == b,
{
    if a.len() < b.len() {
        assert(input[b.len() - 1] == b.last());
    } else if b.len() < a.len() {
        assert(input[a.len() - 1] == a.last());
    }
}

proof fn followed_by(s: Seq<u8>, suffix: Seq<u8>, words: Seq<u64>, limit: usize)
    requires encode::frame(s, words), stream::bits(words) <= limit,
        words.len() == (stream::bits(words) + 63) / 64,
        stream::bits(words) % 64 == 0 || words.last() >> (stream::bits(words) % 64) == 0,
    ensures decode::accepted(s + suffix, limit),
        (s + suffix).skip(decode::end(s + suffix) + 4) == suffix,
        decode::unpack((s + suffix).subrange(8, decode::end(s + suffix))) == words,
{
    let all = s + suffix;
    let end = decode::end(s);
    assert forall|i: int| 0 <= i <= end implies #[trigger] frame::be(all, i) == frame::be(s, i) by {
        assert(all[i] == s[i]);
        assert(all[i+1] == s[i+1]);
        assert(all[i+2] == s[i+2]);
        assert(all[i+3] == s[i+3]);
    }
    assert(decode::end(all) == end);
    assert(all.subrange(8, end) =~= s.subrange(8, end));
    assert(all.skip(end+4) =~= suffix);
    assert(Seq::<u64>::empty() + words =~= words);
    fits(s.subrange(8, end), Seq::empty(), words, 0, 0, frame::be(s, end) as usize,
        stream::bits(words) as usize);
}

// Use arbitrary native conversions satisfying their numerical contracts.
fn round_trip(input: &[u64], suffix: &[u8], limit: usize,
    field: impl Fn(u32) -> [u8; 4], bytes: impl Fn(u64) -> [u8; 8],
    trailer: impl Fn([u8; 4]) -> u32, read: impl Fn(&[u8]) -> Option<u64>) -> (r: Option<Vec<u64>>)
    requires forall|w: u64| #[trigger] bytes.requires((w,)),
        forall|w: u64, b: [u8; 8]| #[trigger] bytes.ensures((w,), b) ==> expand::value(b@) == w,
        forall|n: u32| #[trigger] field.requires((n,)),
        forall|n: u32, b: [u8; 4]| #[trigger] field.ensures((n,), b) ==> frame::be(b@, 0) == n,
        forall|b: [u8; 4]| #[trigger] trailer.requires((b,)),
        forall|b: [u8; 4], n: u32| #[trigger] trailer.ensures((b,), n) ==> frame::be(b@, 0) == n,
        forall|s: &[u8]| s@.len() == 8 ==> #[trigger] read.requires((s,)), expand::exact(read),
    ensures forall|words: Seq<u64>| #[trigger] stream::trimmed(input@, words) ==> {
        &&& (r is Some <==> stream::bits(words) <= u32::MAX && stream::bits(words) <= limit)
        &&& r is Some ==> (r->Some_0)@ == words
    },
{
    let mut out = Vec::new();
    let written = encode::write(&mut out, input, field, bytes);
    let words = stream::trim(input);
    proof {
        let w = choose|w: Seq<u64>| #[trigger] stream::trimmed(input@, w) &&
            (written is Some <==> stream::bits(w) <= u32::MAX) &&
            (written is Some ==> encode::frame(out@.skip(0), w));
        unique(input@, w, words@);
        assert(out@.skip(0) =~= out@);
        assert forall|v: Seq<u64>| #[trigger] stream::trimmed(input@, v) implies v == words@ by {
            unique(input@, v, words@);
        }
    }
    written?;
    let bits = checked_length(words).unwrap() as usize;
    let ghost s = out@;
    proof { one(s, suffix@, words@, limit); }
    out.extend_from_slice(suffix);
    let mut data = out.as_slice();
    assert(data@ == s + suffix@);
    assert(decode::accepted(data@, limit) <==> bits <= limit);
    assert(bits <= limit ==> decode::unpack(data@.subrange(8, decode::end(data@))) == words@);
    let result = decode::bitmap(&mut data, limit, trailer, read);
    assert(bits <= limit ==> data@ == suffix@);
    assert(result is Some <==> bits <= limit);
    assert(result is Some ==> (result->Some_0)@ == words@);
    result
}

// F67: two consecutive, independently trimmed frames after a shared ID.
spec fn appended(prefix: Seq<u8>, input: Seq<u64>, r: Result<Vec<u8>, ()>) -> bool {
    forall|w: Seq<u64>| #[trigger] stream::trimmed(input, w) ==> {
        &&& (r is Ok <==> stream::bits(w) <= u32::MAX)
        &&& r is Ok ==> ({
            let out = r->Ok_0@;
            &&& out.len() >= prefix.len()
            &&& out.take(prefix.len() as int) == prefix
            &&& encode::frame(out.skip(prefix.len() as int), w)
        })
    }
}

spec fn paired(s: Seq<u8>, a: Seq<u64>, b: Seq<u64>) -> bool {
    exists|i: int| 0 < i < s.len() && #[trigger] encode::frame(s.take(i), a) && encode::frame(s.skip(i), b)
}

fn write_pair(id: &[u8], c: &delta::Changes, field: impl Fn(u32) -> [u8; 4] + Copy,
    bytes: impl Fn(u64) -> [u8; 8] + Copy) -> (r: Result<Vec<u8>, ()>)
    requires forall|w: u64| #[trigger] bytes.requires((w,)),
        forall|w: u64, b: [u8; 8]| #[trigger] bytes.ensures((w,), b) ==> expand::value(b@) == w,
        forall|n: u32| #[trigger] field.requires((n,)),
        forall|n: u32, b: [u8; 4]| #[trigger] field.ensures((n,), b) ==> frame::be(b@, 0) == n,
    ensures forall|a: Seq<u64>, b: Seq<u64>| #[trigger] stream::trimmed(c.deleted@, a) &&
        #[trigger] stream::trimmed(c.replaced@, b) ==> {
            &&& (r is Ok <==> stream::bits(a) <= u32::MAX && stream::bits(b) <= u32::MAX)
            &&& r is Ok ==> r->Ok_0@.len() >= id@.len() && r->Ok_0@.take(id@.len() as int) == id@ &&
                paired(r->Ok_0@.skip(id@.len() as int), a, b)
        },
{
    let writer = |v: Vec<u8>, words: &Vec<u64>| -> (res: Result<Vec<u8>, ()>)
        ensures appended(v@, words@, res),
    {
        let mut out = v;
        let ok = encode::write(&mut out, words, field, bytes);
        proof {
            let w = choose|w: Seq<u64>| #[trigger] stream::trimmed(words@, w) &&
                (ok is Some <==> stream::bits(w) <= u32::MAX) &&
                (ok is Some ==> encode::frame(out@.skip(v@.len() as int), w));
            assert forall|u: Seq<u64>| #[trigger] stream::trimmed(words@, u) implies u == w by {
                unique(words@, w, u);
            }
        }
        match ok { Some(()) => Ok(out), None => Err(()) }
    };
    let a = stream::trim(&c.deleted);
    let b = stream::trim(&c.replaced);
    let result = delta::payload(id, c, writer);
    proof {
        if !(result is Err && exists|v: Vec<u8>| v@ == id@ &&
            #[trigger] writer.ensures((v, &c.deleted), Err(()))) {
            let (v, first) = choose|v: Vec<u8>, first: Vec<u8>| v@ == id@ &&
                #[trigger] writer.ensures((v, &c.deleted), Ok(first)) &&
                writer.ensures((first, &c.replaced), result);
            if result is Ok {
                let out = result->Ok_0@;
                let start = id@.len() as int;
                let end = first@.len() as int;
                let s = out.skip(start);
                assert(first@.take(start) == id@);
                assert(out.take(end) == first@);
                assert(out.take(start) =~= id@);
                assert(s.take(end-start) =~= first@.skip(start));
                assert(s.skip(end-start) =~= out.skip(end));
                assert(encode::frame(s.take(end-start), a@));
                assert(encode::frame(s.skip(end-start), b@));
                assert(paired(s, a@, b@));
                assert forall|u: Seq<u64>| #[trigger] stream::trimmed(c.deleted@, u) implies u == a@ by {
                    unique(c.deleted@, u, a@);
                }
                assert forall|u: Seq<u64>| #[trigger] stream::trimmed(c.replaced@, u) implies u == b@ by {
                    unique(c.replaced@, u, b@);
                }
            }
        }
    }
    result
}

spec fn geometry(w: Seq<u64>) -> bool {
    &&& w.len() == (stream::bits(w) + 63) / 64
    &&& stream::bits(w) % 64 == 0 || w.last() >> (stream::bits(w) % 64) == 0
}

fn checked_length(w: &[u64]) -> (r: Option<u32>)
    requires w.len() == 0 || w@.last() != 0,
    ensures r is Some <==> stream::bits(w@) <= u32::MAX,
        r is Some ==> geometry(w@) && r->Some_0 == stream::bits(w@),
{
    let bits = stream::length(w)?;
    if bits % 64 != 0 {
        assert(bits % 64 == bits - (w.len() - 1) * 64);
    }
    Some(bits)
}

spec fn decoded(s: Seq<u8>, limit: usize, result: Result<(Vec<u64>, &[u8]), ()>) -> bool {
    &&& result is Ok <==> decode::accepted(s, limit)
    &&& result is Ok ==> result->Ok_0.0@ == decode::unpack(s.subrange(8, decode::end(s))) &&
        result->Ok_0.1@ == s.skip(decode::end(s) + 4)
}

proof fn one(s: Seq<u8>, tail: Seq<u8>, words: Seq<u64>, limit: usize)
    requires encode::frame(s, words), geometry(words),
    ensures decode::accepted(s + tail, limit) <==> stream::bits(words) <= limit,
        stream::bits(words) <= limit ==> (s + tail).skip(decode::end(s + tail) + 4) == tail &&
            decode::unpack((s + tail).subrange(8, decode::end(s + tail))) == words,
{
    if stream::bits(words) <= limit {
        followed_by(s, tail, words, limit);
    } else {
        assert(frame::be(s + tail, 0) == frame::be(s, 0));
    }
}

fn read_pair<'a>(input: &'a [u8], limit: usize, trailer: impl Fn([u8; 4]) -> u32 + Copy,
    read: impl Fn(&[u8]) -> Option<u64> + Copy,
    Ghost(a): Ghost<Seq<u64>>, Ghost(b): Ghost<Seq<u64>>, Ghost(extra): Ghost<Seq<u8>>)
    -> (r: Result<Option<(Vec<u64>, Vec<u64>)>, ()>)
    requires geometry(a), geometry(b),
        exists|s: Seq<u8>| #[trigger] paired(s, a, b) && input@ == s + extra,
        forall|v: [u8; 4]| #[trigger] trailer.requires((v,)),
        forall|v: [u8; 4], n: u32| #[trigger] trailer.ensures((v,), n) ==> frame::be(v@, 0) == n,
        forall|s: &[u8]| s@.len() == 8 ==> #[trigger] read.requires((s,)), expand::exact(read),
    ensures r is Ok <==> stream::bits(a) <= limit && stream::bits(b) <= limit,
        r is Ok ==> (r->Ok_0 is Some <==> extra.len() == 0),
        r matches Ok(Some((x, y))) ==> x@ == a && y@ == b,
{
    let reader = |data: &'a [u8]| -> (res: Result<(Vec<u64>, &'a [u8]), ()>)
        ensures decoded(data@, limit, res),
    {
        let _ = data.len();
        let mut rest = data;
        match decode::bitmap(&mut rest, limit, trailer, read) {
            Some(words) => Ok((words, rest)),
            None => Err(()),
        }
    };
    let result = link::maps(input, reader);
    proof {
        let s = choose|s: Seq<u8>| #[trigger] paired(s, a, b) && input@ == s + extra;
        let i = choose|i: int| 0 < i < s.len() && #[trigger] encode::frame(s.take(i), a) && encode::frame(s.skip(i), b);
        let tail = s.skip(i) + extra;
        one(s.take(i), tail, a, limit);
        one(s.skip(i), extra, b, limit);
        assert(input@ =~= s.take(i) + tail);
        if stream::bits(a) <= limit {
            assert(!reader.ensures((input,), Err(())));
            let (deleted, rest) = choose|d: Vec<u64>, t: &[u8]| #[trigger] reader.ensures((input,), Ok((d, t))) && (
                (result is Err && reader.ensures((t,), Err(()))) ||
                exists|replaced: Vec<u64>, end: &[u8]| #[trigger] reader.ensures((t,), Ok((replaced, end))) &&
                    result == Ok(if end@.len() == 0 { Some((d, replaced)) } else { None }));
            assert(deleted@ == a && rest@ == tail);
            if stream::bits(b) <= limit {
                assert(!reader.ensures((rest,), Err(())));
            }
        }
    }
    result
}

proof fn membership(words: Seq<u64>, trimmed: Seq<u64>, pos: usize)
    requires stream::trimmed(words, trimmed),
    ensures slot::present(words, pos) == slot::present(trimmed, pos),
{
    let i = pos as int / 64;
    if i < trimmed.len() {
        assert(words[i] == trimmed[i]);
    } else if i < words.len() {
        assert(words[i] == 0);
        assert(0u64 & (1u64 << (pos % 64)) == 0) by (bit_vector);
    }
}

fn split_round_trip(id: &[u8], c: &delta::Changes, limit: usize, pos: usize, extra: &[u8],
    field: impl Fn(u32) -> [u8; 4] + Copy, bytes: impl Fn(u64) -> [u8; 8] + Copy,
    trailer: impl Fn([u8; 4]) -> u32 + Copy, read: impl Fn(&[u8]) -> Option<u64> + Copy)
    requires forall|w: u64| #[trigger] bytes.requires((w,)),
        forall|w: u64, b: [u8; 8]| #[trigger] bytes.ensures((w,), b) ==> expand::value(b@) == w,
        forall|n: u32| #[trigger] field.requires((n,)),
        forall|n: u32, b: [u8; 4]| #[trigger] field.ensures((n,), b) ==> frame::be(b@, 0) == n,
        forall|v: [u8; 4]| #[trigger] trailer.requires((v,)),
        forall|v: [u8; 4], n: u32| #[trigger] trailer.ensures((v,), n) ==> frame::be(v@, 0) == n,
        forall|s: &[u8]| s@.len() == 8 ==> #[trigger] read.requires((s,)), expand::exact(read),
{
    let a = stream::trim(&c.deleted);
    let b = stream::trim(&c.replaced);
    let na = checked_length(a);
    let nb = checked_length(b);
    let written = write_pair(id, c, field, bytes);
    assert(written is Ok <==> na is Some && nb is Some);
    let Ok(mut payload) = written else { return };
    let ghost maps = payload@.skip(id@.len() as int);
    assert(paired(maps, a@, b@));
    payload.extend_from_slice(extra);
    let (stored, input) = link::parts(&payload, id.len()).unwrap();
    assert(stored@ =~= id@);
    assert(input@ =~= maps + extra@);
    let result = read_pair(input, limit, trailer, read, Ghost(a@), Ghost(b@), Ghost(extra@));
    assert(result is Ok <==> stream::bits(a@) <= limit && stream::bits(b@) <= limit);
    assert(result matches Ok(Some(_)) <==> stream::bits(a@) <= limit && stream::bits(b@) <= limit && extra@.len() == 0);
    if let Ok(Some((deleted, replaced))) = result {
        assert(deleted@ == a@ && replaced@ == b@);
        proof {
            membership(c.deleted@, a@, pos);
            membership(c.replaced@, b@, pos);
        }
        let before = slot::action(&c.deleted, &c.replaced, pos);
        let after = slot::action(&deleted, &replaced, pos);
        assert(before == after);
    }
}

proof fn payload(s: Seq<u8>, token: Seq<u8>, words: Seq<u64>, count: usize)
    requires fsmn_write::wire(s, token, words),
        forall|i: int| 0 <= i < token.len() ==> #[trigger] token[i] != 0,
        stream::bits(words) <= count, words.len() == (stream::bits(words) + 63) / 64,
        stream::bits(words) % 64 == 0 || words.last() >> (stream::bits(words) % 64) == 0,
    ensures ({
        let at = 5 + token.len() as int;
        let p = s.skip(8);
        let body = p.skip(at + 4);
        &&& frame::be(p, 0) == 2
        &&& fsmn::valid(p, at, count)
        &&& p.subrange(4, at-1) == token
        &&& decode::unpack(body.subrange(8, decode::end(body))) == words
    }),
{
    let at = 5 + token.len() as int;
    let p = s.skip(8);
    let body = p.skip(at + 4);
    assert(frame::be(p, 0) == frame::be(s, 8));
    assert(p.subrange(4, at-1) =~= token);
    assert(p.skip(4)[at-5] == 0);
    assert forall|i: int| 0 <= i < token.len() implies #[trigger] p.skip(4)[i] != 0 by {
        assert(p.skip(4)[i] == p.subrange(4, at-1)[i]);
    }
    assert(frame::be(p, at) == frame::be(s, at+8));
    assert(body =~= s.skip(at + 12));
    followed_by(body, Seq::empty(), words, count);
    assert(body + Seq::empty() =~= body);
}

fn recover(data: &[u8], token: &[u8], words: &[u64], count: usize,
    find: impl Fn(&[u8]) -> Option<usize>, trailer: impl Fn([u8; 4]) -> u32,
    read: impl Fn(&[u8]) -> Option<u64>) -> (out: Vec<u64>)
    requires fsmn::valid(data@, 5 + token.len() as int, count),
        data@.subrange(4, 4 + token.len() as int) == token@,
        frame::be(data@, 0) == 2,
        ({ let b = data@.skip(9 + token.len() as int);
           decode::unpack(b.subrange(8, decode::end(b))) == words@ }),
        forall|b: [u8; 4]| #[trigger] trailer.requires((b,)),
        forall|b: [u8; 4], n: u32| #[trigger] trailer.ensures((b,), n) ==> frame::be(b@, 0) == n,
        forall|s: &[u8]| s@.len() == 8 ==> #[trigger] read.requires((s,)), expand::exact(read), fsmn::search(find),
    ensures out@ == words@,
{
    let result = fsmn::parse(data, count, find, trailer, read);
    assert(result is Ok);
    let (t, decoded) = result.ok().unwrap();
    assert(decoded@ == words@);
    assert(match t { fsmn::Token::Opaque(b) => b@ == token@, _ => false });
    decoded
}

// Exercise the production writer and reader for any baseline token and
// representable dirty bitmap, with an arbitrary pre-existing output prefix.
fn monitor<'a>(out: &'a mut Vec<u8>, token: &[u8], dirty: &[u64], count: usize, around: splice_table::Around,
    field: impl Fn(u32) -> [u8; 4] + Copy, bytes: impl Fn(u64) -> [u8; 8],
    find: impl Fn(&[u8]) -> Option<usize>, trailer: impl Fn([u8; 4]) -> u32,
    read: impl Fn(&[u8]) -> Option<u64>) -> (decoded: (Vec<u64>, Option<&'a [u8]>))
    requires splice_table::valid(old(out)@, around),
        token.len() <= 65535, forall|i: int| 0 <= i < token.len() ==> #[trigger] token@[i] != 0,
        forall|w: Seq<u64>| #[trigger] stream::trimmed(dirty@, w) ==>
            stream::bits(w) <= u32::MAX && stream::bits(w) <= count,
        forall|w: u64| #[trigger] bytes.requires((w,)),
        forall|w: u64, b: [u8; 8]| #[trigger] bytes.ensures((w,), b) ==> expand::value(b@) == w,
        forall|n: u32| #[trigger] field.requires((n,)),
        forall|n: u32, b: [u8; 4]| #[trigger] field.ensures((n,), b) ==> frame::be(b@, 0) == n,
        forall|b: [u8; 4]| #[trigger] trailer.requires((b,)),
        forall|b: [u8; 4], n: u32| #[trigger] trailer.ensures((b,), n) ==> frame::be(b@, 0) == n,
        forall|s: &[u8]| s@.len() == 8 ==> #[trigger] read.requires((s,)), expand::exact(read), fsmn::search(find),
    ensures stream::trimmed(dirty@, decoded.0@),
        splice_table::selected(old(out)@, around.cut, decoded.1),
        splice_table::choice(old(out)@, around, decoded.1),
{
    let words = stream::trim(dirty);
    let bits = stream::length(words).unwrap();
    let base = out.len();
    let written = fsmn_write::write(out, token, dirty, field, bytes);
    proof {
        let s = out@.skip(base as int);
        let w = choose|w: Seq<u64>| #[trigger] stream::trimmed(dirty@, w) &&
            (written is Some ==> fsmn_write::wire(s, token@, w)) &&
            (written is None ==> fsmn_write::oversized(token@, w));
        unique(dirty@, w, words@);
        if bits % 64 != 0 { assert(bits % 64 == bits - (words.len() - 1) * 64); }
        assert(w.len() == (bits + 63) / 64);
        assert(!fsmn_write::oversized(token@, w));
        assert(written is Some);
        payload(s, token@, w, count);
    }
    let ghost wire = out@.skip(base as int);
    let (data, index) = splice_table::select(out, base, around);
    assert(data@ == wire.skip(8));
    assert(fsmn::valid(data@, 5 + token.len() as int, count));
    (recover(data, token, words, count, find, trailer, read), index)
}
}
