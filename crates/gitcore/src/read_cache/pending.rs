//! Local stand-ins for functions of modules that are being ported elsewhere.
//! Each one dies when it would have to do its work. To be replaced by the real
//! ones and removed.

use crate::hash::{HashAlgo, HashCtx, ObjectId};
use crate::pathspec::Pathspec;
use crate::read_cache::IndexState;
use crate::repository::Repository;
use crate::usage::{b, errno};
use crate::wrapper::write_in_full;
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

/// refs.c: `repo_resolve_gitlink_ref()` of `HEAD`
pub fn resolve_gitlink_head(_r: &'static Repository, path: &[u8]) -> Option<ObjectId> {
    crate::wrapper::lstat(&xstrfmt!("{}/.git", b(path)))?;
    die!("not ported: resolving HEAD of the submodule '{}'", b(path))
}

/// csum-file.c, as far as the index needs it.
pub struct Hashfile {
    fd: i32,
    name: Vec<u8>,
    buffer: Vec<u8>,
    total: u64,
    ctx: HashCtx,
    algo: HashAlgo,
    pub skip_hash: bool,
}

const BUFFER_LEN: usize = 128 * 1024;

impl Hashfile {
    pub fn new(algo: HashAlgo, fd: i32, name: &[u8]) -> Hashfile {
        let buffer = Vec::with_capacity(BUFFER_LEN);
        Hashfile { fd, name: name.to_vec(), buffer, total: 0, ctx: HashCtx::new(algo), algo, skip_hash: false }
    }

    fn write_out(&mut self, data: &[u8]) {
        if !write_in_full(self.fd, data) {
            if errno() == libc::ENOSPC {
                die!("sha1 file '{}' write error. Out of diskspace", b(&self.name));
            }
            die_errno!("sha1 file '{}' write error", b(&self.name));
        }
        self.total += data.len() as u64;
    }

    fn flush(&mut self) {
        let mut buffer = std::mem::take(&mut self.buffer);
        if !self.skip_hash {
            self.ctx.update(&buffer);
        }
        self.write_out(&buffer);
        buffer.clear();
        self.buffer = buffer;
    }

    pub fn write(&mut self, mut data: &[u8]) {
        while !data.is_empty() {
            let (now, rest) = data.split_at(data.len().min(BUFFER_LEN - self.buffer.len()));
            self.buffer.extend_from_slice(now);
            if self.buffer.len() == BUFFER_LEN {
                self.flush();
            }
            data = rest;
        }
    }

    /// `hashfile_total()`
    pub fn total(&self) -> u64 {
        self.total + self.buffer.len() as u64
    }

    /// `finalize_hashfile()` with `CSUM_HASH_IN_STREAM`; does not close.
    pub fn finalize(mut self, fsync_component: Option<u32>) -> ObjectId {
        self.flush();
        let ctx = std::mem::replace(&mut self.ctx, HashCtx::new(self.algo));
        let oid = if self.skip_hash { self.algo.null_oid() } else { ctx.finish() };
        self.write_out(oid.raw());
        if let Some(component) = fsync_component {
            crate::write_or_die::fsync_component_or_die(component, self.fd, &self.name);
        }
        oid
    }
}
