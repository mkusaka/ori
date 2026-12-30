//! F46: plain index path framing and length resolution.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/flags.rs"]
mod flags;
#[path = "../../crates/fori/index/src/layout/name.rs"]
mod name;
#[path = "../../crates/fori/index/src/plain.rs"]
mod plain;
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
    let resolved = plain::length(expected, || -> (r: Option<usize>)
        requires expected == 4095,
        ensures r == Some(len),
        { Some(len) });
    assert(resolved == Some(len));
    let read = name::next(data, header, resolved.unwrap());
    assert(read is Some);
    assert(read->Some_0@ =~= tail@);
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
