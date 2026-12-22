//! Local stand-ins for functions of modules that are being ported elsewhere
//! (the index, tree walking, references). Each one dies when it would have to
//! do its work. To be replaced by the real ones and removed.

use crate::dir::{PatternList, UntrackedCache};
use crate::hash::ObjectId;
use crate::repository::Repository;
use crate::statinfo::StatData;
use crate::usage::b;
use crate::wrapper::{Stat, is_missing_file};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// read-cache-ll.h: `struct cache_entry`; there are none yet.
pub struct CacheEntry {
    name: Vec<u8>,
    mode: u32,
    oid: ObjectId,
}

impl CacheEntry {
    pub fn name(&self) -> &[u8] {
        &self.name
    }
    pub fn mode(&self) -> u32 {
        self.mode
    }
    pub fn oid(&self) -> ObjectId {
        self.oid
    }
    pub fn stage(&self) -> u32 {
        die!("not ported: index entries")
    }
    pub fn uptodate(&self) -> bool {
        die!("not ported: index entries")
    }
    pub fn skip_worktree(&self) -> bool {
        die!("not ported: index entries")
    }
    pub fn is_gitlink(&self) -> bool {
        self.mode & 0o170000 == 0o160000
    }
    pub fn is_sparse_dir(&self) -> bool {
        self.mode & 0o170000 == 0o040000
    }
}

/// read-cache-ll.h: `struct index_state`, always without entries.
pub struct IndexState {
    pub repo: &'static Repository,
    pub untracked: RefCell<Option<Rc<UntrackedCache>>>,
    pub sparse_checkout_patterns: RefCell<Option<Rc<PatternList>>>,
    pub cache_changed: Cell<u32>,
}

pub const UNTRACKED_CHANGED: u32 = 1 << 7;

impl IndexState {
    /// The index of a repository that has no index file.
    pub fn read(repo: &'static Repository) -> IndexState {
        if repo.is_initialized() && crate::setup::have_repository() && !is_missing_file(repo.index_file()) {
            die!("not ported: reading the index");
        }
        IndexState::new(repo)
    }

    /// An index that has not been read.
    pub fn new(repo: &'static Repository) -> IndexState {
        IndexState {
            repo,
            untracked: RefCell::default(),
            sparse_checkout_patterns: RefCell::default(),
            cache_changed: Cell::default(),
        }
    }

    pub fn nr(&self) -> usize {
        0
    }

    pub fn entry(&self, i: usize) -> CacheEntry {
        BUG!("no index entry {}", i)
    }

    /// `index_name_pos()`; `Err` has the position to insert at.
    pub fn name_pos(&self, _name: &[u8]) -> Result<usize, usize> {
        Err(0)
    }

    pub fn name_pos_sparse(&self, _name: &[u8]) -> Result<usize, usize> {
        Err(0)
    }

    /// `istate->sparse_index != INDEX_EXPANDED`
    pub fn is_sparse(&self) -> bool {
        false
    }

    /// name-hash.c: `index_file_exists()`
    pub fn file_exists(&self, _name: &[u8], _igncase: bool) -> Option<CacheEntry> {
        None
    }

    /// name-hash.c: `index_dir_exists()`
    pub fn dir_exists(&self, _name: &[u8]) -> bool {
        false
    }

    /// `index_name_is_other()`
    pub fn name_is_other(&self, _name: &[u8]) -> bool {
        true
    }

    pub fn match_stat_data_racy(&self, sd: &StatData, st: &Stat) -> u32 {
        sd.compare(st)
    }

    /// fsmonitor.c
    pub fn refresh_fsmonitor(&self) {
        let configured = self.repo.config_get_value("core.fsmonitor").is_some();
        if configured && self.repo.config_get_maybe_bool("core.fsmonitor") != Some(false) {
            die!("not ported: the file system monitor");
        }
    }

    /// `read_blob_data_from_index()`
    pub fn read_blob_data(&self, _path: &[u8]) -> Option<Vec<u8>> {
        None
    }
}

/// object-name.c
pub fn repo_get_oid_treeish(_r: &'static Repository, name: &[u8]) -> Option<ObjectId> {
    die!("not ported: resolving the tree-ish '{}'", b(name))
}

/// refs.c: `repo_resolve_gitlink_ref()` of `HEAD`
pub fn resolve_gitlink_head(_r: &'static Repository, path: &[u8]) -> Option<ObjectId> {
    if is_missing_file(&xstrfmt!("{}/.git", b(path))) {
        return None;
    }
    die!("not ported: resolving HEAD of the submodule '{}'", b(path))
}

/// read-cache.c
pub fn verify_path(path: &[u8], _mode: u32) -> bool {
    die!("not ported: verifying the path '{}'", b(path))
}
