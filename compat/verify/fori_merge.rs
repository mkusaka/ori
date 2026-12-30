//! F31: split index merge decisions and output accounting.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/split/merge.rs"]
mod merge;
#[path = "../../crates/fori/index/src/layout/bounds.rs"]
mod bounds;
#[path = "../../crates/fori/index/src/layout/validate.rs"]
mod validate;
use std::cmp::Ordering;
use vstd::prelude::*;

verus! {
fn search(order: Ordering, a: u8, b: u8) {
    let choice = merge::addition_first(order, a, b);
    let first = bounds::before(order, a, b);
    let reverse = match order {
        Ordering::Less => Ordering::Greater,
        Ordering::Greater => Ordering::Less,
        Ordering::Equal => Ordering::Equal,
    };
    let other = bounds::before(reverse, b, a);
    assert(first == (choice == Some(true)));
    assert(other == (choice == Some(false)));
    assert(choice is None <==> !first && !other);
}

// Equal paths may interleave distinct conflict stages. A merged stage and
// a conflict are not duplicates, but the final reader must still reject them.
fn stages(added: u16, base: u16) {
    let a = validate::stage(added);
    let b = validate::stage(base);
    let choice = merge::addition_first(Ordering::Equal, a, b);
    let ab = validate::ordered(Ordering::Equal, Some(added), base);
    let ba = validate::ordered(Ordering::Equal, Some(base), added);
    assert(ab == (choice == Some(true) && a > 0));
    assert(ba == (choice == Some(false) && b > 0));
    assert((ab || ba) <==> a != b && a > 0 && b > 0);
}

// Ranks preserve the native path order. Each successful choice extends a
// strictly increasing output while leaving the other head above the new row.
fn frontier(previous: u64, left: u32, right: u32, a: u8, b: u8)
    requires a <= 3, b <= 3, previous < 4 * left + a, previous < 4 * right + b,
{
    let order = if left < right { Ordering::Less } else if left > right { Ordering::Greater } else { Ordering::Equal };
    let pick = merge::addition_first(order, a, b);
    proof {
        let x = 4 * left + a;
        let y = 4 * right + b;
        match pick {
            Some(true) => assert(previous < x < y),
            Some(false) => assert(previous < y < x),
            None => assert(x == y),
        }
    }
}

fn append(version: u32, count: u32, intent: bool, skip: bool, more: bool)
    requires 2 <= version <= 4,
{
    let invalid = merge::header(version, count, true, intent, skip);
    assert(invalid is None);
    let Some((v, n)) = merge::header(version, count, false, intent, skip) else {
        assert(count == u32::MAX);
        return
    };
    assert(version <= v <= 4);
    assert(v == 4 <==> version == 4);
    let second = merge::header(v, n, false, false, more);
    assert(second is Some <==> count + 2 <= u32::MAX);
    if let Some((out, total)) = second {
        assert(total == count + 2);
        assert(out == 4 <==> version == 4);
        assert(out == 2 <==> version == 2 && !intent && !skip && !more);
        assert(v <= out <= 4);
    }
}
}
