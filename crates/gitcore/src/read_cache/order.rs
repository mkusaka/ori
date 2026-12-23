//! The order of the index. compat/verify/orders.rs proves what the attributes for
//! Verus say, which other compilers do not see.

use std::cmp::Ordering;
#[cfg(verus_only)]
use {
    crate::{after_or_at, before, index_order, sorted},
    vstd::prelude::*,
};

#[cfg(verus_only)]
verus! { broadcast use crate::index_order_laws; }

/// `cache_name_stage_compare()`
#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == index_order(name1@, stage1, name2@, stage2),
))]
pub fn cache_name_stage_compare(name1: &[u8], stage1: u32, name2: &[u8], stage2: u32) -> Ordering {
    match name1.cmp(name2) {
        Ordering::Equal => stage1.cmp(&stage2),
        cmp => cmp,
    }
}

/// The search of `index_name_stage_pos()` in an index of `nr` entries, of which
/// `entry` returns the name and the stage. `Err` holds the position where the
/// entry would be inserted.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires sorted(nr, entry),
    ensures match ret {
        Ok(pos) => pos < nr && forall|e: (&[u8], u32)| #[trigger] entry.ensures((pos,), e) ==> e.0@ == name@ && e.1 == stage,
        Err(pos) => pos <= nr && before(entry, pos as int, name@, stage) && after_or_at(entry, pos as int, nr as int, name@, stage),
    },
))]
pub fn name_stage_search<'a, F: Fn(usize) -> (&'a [u8], u32)>(
    nr: usize,
    entry: F,
    name: &[u8],
    stage: u32,
) -> Result<usize, usize> {
    let mut first = 0;
    let mut last = nr;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            first <= last <= nr,
            sorted(nr, entry),
            before(entry, first as int, name@, stage),
            after_or_at(entry, last as int, nr as int, name@, stage),
        decreases last - first,
    ))]
    while last > first {
        let next = first + (last - first) / 2;
        let found = entry(next);
        match cache_name_stage_compare(name, stage, found.0, found.1) {
            Ordering::Equal => return Ok(next),
            Ordering::Less => last = next,
            Ordering::Greater => first = next + 1,
        }
    }
    Err(first)
}
