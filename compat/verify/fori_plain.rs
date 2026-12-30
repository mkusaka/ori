//! F46/F72: plain index path framing, length resolution and cursor effects.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/flags.rs"]
mod flags;
#[path = "../../crates/fori/index/src/layout/name.rs"]
mod name;
#[path = "../../crates/fori/index/src/plain.rs"]
mod plain;
#[path = "../../crates/fori/index/src/layout/uncompressed.rs"]
mod uncompressed;
#[path = "../../crates/fori/index/src/layout/compressed.rs"]
mod compressed;
#[path = "../../crates/fori/index/src/varint.rs"]
mod varint;
use vstd::prelude::*;

verus! {
fn sentinel(found: Option<usize>) {
    let result = plain::length(4095, || -> (r: Option<usize>) ensures r == found, { found });
    match found {
        Some(n) => {
            assert(result is Some <==> n >= 4095);
            assert(n >= 4095 ==> result == Some(n));
        },
        None => assert(result is None),
    }
}

// No earlier positive amount of padding could align this row.
proof fn minimal(end: int, pad: int)
    requires end >= 0, 1 <= pad <= 8, (end + pad) % 8 == 0,
    ensures forall|k: int| 0 < k < pad ==> #[trigger] ((end + k) % 8) != 0,
{
    assert forall|k: int| 0 < k < pad implies #[trigger] ((end + k) % 8) != 0 by {
        if (end + k) % 8 == 0 {
            assert((end + pad) / 8 > (end + k) / 8);
        }
    }
}

fn round_trip(out: &mut Vec<u8>, start: usize, path: &[u8], tail: &[u8], flags: flags::Flags, stage: u8)
    requires start <= old(out)@.len(), stage <= 3,
        forall|i: int| 0 <= i < path@.len() ==> path@[i] != 0,
{
    let begin = out.len();
    let header = begin - start;
    let (bits, _) = flags.encode(stage, path.len());
    plain::write(out, start, path);
    let next = out.len();
    assert((next - start) % 8 == 0);
    assert(begin + path@.len() < next <= begin + path@.len() + 8);
    assert(out@.take((begin + path@.len()) as int) == old(out)@ + path@);
    proof {
        minimal(header + path@.len(), next - begin - path@.len());
        assert(out@.take(begin as int) =~= old(out)@);
    }
    out.extend_from_slice(tail);
    let total = out.len();
    let (_, data) = out.as_slice().split_at(begin);
    assert(total == begin + data@.len());
    let len = path.len();
    assert forall|j: int| 0 <= j < len implies data@[j] == path@[j] by {
        assert(out@.take((begin + len) as int)[begin + j] == (old(out)@ + path@)[begin + j]);
    }
    assert(data@.take(len as int) =~= path@);
    assert(data@[len as int] == 0);
    assert forall|j: int| 0 <= j < len implies data@[j] != 0 by {
        assert(data@[j] == path@[j]);
    }
    let expected = flags::expected(bits);
    let mut cursor = data;
    let resolved = uncompressed::read(&mut cursor, expected, header, || -> (r: Option<usize>)
        requires expected == 4095,
        ensures r == Some(len),
        { Some(len) });
    assert(uncompressed::accepts(data@, expected, header, len));
    assert(resolved == Some(len));
    assert(cursor@ =~= tail@);
    let borrowed = name::path(data, 0, resolved.unwrap());
    assert(borrowed is Some && borrowed->Some_0@ == path@);
}

// Conversely, every accepted field reproduces the exact consumed bytes.
fn rewrite(out: &mut Vec<u8>, start: usize, input: &[u8], bits: u16, found: Option<usize>)
    requires start <= old(out)@.len(), old(out)@.len() + input@.len() <= usize::MAX,
        compressed::first(input@, found),
{
    let mut cursor = input;
    let expected = flags::expected(bits);
    assert(bits & 4095u16 <= 4095u16) by (bit_vector);
    let begin = out.len();
    let header = begin - start;
    let read = uncompressed::read(&mut cursor, expected, header, || -> (r: Option<usize>)
        requires expected == 4095,
        ensures r == found,
        { found });
    if let Some(len) = read {
        assert(uncompressed::accepts(input@, expected, header, len));
        assert(expected == if len < 4095 { len } else { 4095usize });
        let path = name::path(input, 0, len).unwrap();
        plain::write(out, start, path);
        proof {
            let end = uncompressed::end(header, len);
            assert(out@.len() == begin + end);
            assert(out@.take(begin as int) =~= old(out)@);
            assert forall|i: int| 0 <= i < end implies out@[begin+i] == input@[i] by {
                if i < len {
                    assert(out@.take(begin + len)[begin+i] == (old(out)@ + path@)[begin+i]);
                } else {
                    assert(input@[i] == 0);
                }
            }
            assert(out@.skip(begin as int) =~= input@.take(end));
            assert(out@.skip(begin as int) + cursor@ =~= input@);
        }
    } else {
        assert(cursor == input);
        assert(forall|len: usize| !#[trigger] uncompressed::accepts(input@, expected, header, len));
    }
}

// A sentinel cannot be satisfied by a missing or prematurely terminated name.
fn invalid_sentinel(input: &[u8], header: usize, found: Option<usize>)
    requires header + input@.len() <= usize::MAX, compressed::first(input@, found),
        found is None || found->Some_0 < 4095,
{
    let mut cursor = input;
    let read = uncompressed::read(&mut cursor, 4095, header, || -> (r: Option<usize>)
        ensures r == found, { found });
    if let Some(len) = read {
        assert(uncompressed::accepts(input@, 4095, header, len));
        proof {
            compressed::unique(input@, found);
            compressed::unique(input@, Some(len));
        }
        assert(false);
    }
    assert(cursor == input);
}

fn truncated(out: &mut Vec<u8>, start: usize, path: &[u8], missing: usize)
    requires start <= old(out)@.len(), 1 <= missing <= 8,
{
    let begin = out.len();
    plain::write(out, start, path);
    let (_, data) = out.as_slice().split_at(begin);
    if missing <= data.len() {
        let (short, _) = data.split_at(data.len() - missing);
        let read = name::next(short, begin - start, path.len());
        assert(read is None);
    }
}
}
