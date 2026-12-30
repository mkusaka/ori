//! F41: on-disk index flag words and in-memory monitor state.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/flags.rs"]
mod flags;
#[path = "../../crates/fori/index/src/layout/validate.rs"]
mod validate;
use flags::Flags;
use vstd::prelude::*;

verus! {
fn round_trip(input: Flags, stage: u8, len: usize, monitor: bool)
    requires stage <= 3,
{
    let (bits, extra) = input.encode(stage, len);
    let extended = flags::extended(bits);
    assert(extended == (input.skip_worktree || input.intent_to_add));
    let stored = if extended { extra } else { 0 };
    let ok = flags::supported(stored);
    assert(ok);
    let decoded = flags::decode(bits, stored, monitor);
    assert(decoded.assume_valid == input.assume_valid);
    assert(decoded.skip_worktree == input.skip_worktree);
    assert(decoded.intent_to_add == input.intent_to_add);
    assert(decoded.fsmonitor_valid == monitor);
    let actual = validate::stage(bits);
    let expected = flags::expected(bits);
    assert(actual == stage);
    assert(expected == if len < 4095 { len } else { 4095usize });
}

// A reader may encounter a redundant all-zero extension. Only that marker
// can disappear when re-encoding a supported pair of words.
fn canonical(bits: u16, extra: u16, monitor: bool) {
    let extended = flags::extended(bits);
    if !extended && extra != 0 { return; }
    if !flags::supported(extra) { return; }
    let flags = flags::decode(bits, extra, monitor);
    let stage = validate::stage(bits);
    let len = flags::expected(bits);
    let (a, b) = flags.encode(stage, len);
    proof {
        assert(bits & 4095 <= 4095u16) by (bit_vector);
        assert(a & 4095 == bits & 4095);
        assert(b == extra) by (bit_vector)
            requires b & 0x9fff == 0, extra & 0x9fff == 0,
                (b & 0x4000 != 0) == (extra & 0x4000 != 0),
                (b & 0x2000 != 0) == (extra & 0x2000 != 0);
        assert(a == if extra == 0 { bits & 0xbfff } else { bits }) by (bit_vector)
            requires (a & 0x8000 != 0) == (bits & 0x8000 != 0),
                (a & 0x4000 != 0) == (extra != 0), extra != 0 ==> bits & 0x4000 != 0,
                (a >> 12) & 3 == (bits >> 12) & 3, a & 4095 == bits & 4095;
    }
}

fn reserved(extra: u16) {
    let accepted = flags::supported(extra);
    assert((extra & 0x9fff == 0) == (extra == 0 || extra == 0x2000 || extra == 0x4000 || extra == 0x6000)) by (bit_vector);
    assert(accepted <==> extra == 0 || extra == 0x2000 || extra == 0x4000 || extra == 0x6000);
}
}
