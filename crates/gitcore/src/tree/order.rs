//! The order of names in trees. Ported from tree.c. compat/verify/orders.rs proves
//! what the attributes for Verus say, which other compilers do not see.

use crate::object::s_isdir;
use std::cmp::Ordering;
#[cfg(verus_only)]
use {
    crate::{slice_order, spec_next_byte, tree_order, valid_name},
    vstd::prelude::*,
};

#[cfg(verus_only)]
verus! { broadcast use crate::tree_order_laws; }

/// The byte after the common part of two names: a directory sorts as if its name
/// ended in a slash.
#[cfg_attr(verus_only, verus_spec(ret => ensures ret == spec_next_byte(name@, len as int, mode)))]
fn next_byte(name: &[u8], len: usize, mode: u32) -> u8 {
    match name.get(len) {
        Some(&c) => c,
        None if s_isdir(mode) => b'/',
        None => 0,
    }
}

/// `base_name_compare()`: the order of entries in a tree.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires valid_name(name1@), valid_name(name2@),
    ensures ret == tree_order(name1@, mode1, name2@, mode2),
))]
pub fn base_name_compare(name1: &[u8], mode1: u32, name2: &[u8], mode2: u32) -> Ordering {
    let len = name1.len().min(name2.len());
    match name1[..len].cmp(&name2[..len]) {
        Ordering::Equal => next_byte(name1, len, mode1).cmp(&next_byte(name2, len, mode2)),
        cmp => cmp,
    }
}

/// `df_name_compare()` is identical to `base_name_compare()`, except it
/// compares conflicting directory/file entries as equal. Note that
/// while a directory name compares as equal to a regular file, they
/// then individually compare _differently_ to a filename that has
/// a dot after the basename (because `'\0' < '.' < '/'`).
///
/// This is used by routines that want to traverse the git namespace
/// but then handle conflicting entries together when possible.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires valid_name(name1@), valid_name(name2@),
    ensures ret == if name1@ == name2@ { Ordering::Equal } else { tree_order(name1@, mode1, name2@, mode2) },
))]
pub fn df_name_compare(name1: &[u8], mode1: u32, name2: &[u8], mode2: u32) -> Ordering {
    let len = name1.len().min(name2.len());
    match name1[..len].cmp(&name2[..len]) {
        // Directories and files compare equal (same length, same name)
        Ordering::Equal if name1.len() == name2.len() => Ordering::Equal,
        Ordering::Equal => match (next_byte(name1, len, mode1), next_byte(name2, len, mode2)) {
            (b'/', 0) | (0, b'/') => Ordering::Equal,
            (c1, c2) => c1.cmp(&c2),
        },
        cmp => cmp,
    }
}

/// `name_compare()`: the plain order of names, as in the index.
#[cfg_attr(verus_only, verus_spec(ret => ensures ret == slice_order(name1@, name2@)))]
pub fn name_compare(name1: &[u8], name2: &[u8]) -> Ordering {
    name1.cmp(name2)
}
