//! F16: delta header boundaries and values.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/odb/src/delta/header.rs"]
mod header;
use vstd::prelude::*;

verus! {
// Each payload survives in its own seven-bit slot, without a continuation bit.
proof fn digits(s: Seq<u8>, n: int)
    requires 0 < n <= 10, n <= s.len(), n == 10 ==> s[9] <= 1,
    ensures
        header::word(s, n) % 128 == s[0] as u64 % 128,
        header::word(s, n) / 128 == header::word(s.skip(1), n - 1),
    decreases n,
{
    let b = s[n - 1] as u64;
    if n == 1 {
        reveal_with_fuel(header::word, 2);
        assert((0u64 | ((b % 128u64) << 0)) == b % 128u64) by (bit_vector);
    } else {
        digits(s, n - 1);
        let x = header::word(s, n - 1);
        let k = (7 * (n - 1)) as u64;
        assert((x | ((b % 128u64) << k)) % 128u64 == x % 128u64) by (bit_vector)
            requires 7u64 <= k <= 63u64;
        assert((x | ((b % 128u64) << k)) / 128u64 == ((x / 128u64) | ((b % 128u64) << ((k - 7u64) as u64))))
            by (bit_vector) requires 7u64 <= k <= 56u64 || (k == 63u64 && b <= 1u64);
    }
}

// The first terminating byte fixes the exact boundary, including non-minimal encodings.
fn terminated(input: &[u8], last: usize)
    requires
        last < 10, last < input@.len(), header::continued(input@, last as int),
        input@[last as int] < 128, last == 9 ==> input@[9] <= 1,
{
    let mut rest = input;
    let size = header::size(&mut rest);
    let ghost n = input@.len() - rest@.len();
    assert(0 < n <= last ==> input@[n - 1] >= 128);
    assert(n == last + 1);
    assert(size == Some(header::word(input@, last + 1)));
    proof { digits(input@, last + 1); }
    assert((size->Some_0) % 128 == input@[0] as u64 % 128);
    assert((size->Some_0) / 128 == header::word(input@.skip(1), last as int));
    assert(rest@ == input@.skip(last + 1));
}

fn overflow(input: &[u8])
    requires input@.len() >= 10, header::continued(input@, 9), input@[9] > 1,
{
    let mut rest = input;
    let size = header::size(&mut rest);
    assert(size is None);
    assert(rest@ == input@.skip(10));
}

fn truncated(input: &[u8])
    requires input@.len() < 10, header::continued(input@, input@.len() as int),
{
    let mut rest = input;
    let size = header::size(&mut rest);
    assert(size is None && rest@.len() == 0);
}

fn pair(input: &[u8]) {
    let mut rest = input;
    let sizes = header::sizes(&mut rest);
    if let Some((source, target)) = sizes {
        let ghost middle = choose|m: Seq<u8>| #[trigger] header::read(input@, Some(source), m)
            && header::read(m, Some(target), rest@);
        assert(source == header::word(input@, input@.len() - middle.len()));
        assert(target == header::word(middle, middle.len() - rest@.len()));
        assert(2 <= input@.len() - rest@.len() <= 20);
        assert(input@.take(input@.len() - rest@.len()) + rest@ == input@);
    }
}
}
