//! F26: consistency of row admission, stage search and directory spans.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/layout/validate.rs"]
mod validate;
#[path = "../../crates/fori/index/src/layout/bounds.rs"]
mod bounds;
use std::cmp::Ordering;
use validate::Failure;
use vstd::prelude::*;

verus! {
fn consecutive(order: Ordering, first: u16, second: u16) {
    let a = validate::stage(first);
    let b = validate::stage(second);
    let accepted = validate::ordered(order, Some(first), second);
    let before = bounds::before(order, a, b);
    assert(accepted == (before && (order != Ordering::Equal || a != 0)));
    assert(accepted && order == Ordering::Equal ==> 1 <= a < b <= 3);
}

fn conflicts(first: u16, second: u16, third: u16, fourth: u16) {
    let a = validate::stage(first);
    let b = validate::stage(second);
    let c = validate::stage(third);
    if validate::ordered(Ordering::Equal, Some(first), second) && validate::ordered(Ordering::Equal, Some(second), third) {
        assert(a == 1 && b == 2 && c == 3);
        let d = validate::stage(fourth);
        assert(d <= c);
        let more = validate::ordered(Ordering::Equal, Some(third), fourth);
        assert(!more);
    }
}

fn collapsed(flags: u16, extra: u16, slash: bool, next: u16) {
    let stage = validate::stage(flags);
    let row = validate::sparse(0o040000, extra, stage, slash);
    if let Some(is_sparse) = row {
        assert(is_sparse && slash && extra & 0x4000 != 0);
        assert((flags >> 12) & 3 == 0);
        let same = validate::ordered(Ordering::Equal, Some(flags), next);
        assert(!same);
    }
}

fn suffix(base: usize, offset: usize, len: usize, depth: usize, byte: u8)
    requires offset < len, base + len <= u32::MAX, byte == 0 || byte == 47,
{
    let at = base + offset;
    let result = validate::separator(base, at, byte, depth);
    assert(result == Err(Failure::Invalid) <==> offset == 0 || byte == 0);
    if let Ok(next) = result {
        assert(depth < 128 && byte == 47 && offset > 0);
        assert(base < next <= base + len && next as u32 == next);
        if next < base + len {
            let duplicate = validate::separator(next, next, 47, depth + 1);
            assert(duplicate == Err(Failure::Invalid));
        }
    }
}

fn depth_limit(first: usize, second: usize)
    requires 0 < first, first + 1 < second < usize::MAX,
{
    let last = validate::separator(0, first, 47, 127);
    assert(last == Ok((first + 1) as usize));
    let excessive = validate::separator(first + 1, second, 47, 128);
    assert(excessive == Err(Failure::Depth));
}
}
