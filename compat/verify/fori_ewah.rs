//! F60–61: serialization and exact recovery of split and monitor bitmaps.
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
}
