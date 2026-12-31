//! F11: reftable key reconstruction and index block descent.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/refs/src/table/decode/seek/block.rs"]
mod block;
mod restart_trailer;
mod reference_header;
mod reference_records;
use std::cmp::Ordering;
use vstd::prelude::*;

verus! {
fn key_step(key: &mut Vec<u8>, prefix: usize, suffix: &[u8]) -> (ok: bool)
    ensures
        ok ==> final(key)@.len() == prefix as int + suffix@.len() <= 65536,
        ok ==> forall|i: int| 0 <= i < prefix ==> #[trigger] final(key)@[i] == old(key)@[i],
        ok ==> forall|i: int| 0 <= i < suffix@.len() ==> #[trigger] final(key)@[prefix as int + i] == suffix@[i],
        ok && prefix == 0 ==> final(key)@ == suffix@,
        !ok ==> final(key)@ == old(key)@,
{
    block::rebuild(key, prefix, suffix)
}

fn child_step(parent: u64, child: u64, last: u64, target: u64) {
    let mut pos = parent;
    let step = block::descend(&mut pos, child, || -> (v: Ordering)
        requires child < parent,
        ensures v == if last < target { Ordering::Less } else if last == target { Ordering::Equal } else { Ordering::Greater },
    { if last < target { Ordering::Less } else if last == target { Ordering::Equal } else { Ordering::Greater } });
    assert(step == Some(true) <==> child < parent && target <= last);
    assert(step == Some(false) <==> child < parent && last < target);
    assert(step is None <==> child >= parent);
    assert(pos < parent <==> child < parent && last >= target);
}

fn restarts(body: &[u8], count: usize, base: usize, first: usize, second: usize) {
    if let Some(end) = block::records_end(body.len(), count) {
        if let Some(a) = block::restart(body, end, None, base, first) {
            assert(first == base && a == 0);
            if let Some(b) = block::restart(body, end, Some(a), base, second) {
                assert(first < second);
                assert(b as int + 3 * (count as int) < body@.len());
                assert(body@[b as int] == 0);
            }
        }
    }
}
}
