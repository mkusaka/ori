//! F60: serialization of split and monitor bitmaps.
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
use vstd::prelude::*;
verus! {
// Walk the writer's groups in the same direction as the independent reader.
proof fn fits(bytes: Seq<u8>, before: Seq<u64>, words: Seq<u64>, offset: int,
    previous: int, last: usize, bits: usize)
    requires encode::encoded(bytes, words, offset, last as int),
        before.len() + words.len() == (bits + 63) / 64,
        bits % 64 == 0 || (before + words).last() >> (bits % 64) == 0,
    ensures expand::fits(bytes, before, offset, previous, bits, last),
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
}
