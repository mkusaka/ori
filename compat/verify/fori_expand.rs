//! F33: EWAH expansion over a bounded index frame.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/bitmap/expand.rs"]
mod expand;
#[path = "../../crates/fori/index/src/bitmap/frame.rs"]
mod frame;
#[path = "../../crates/fori/index/src/bitmap/marker.rs"]
mod marker;
use vstd::prelude::*;

verus! {
fn bounded(mut data: &[u8], limit: usize, last: usize, read: impl Fn(&[u8]) -> Option<u64>)
    requires data@.len() <= usize::MAX,
        forall|s: &[u8]| s@.len() == 8 ==> #[trigger] read.requires((s,)),
{
    let Some(f) = frame::read(&mut data, limit) else { return };
    let Some(out) = expand::expand(f.encoded, f.words, f.bits, last, read) else { return };
    assert(last < f.words);
    assert(out@.len() <= (limit as int + 63) / 64);
    assert(f.bits == 0 ==> out@.len() == 0);
    assert(expand::stream(read, f.encoded@, f.encoded@.len() as int, out@, last as int));
}

// Zero-length runs still consume a marker and move the final marker index.
fn empty(input: &[u8], words: usize)
    requires words > 0, input@.len() == words * 8,
{
    let result = expand::expand(input, words, 0, words - 1, |s: &[u8]| -> (r: Option<u64>)
        requires s@.len() == 8,
        ensures r == Some(0u64),
    { Some(0u64) });
    assert(result is Some && (result->Some_0)@.len() == 0);
}
}
