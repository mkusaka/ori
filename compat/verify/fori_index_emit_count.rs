#![allow(dead_code)]
#![feature(proc_macro_hygiene)]

#[path = "../../crates/fori/index/src/splice/cuts.rs"]
mod cuts;
#[path = "../../crates/fori/index/src/splice/plan.rs"]
mod plan;
#[path = "../../crates/fori/index/src/emit/output.rs"]
mod output;
#[path = "../../crates/fori/index/src/merge/range.rs"]
mod range;

use cuts::{Cut, gap, prefix};
use plan::Source;
use vstd::prelude::*;

verus! {

spec fn decode(word: Seq<u8>) -> u32 {
    ((word[0] as u32) << 24u32) | ((word[1] as u32) << 16u32) | ((word[2] as u32) << 8u32) | word[3] as u32
}

proof fn round_trip(n: u32)
    ensures decode(output::be(n)) == n,
{
    assert(((n >> 24u32) as u8 as u32) << 24u32 | ((n >> 16u32) as u8 as u32) << 16u32 |
        ((n >> 8u32) as u8 as u32) << 8u32 | n as u8 as u32 == n) by (bit_vector);
}

// The production compiler and header emitter agree on the same ordinal
// partition. The format's count check comes from Splice::assemble.
fn image_header<T: Copy>(edits: &[Cut<T>], len: usize, version: u32, out: &mut Vec<u8>) -> (ret: Option<usize>)
    requires
        forall|i: int| 0 <= i < edits.len() ==> (#[trigger] edits@[i]).range.start <= edits@[i].range.end <= len,
        len + edits.len() <= usize::MAX,
    ensures ({
        let p = gap(prefix(edits@, edits.len() as int), len);
        &&& ret is Some <==> p.1 <= u32::MAX
        &&& ret is Some ==> ret->Some_0 == p.1 && plan::valid(p.0, ret->Some_0) &&
            final(out)@ == old(out)@ + b"DIRC"@ +
                output::be(version) + output::be(ret->Some_0 as u32)
        &&& ret is Some ==> decode(final(out)@.skip(old(out)@.len() as int + 8)) == ret->Some_0
        &&& ret is None ==> final(out)@ == old(out)@
    }),
{
    let (_, count, _) = cuts::build(edits, len, |_s: &Source<T>| -> (ret: bool) ensures !ret { false })?;
    if count > u32::MAX as usize { return None; }
    output::header(out, version, count);
    proof {
        assert(out@.skip(old(out)@.len() as int + 8) =~= output::be(count as u32));
        round_trip(count as u32);
    }
    Some(count)
}

}
