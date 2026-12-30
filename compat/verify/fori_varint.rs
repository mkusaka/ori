//! F18: biased varints. F42/F71: compressed index v4 names.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/compress.rs"]
mod compress;
#[path = "../../crates/fori/index/src/layout/compressed.rs"]
mod compressed;
#[path = "../../crates/fori/index/src/layout/name.rs"]
mod name;
#[path = "../../crates/fori/index/src/varint.rs"]
mod varint;
mod varint_inverse;
use varint_inverse::inverse;
use varint::{encoded, parse};
use vstd::prelude::*;

verus! {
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

// No longer common prefix can encode the path with fewer suffix bytes.
proof fn maximal(previous: Seq<u8>, path: Seq<u8>, n: int)
    requires compress::shared(previous, path, false, n),
    ensures forall|k: int| 0 <= k <= previous.len() && k <= path.len() &&
        #[trigger] previous.take(k) == path.take(k) ==> k <= n,
{
    assert forall|k: int| 0 <= k <= previous.len() && k <= path.len() &&
        #[trigger] previous.take(k) == path.take(k) implies k <= n by {
        if k > n {
            assert(previous.take(k)[n] == previous[n]);
            assert(path.take(k)[n] == path[n]);
        }
    }
}

// An executable instance of the first-NUL contract supplied by memchr.
fn find(s: &[u8]) -> (r: Option<usize>)
    ensures compressed::first(s@, r),
{
    let mut i = 0;
    while i < s.len()
        invariant i <= s@.len(), forall|j: int| 0 <= j < i ==> #[trigger] s@[j] != 0,
        decreases s@.len() - i,
    {
        if s[i] == 0 { return Some(i); }
        i += 1;
    }
    None
}

fn missing(strip: usize, previous: usize, suffix: &[u8], used: usize, limit: usize, expected: usize)
    requires used <= limit, forall|i: int| 0 <= i < suffix@.len() ==> suffix@[i] != 0,
{
    let mut bytes = Vec::new();
    varint::encode(&mut bytes, strip, 0);
    bytes.extend_from_slice(suffix);
    assert(bytes@ =~= encoded(strip as int, 0) + suffix@);
    proof { inverse(strip as int, 0, suffix@); }
    let mut data = bytes.as_slice();
    let result = compressed::read(&mut data, used, previous, limit, expected, find);
    proof { compressed::unique(suffix@, None); }
    assert(result == Err(name::Failure::Invalid));
    assert(data@ == suffix@);
}

fn excessive(strip: usize, previous: usize, rest: &[u8], used: usize, limit: usize, expected: usize)
    requires previous < strip, used <= limit,
{
    let mut bytes = Vec::new();
    varint::encode(&mut bytes, strip, 0);
    bytes.extend_from_slice(rest);
    assert(bytes@ =~= encoded(strip as int, 0) + rest@);
    proof { inverse(strip as int, 0, rest@); }
    let mut data = bytes.as_slice();
    let result = compressed::read(&mut data, used, previous, limit, expected, find);
    assert(result == Err(name::Failure::Invalid));
    assert(data@ == rest@);
}

fn compressed(arena: &[u8], previous: &[u8], path: &[u8], restart: bool, rest: &[u8], limit: usize,
    declared: usize)
    requires previous@.len() <= arena@.len() <= limit,
        arena@.skip(arena@.len() - previous@.len()) == previous@,
        forall|i: int| 0 <= i < path@.len() ==> path@[i] != 0,
{
    let mut bytes = Vec::new();
    let written = compress::write(&mut bytes, previous, path, restart);
    assert(written is Some);
    let ghost n = choose|n: int| #[trigger] compress::shared(previous@, path@, restart, n) &&
        bytes@ == (Seq::empty() + encoded(previous@.len() - n, 0) + path@.skip(n)).push(0);
    proof { if !restart { maximal(previous@, path@, n); } }
    let ghost suffix = path@.skip(n);
    bytes.extend_from_slice(rest);
    let mut data = bytes.as_slice();
    let strip = varint::decode(&mut data);
    proof {
        let tail = suffix.push(0) + rest@;
        assert(bytes@ =~= encoded(previous@.len() - n, 0) + tail);
        inverse(previous@.len() - n, 0, tail);
    }
    assert(strip is Some);
    let keep = previous.len() - strip.unwrap();
    assert(keep == n);
    assert(!restart || keep == 0);
    assert(data@[suffix.len() as int] == 0);
    assert forall|i: int| 0 <= i < suffix.len() implies data@[i] != 0 by {
        assert(data@[i] == path@[n + i]);
    }
    assert(data@.skip(suffix.len() as int + 1) =~= rest@);
    let len = path.len() - keep;
    let used = arena.len();
    proof { compressed::unique(data@, Some(len)); }
    let mut cursor = bytes.as_slice();
    let expected = path.len().min(4095);
    if declared != expected {
        let mut wrong = bytes.as_slice();
        let mismatch = compressed::read(&mut wrong, used, previous.len(), limit, declared, find);
        assert(wrong@ == rest@);
        assert(mismatch is Err);
        assert(mismatch == Err(name::Failure::Limit) <==> used + path@.len() > limit);
        proof {
            if used + path@.len() <= limit {
                match mismatch { Err(name::Failure::Invalid) => {}, _ => assert(false) }
            }
        }
    }
    let plan = compressed::read(&mut cursor, used, previous.len(), limit, expected, find);
    assert(cursor@ == rest@);
    assert(plan is Ok <==> used + path@.len() <= limit);
    assert(plan == Err(name::Failure::Limit) <==> used + path@.len() > limit);
    if let Ok(parts) = plan {
        assert(parts.prefix.start == used - previous@.len());
        assert(parts.prefix.end - parts.prefix.start == n);
        assert(parts.len == path@.len());
        let prefix = name::path(arena, parts.prefix.start, keep);
        assert(prefix is Some);
        assert(prefix->Some_0@ =~= previous@.take(n));
        assert(parts.suffix@ == data@.take(len as int));
        assert(prefix->Some_0@ + parts.suffix@ =~= path@);
        assert(arena@.subrange(parts.prefix.start as int, parts.prefix.end as int) + parts.suffix@ =~= path@);
    }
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
