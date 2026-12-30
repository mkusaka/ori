//! F60–61 and F63: exact recovery of split and monitor bitmaps and FSMN extensions.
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
mod extension;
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
    let bits = stream::length(words).unwrap() as usize;
    let ghost s = out@;
    out.extend_from_slice(suffix);
    let mut data = out.as_slice();
    proof {
        if bits <= limit {
            if bits % 64 != 0 {
                assert(bits % 64 == bits - (words.len() - 1) * 64);
            }
            followed_by(s, suffix@, words@, limit);
        } else {
            assert(frame::be(data@, 0) == frame::be(s, 0));
            assert(!decode::accepted(data@, limit));
        }
    }
    assert(data@ == s + suffix@);
    assert(decode::accepted(data@, limit) <==> bits <= limit);
    assert(bits <= limit ==> decode::unpack(data@.subrange(8, decode::end(data@))) == words@);
    let result = decode::bitmap(&mut data, limit, trailer, read);
    assert(bits <= limit ==> data@ == suffix@);
    assert(result is Some <==> bits <= limit);
    assert(result is Some ==> (result->Some_0)@ == words@);
    result
}

proof fn payload(s: Seq<u8>, token: Seq<u8>, words: Seq<u64>, count: usize)
    requires extension::wire(s, token, words),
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
    read: impl Fn(&[u8]) -> Option<u64>)
    requires fsmn::valid(data@, 5 + token.len() as int, count),
        data@.subrange(4, 4 + token.len() as int) == token@,
        frame::be(data@, 0) == 2,
        ({ let b = data@.skip(9 + token.len() as int);
           decode::unpack(b.subrange(8, decode::end(b))) == words@ }),
        forall|b: [u8; 4]| #[trigger] trailer.requires((b,)),
        forall|b: [u8; 4], n: u32| #[trigger] trailer.ensures((b,), n) ==> frame::be(b@, 0) == n,
        forall|s: &[u8]| s@.len() == 8 ==> #[trigger] read.requires((s,)), expand::exact(read), fsmn::search(find),
{
    let result = fsmn::parse(data, count, find, trailer, read);
    assert(result is Ok);
    let (t, decoded) = result.ok().unwrap();
    assert(decoded@ == words@);
    assert(match t { fsmn::Token::Opaque(b) => b@ == token@, _ => false });
}

// Exercise the production writer and reader for any baseline token and
// representable dirty bitmap, with an arbitrary pre-existing output prefix.
fn monitor(mut out: Vec<u8>, token: &[u8], dirty: &[u64], count: usize,
    field: impl Fn(u32) -> [u8; 4] + Copy, bytes: impl Fn(u64) -> [u8; 8],
    find: impl Fn(&[u8]) -> Option<usize>, trailer: impl Fn([u8; 4]) -> u32,
    read: impl Fn(&[u8]) -> Option<u64>)
    requires token.len() <= 65535, forall|i: int| 0 <= i < token.len() ==> #[trigger] token@[i] != 0,
        forall|w: Seq<u64>| #[trigger] stream::trimmed(dirty@, w) ==>
            stream::bits(w) <= u32::MAX && stream::bits(w) <= count,
        forall|w: u64| #[trigger] bytes.requires((w,)),
        forall|w: u64, b: [u8; 8]| #[trigger] bytes.ensures((w,), b) ==> expand::value(b@) == w,
        forall|n: u32| #[trigger] field.requires((n,)),
        forall|n: u32, b: [u8; 4]| #[trigger] field.ensures((n,), b) ==> frame::be(b@, 0) == n,
        forall|b: [u8; 4]| #[trigger] trailer.requires((b,)),
        forall|b: [u8; 4], n: u32| #[trigger] trailer.ensures((b,), n) ==> frame::be(b@, 0) == n,
        forall|s: &[u8]| s@.len() == 8 ==> #[trigger] read.requires((s,)), expand::exact(read), fsmn::search(find),
{
    let words = stream::trim(dirty);
    let bits = stream::length(words).unwrap();
    let base = out.len();
    let written = extension::write(&mut out, token, dirty, field, bytes);
    proof {
        let s = out@.skip(base as int);
        let w = choose|w: Seq<u64>| #[trigger] stream::trimmed(dirty@, w) &&
            (written is Some ==> extension::wire(s, token@, w)) &&
            (written is None ==> extension::oversized(token@, w));
        unique(dirty@, w, words@);
        if bits % 64 != 0 { assert(bits % 64 == bits - (words.len() - 1) * 64); }
        assert(w.len() == (bits + 63) / 64);
        assert(!extension::oversized(token@, w));
        assert(written is Some);
        payload(s, token@, w, count);
    }
    let end = out.len();
    assert(base + 8 <= end);
    let (_, data) = out.as_slice().split_at(base + 8);
    assert(data@ =~= out@.skip(base as int).skip(8));
    assert(fsmn::valid(data@, 5 + token.len() as int, count));
    recover(data, token, words, count, find, trailer, read);
}
}
