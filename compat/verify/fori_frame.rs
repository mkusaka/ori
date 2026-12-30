//! F32: EWAH frame and marker boundaries in index extensions.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/bitmap/frame.rs"]
mod frame;
#[path = "../../crates/fori/index/src/bitmap/marker.rs"]
mod marker;
use vstd::prelude::*;

verus! {
fn output(mut data: &[u8], limit: usize)
    requires data@.len() <= usize::MAX,
{
    let Some(f) = frame::read(&mut data, limit) else { return };
    let cap = marker::capacity(f.bits);
    assert(cap <= (limit as int + 63) / 64);
    assert(f.encoded@.len() == 8 * f.words);
    let (_, rest) = f.encoded.split_at(8);
    assert(rest@.len() == 8 * (f.words - 1));
}

fn consecutive(input: &[u8], limit: usize)
    requires input@.len() <= usize::MAX, frame::valid(input@, limit),
        frame::valid(input@.skip(12 + 8 * frame::be(input@, 4)), limit),
{
    let mut rest = input;
    let Some(a) = frame::read(&mut rest, limit) else { assert(false); return };
    let Some(b) = frame::read(&mut rest, limit) else { assert(false); return };
    proof {
        let start = 12 + 8 * a.words;
        let end = start + 12 + 8 * b.words;
        assert(b.encoded@ =~= input@.subrange(start + 8, end - 4));
        assert(rest@ =~= input@.skip(end));
        assert(input@.take(end) + rest@ =~= input@);
    }
}

// The last marker is a word offset, not a byte offset. Its identity is
// checked after walking the stream, not assumed by the frame reader.
fn trailer(mut input: &[u8], limit: usize, remaining: usize, decoded: &[u64], last: usize)
    requires input@.len() <= usize::MAX,
        frame::valid(input@, limit) ==> last == frame::be(input@, 8 + 8 * frame::be(input@, 4)),
{
    let Some(f) = frame::read(&mut input, limit) else { return };
    if remaining == 0 || remaining > f.encoded.len() || remaining % 8 != 0 { return }
    let position = f.words - remaining / 8;
    assert(last == frame::be(f.last@, 0));
    let accepted = marker::complete(position, last, decoded, f.bits);
    assert(position < f.words);
    assert(accepted ==> last < f.words && 8 * last + remaining == f.encoded@.len());
    assert(accepted ==> decoded@.len() <= (limit as int + 63) / 64);
}

fn truncated(input: &[u8], limit: usize)
    requires 8 <= input@.len() <= usize::MAX, frame::be(input@, 0) <= limit, frame::be(input@, 4) > 0,
        8 + 8 * frame::be(input@, 4) <= input@.len() < 12 + 8 * frame::be(input@, 4),
{
    let mut rest = input;
    let result = frame::read(&mut rest, limit);
    assert(result is None);
    assert(rest@.len() < 4);
}
}
