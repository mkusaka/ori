//! The v4 strip count consumes only its own biased groups, not the suffix.
use super::varint::{encoded, parse};
use vstd::prelude::*;

verus! {
pub(super) proof fn inverse(n: int, flag: int, tail: Seq<u8>)
    requires 0 <= n <= usize::MAX, flag == 0 || flag == 128,
    ensures parse(encoded(n, flag) + tail, 0) == if flag == 0 {
        (Some(n as usize), tail)
    } else if n == usize::MAX {
        (None, tail)
    } else {
        parse(tail, n + 1)
    },
    decreases n,
{
    reveal_with_fuel(encoded, 2);
    let b = (n % 128 + flag) as u8;
    let last = seq![b] + tail;
    if n >= 128 {
        inverse(n / 128 - 1, 128, last);
        assert(encoded(n, flag) + tail =~= encoded(n / 128 - 1, 128) + last);
    } else {
        assert(encoded(n, flag) + tail =~= last);
    }
    assert(last.skip(1) =~= tail);
    assert(n / 128 * 128 + b as int % 128 == n);
    reveal_with_fuel(parse, 2);
    assert(parse(encoded(n, flag) + tail, 0) == parse(last, n / 128));
}
}
