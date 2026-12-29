//! F09: bytes and bounds of decoded delta instructions.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/odb/src/delta/segment.rs"]
mod segment;
use vstd::prelude::*;

verus! {
fn literal_step(input: &[u8], op: u8, written: usize, target: usize) {
    if let Some((bytes, rest)) = segment::literal(input, op) {
        assert(bytes@ + rest@ == input@);
        assert(bytes@.len() == op as int);
        assert(rest@.len() < input@.len());
        let fits = segment::fits(written, bytes.len(), target);
        assert(fits <==> written as int + op as int <= target);
    }
}

// After an accepted prefix, the next check cannot lose the prefix length
// through machine overflow or allow an instruction to pass the target.
fn two_steps(written: usize, first: usize, second: usize, target: usize) {
    if segment::fits(written, first, target) {
        let next = written + first;
        let allowed = segment::fits(next, second, target);
        assert(allowed <==> written as int + first as int + second as int <= target);
        if allowed {
            let end = next + second;
            assert(end as int == written as int + first as int + second as int);
            assert(end <= target);
        }
    }
}

fn copy_opcode(op: u8)
    requires op >= 128,
{
    let (offset, count) = segment::masks(op);
    assert(offset < 16 && count < 8);
    assert(128 + count as int * 16 + offset as int == op as int);
}

fn copy_step(base: &[u8], offset: usize, count: usize, written: usize, target: usize) {
    let data = segment::copy(base, offset, count);
    if let Some(bytes) = data {
        let fits = segment::fits(written, bytes.len(), target);
        assert(bytes@.len() == if count == 0 { 65536int } else { count as int });
        assert(forall|i: int| 0 <= i < bytes@.len() ==> #[trigger] bytes@[i] == base@[offset as int + i]);
        assert(fits <==> written as int + (if count == 0 { 65536int } else { count as int }) <= target);
    }
}
}
