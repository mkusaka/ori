//! F15: decode sparse offset and count fields before selecting base bytes.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/odb/src/delta/operand.rs"]
mod operand;
#[path = "../../crates/fori/odb/src/delta/segment.rs"]
mod segment;
use vstd::prelude::*;

verus! {
// Two nonadjacent offset bytes followed by the middle count byte.
fn sparse(input: &[u8]) {
    let masks = segment::masks(0xa5);
    assert(masks == (5u8, 2u8));
    assert(5u8 & 1 != 0 && 5u8 & 2 == 0 && 5u8 & 4 != 0 && 5u8 & 8 == 0) by (compute);
    assert(2u8 & 1 == 0 && 2u8 & 2 != 0 && 2u8 & 4 == 0 && 2u8 & 8 == 0) by (compute);
    let decoded = operand::decode(input, masks);
    assert(decoded is Some <==> input@.len() >= 3);
    if let Some((offset, count, rest)) = decoded {
        assert(offset == input@[0] as int + input@[1] as int * 65536);
        assert(count == input@[2] as int * 256);
        assert(rest@ == input@.skip(3));
    }
}

fn instruction(op: u8, input: &[u8], base: &[u8])
    requires op >= 128,
{
    let masks = segment::masks(op);
    let (_, high) = masks;
    assert(high & 8u8 == 0u8) by (bit_vector) requires high < 8u8;
    let decoded = operand::decode(input, masks);
    let ghost n = operand::width(masks.0) + operand::width(masks.1);
    assert(0 <= n <= 7);
    assert(decoded is Some <==> input@.len() >= n);
    if let Some((offset, count, rest)) = decoded {
        assert(input@.take(n) + rest@ == input@);
        assert(offset <= 0xffff_ffff && count <= 0xff_ffff);
        let bytes = segment::copy(base, offset, count);
        let ghost at = operand::value(input@, masks.0);
        let ghost raw = operand::value(input@.skip(operand::width(masks.0)), masks.1);
        let ghost len = if raw == 0 { 65536int } else { raw };
        assert(bytes is Some <==> at + len <= base@.len());
        if let Some(data) = bytes {
            assert(data@ == base@.subrange(at, at + len));
        }
    }
}
}
