//! Limits on the optimized code of small functions that run for every object name.
//! They count instructions in the code, not executed ones (bench/count.py counts those).
//! Larger functions do not belong here: inlining doubles their size after unrelated changes.
use fori_core::{HashKind, Id, Sha1, Sha256};
use ir_assert::assert_ir;
use std::cmp::Ordering;

fn same<H: HashKind>(a: &Id<H>, b: &Id<H>) -> bool {
    a == b
}
fn order<H: HashKind>(a: &Id<H>, b: &Id<H>) -> Ordering {
    a.cmp(b)
}
fn from_bytes<H: HashKind>(bytes: &[u8]) -> Option<Id<H>> {
    Id::from_bytes(bytes)
}
fn from_hex<H: HashKind>(digits: &[u8]) -> Option<Id<H>> {
    Id::from_hex(digits)
}

#[test]
fn object_names_need_no_calls_and_cannot_panic() {
    assert_ir!(no_panic & calls.len().eq(0) & instructions.len().le(30), same::<Sha1>, same::<Sha256>);
    // One call: x86-64 keeps the memcmp that other targets open-code at this stage.
    assert_ir!(no_panic & calls.len().le(1) & instructions.len().le(45), order::<Sha1>, order::<Sha256>);
    assert_ir!(no_panic & calls.len().eq(0) & instructions.len().le(12), from_bytes::<Sha1>, from_bytes::<Sha256>);
    assert_ir!(no_panic & calls.len().eq(0), from_hex::<Sha1>, from_hex::<Sha256>);
}
