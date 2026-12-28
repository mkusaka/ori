//! The bytes of a tree.

use crate::hash::ObjectId;

/// Appends the octal digits of a mode, without leading zeros.
pub(crate) fn append_octal(buf: &mut Vec<u8>, mode: u32) {
    let digits = (32 - mode.leading_zeros()).div_ceil(3).max(1);
    for i in (0..digits).rev() {
        buf.push(b'0' + (mode >> (3 * i) & 7) as u8);
    }
}

/// Appends an entry to the bytes of a tree. The entries have to come in the order of `base_name_compare()`.
pub fn append_tree_entry(buf: &mut Vec<u8>, mode: u32, name: &[u8], oid: &ObjectId) {
    append_octal(buf, mode);
    buf.push(b' ');
    buf.extend_from_slice(name);
    buf.push(0);
    buf.extend_from_slice(oid.raw());
}
