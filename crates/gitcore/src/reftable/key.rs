// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

//! The keys of log records, by which they are sorted, and the order of the records of a table. Ported from record.c and writer.c. compat/verify/orders.rs proves what the attributes for Verus
//! say, which other compilers do not see.

use std::cmp::Ordering;
#[cfg(verus_only)]
use {
    crate::{log_key, log_order, without_nul},
    vstd::prelude::*,
};

#[cfg(verus_only)]
verus! { broadcast use crate::log_order_is_by_key; }

/// Appends the rest of the key of a log record, of which `dest` has the name of the reference: newer updates come first.
#[cfg_attr(verus_only, verus_spec(
    ensures final(dest)@ == log_key(old(dest)@, update_index),
))]
pub fn append_update_index(dest: &mut Vec<u8>, update_index: u64) {
    dest.push(0);
    dest.extend_from_slice(&(!update_index).to_be_bytes());
}

/// `reftable_log_record_compare_key()`, for sorting: by name, then newest first. This is the order of the keys.
#[cfg_attr(verus_only, verus_spec(ret =>
    ensures
        ret == log_order(name1@, update_index1, name2@, update_index2),
        without_nul(name1@) && without_nul(name2@)
            ==> ret == crate::slice_order(log_key(name1@, update_index1), log_key(name2@, update_index2)),
))]
pub fn compare_log_keys(name1: &[u8], update_index1: u64, name2: &[u8], update_index2: u64) -> Ordering {
    match name1.cmp(name2) {
        Ordering::Equal => update_index2.cmp(&update_index1),
        cmp => cmp,
    }
}

/// Takes the key of the next record of a table. Returns false, and keeps the last one, if it does not come after that.
#[cfg_attr(verus_only, verus_spec(ret =>
    ensures
        ret == (crate::slice_order(old(last_key)@, key@) == Ordering::Less),
        final(last_key)@ == if ret { key@ } else { old(last_key)@ },
))]
pub fn take_next_key(last_key: &mut Vec<u8>, key: &[u8]) -> bool {
    if !matches!(last_key.as_slice().cmp(key), Ordering::Less) {
        return false;
    }
    last_key.clear();
    last_key.extend_from_slice(key);
    true
}
