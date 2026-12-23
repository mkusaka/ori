//! The order of the index. compat/verify/index_order.rs proves what the
//! attributes for Verus say, which other compilers do not see.

use std::cmp::Ordering;
#[cfg(verus_only)]
use {crate::index_order, vstd::prelude::*};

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
