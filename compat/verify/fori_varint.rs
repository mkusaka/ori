//! F18: index v4 and untracked-cache varints.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/varint.rs"]
mod varint;
use varint::{encoded, parse};
use vstd::prelude::*;

verus! {
proof fn inverse(n: int, flag: int, tail: Seq<u8>)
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

spec fn prefix(acc: int) -> Seq<u8> {
    if acc == 0 { Seq::empty() } else { encoded(acc - 1, 128) }
}

// Conversely, every successfully consumed prefix is the canonical encoding.
proof fn canonical(s: Seq<u8>, acc: int, n: usize, rest: Seq<u8>)
    requires 0 <= acc <= usize::MAX, parse(s, acc) == (Some(n), rest),
    ensures prefix(acc) + s == encoded(n as int, 0) + rest, rest.len() < s.len(),
    decreases s.len(),
{
    reveal_with_fuel(parse, 2);
    reveal_with_fuel(encoded, 2);
    let b = s[0];
    let value = acc * 128 + b as int % 128;
    let tail = s.skip(1);
    assert(value / 128 == acc);
    assert(prefix(acc) + s =~= prefix(acc).push(b) + tail);
    if b < 128 {
        assert(encoded(value, 0) == prefix(acc).push(b));
    } else {
        assert(encoded(value, 128) == prefix(acc).push(b));
        canonical(tail, value + 1, n, rest);
    }
}

fn accepted(input: &[u8]) {
    let mut data = input;
    if let Some(n) = varint::decode(&mut data) {
        proof { canonical(input@, 0, n, data@); }
        let mut bytes = Vec::new();
        varint::encode(&mut bytes, n, 0);
        assert(data@.len() < input@.len());
        assert(bytes@ + data@ =~= input@);
    }
}

fn unfinished(n: usize) {
    let mut buffer = Vec::new();
    varint::encode(&mut buffer, n, 128);
    assert(buffer@ =~= encoded(n as int, 128) + Seq::empty());
    let mut data = buffer.as_slice();
    let read = varint::decode(&mut data);
    proof { inverse(n as int, 128, Seq::empty()); }
    assert(read is None && data@.len() == 0);
}

fn bias_overflow(tail: &[u8]) {
    let mut buffer = Vec::new();
    varint::encode(&mut buffer, usize::MAX, 128);
    assert(buffer@ =~= encoded(usize::MAX as int, 128));
    buffer.extend_from_slice(tail);
    assert(buffer@ == encoded(usize::MAX as int, 128) + tail@);
    let mut data = buffer.as_slice();
    let read = varint::decode(&mut data);
    proof { inverse(usize::MAX as int, 128, tail@); }
    assert(read is None && data@ == tail@);
}

fn multiplication_overflow(n: usize, byte: u8, tail: &[u8])
    requires usize::MAX / 128 <= n < usize::MAX,
{
    let mut buffer = Vec::new();
    varint::encode(&mut buffer, n, 128);
    buffer.push(byte);
    buffer.extend_from_slice(tail);
    assert(buffer@ =~= encoded(n as int, 128) + (seq![byte] + tail@));
    let mut data = buffer.as_slice();
    let read = varint::decode(&mut data);
    proof {
        inverse(n as int, 128, seq![byte] + tail@);
        assert((seq![byte] + tail@).skip(1) =~= tail@);
        reveal_with_fuel(parse, 2);
    }
    assert(read is None && data@ == tail@);
}

fn round_trip(n: usize, tail: &[u8]) {
    let mut buffer = Vec::new();
    varint::encode(&mut buffer, n, 0);
    assert(buffer@ =~= encoded(n as int, 0));
    buffer.extend_from_slice(tail);
    assert(buffer@ == encoded(n as int, 0) + tail@);
    let mut data = buffer.as_slice();
    let read = varint::decode(&mut data);
    proof { inverse(n as int, 0, tail@); }
    assert(read == Some(n));
    assert(data@ == tail@);
}
}
