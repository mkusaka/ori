//! Entries of trees: E09.

use crate::hash::HashAlgo;
use crate::proofs::reporting;
use crate::tree_walk::{TREE_DESC_RAW_MODES, TreeDesc};

/// Stands for `memchr()` of the C library, by its documentation (T4).
#[allow(dead_code, reason = "only named by attributes")]
fn memchr(c: u8, s: &[u8]) -> Option<usize> {
    let mut i = 0;
    while i < s.len() {
        if s[i] == c {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// The largest input for a tree entry: a mode, a name and a hash.
const TREE_ROOM: usize = 48;

/// An entry is returned only if it lies in the buffer, with a name that is not empty and has no NUL.
fn tree_entry(algo: HashAlgo) {
    let buf: [u8; TREE_ROOM] = kani::any();
    let end: usize = kani::any_where(|&end| end <= TREE_ROOM);
    let flags = if kani::any() { TREE_DESC_RAW_MODES } else { 0 };
    let desc = TreeDesc::new_gently(algo, &buf[..end], flags);
    if let Some(entry) = desc.as_ref().and_then(|desc| desc.entry()) {
        let start = entry.path.as_ptr() as usize - buf.as_ptr() as usize;
        let len = entry.path.len();
        assert!(len > 0, "a name");
        assert!(start >= 2 && buf[start - 1] == b' ', "the name follows the mode");
        assert!(buf[start + len] == 0, "the name ends with a NUL");
        assert!(start + len + 1 + algo.rawsz() <= end, "the hash is in the buffer");
        let i: usize = kani::any_where(|&i| i < len);
        assert!(buf[start + i] != 0, "no NUL within the name");
        let i: usize = kani::any_where(|&i| i < algo.rawsz());
        assert!(entry.oid.raw()[i] == buf[start + len + 1 + i], "the hash");
    }
    kani::cover!(desc.is_none(), "refused");
    kani::cover!(desc.is_some_and(|desc| desc.entry().is_some_and(|entry| entry.path.len() > 1)), "an entry");
}

reporting! {
    #[kani::unwind(50)]
    #[kani::stub(crate::xdiff::xutils::memchr, memchr)]
    fn e09_tree_entry_sha1() {
        tree_entry(HashAlgo::Sha1);
        kani::cover!(true, "the end is reached");
    }
}

reporting! {
    #[kani::unwind(50)]
    #[kani::stub(crate::xdiff::xutils::memchr, memchr)]
    fn e09_tree_entry_sha256() {
        tree_entry(HashAlgo::Sha256);
        kani::cover!(true, "the end is reached");
    }
}
