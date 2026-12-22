//! Local stand-ins for functions of modules that are being ported elsewhere.
//! Each one dies when it would have to do its work. To be replaced by the real
//! ones and removed.

use crate::hash::ObjectId;
use crate::pathspec::Pathspec;
use crate::read_cache::IndexState;
use crate::usage::b;
use std::cell::Cell;

/// dir.c: `struct untracked_cache`; cannot be created yet.
pub struct UntrackedCache {
    pub use_fsmonitor: Cell<bool>,
    never: std::convert::Infallible,
}

pub fn read_untracked_extension(_data: &[u8]) -> Option<Box<UntrackedCache>> {
    die!("not ported: reading the untracked cache")
}

pub fn write_untracked_extension(_out: &mut Vec<u8>, untracked: &UntrackedCache) {
    match untracked.never {}
}

impl IndexState {
    pub(crate) fn untracked_cache_invalidate_path(&self, _path: &[u8], _safe_path: bool) {
        if let Some(u) = &*self.untracked.borrow() {
            match u.never {}
        }
    }

    pub(crate) fn untracked_cache_invalidate_trimmed_path(&self, path: &[u8], safe_path: bool) {
        self.untracked_cache_invalidate_path(path, safe_path);
    }

    pub(crate) fn untracked_cache_remove_from_index(&self, path: &[u8]) {
        self.untracked_cache_invalidate_path(path, true);
    }

    pub(crate) fn untracked_cache_add_to_index(&self, path: &[u8]) {
        self.untracked_cache_invalidate_path(path, true);
    }

    pub(crate) fn untracked_cache_invalidate_stale_dirs(&self) -> i32 {
        self.untracked_cache_invalidate_path(b"", true);
        0
    }

    pub(crate) fn add_untracked_cache(&self) {
        die!("not ported: adding the untracked cache")
    }

    pub(crate) fn remove_untracked_cache(&self) {
        self.untracked_cache_invalidate_path(b"", true);
    }

    /// dir.c: whether there is no usable sparse-checkout file.
    pub(crate) fn init_sparse_checkout_patterns(&self) -> bool {
        die!("not ported: reading sparse-checkout patterns")
    }

    pub(crate) fn path_in_sparse_checkout(&self, _path: &[u8]) -> bool {
        die!("not ported: matching sparse-checkout patterns")
    }

    /// object-file.c: `index_fd()`; closes the descriptor.
    pub(crate) fn index_fd(&self, _fd: i32, _st: &libc::stat, path: &[u8], _flags: u32) -> Option<ObjectId> {
        die!("not ported: hashing the file '{}'", b(path))
    }

    /// object-file.c: `index_path()`
    pub(crate) fn index_path(&self, path: &[u8], _st: &libc::stat, _flags: u32) -> Option<ObjectId> {
        die!("not ported: hashing the path '{}'", b(path))
    }

    /// convert.c
    pub(crate) fn would_convert_to_git(&self, path: &[u8]) -> bool {
        die!("not ported: checking the conversion of '{}'", b(path))
    }
}

pub const INDEX_WRITE_OBJECT: u32 = 1 << 0;
pub const INDEX_RENORMALIZE: u32 = 1 << 2;

/// dir.c: `struct pattern_list`
pub struct PatternList {
    pub use_cone_patterns: bool,
    never: std::convert::Infallible,
}

impl PatternList {
    pub fn path_matches(&self, _path: &[u8], _istate: &IndexState) -> PatternMatch {
        match self.never {}
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PatternMatch {
    Undecided,
    NotMatched,
    Matched,
    MatchedRecursive,
}

/// dir.c: `match_pathspec()`
pub fn match_pathspec(
    _istate: &IndexState,
    ps: &Pathspec,
    _name: &[u8],
    _prefix: usize,
    _seen: Option<&mut [u8]>,
    _is_dir: bool,
) -> bool {
    if !ps.items.is_empty() {
        die!("not ported: matching a pathspec against the index");
    }
    true
}
