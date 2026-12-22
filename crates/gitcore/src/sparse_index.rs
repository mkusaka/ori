//! An index that has entries for directories outside of the sparse-checkout.
//! Ported from sparse-index.c.

use crate::advice::Advice;
use crate::cache_tree::{CacheTree, WRITE_TREE_MISSING_OK};
use crate::config::repo_config_set_worktree_gently;
use crate::dir::{PatternList, PatternMatch, path_in_sparse_checkout, sparse_checkout_patterns};
use crate::hash::ObjectId;
use crate::object::{S_IFDIR, s_isdir};
use crate::parse::git_env_bool;
use crate::pathspec::Pathspec;
use crate::read_cache::*;
use crate::repository::{Repository, the_repository};
use crate::trace2;
use crate::tree::{ReadTree, lookup_tree, read_tree_at};
use crate::usage::b;
use crate::wrapper::{getenv, lstat};
use std::cell::Cell;

/// The caller does not write the index; for `convert_to_sparse()`.
pub const SPARSE_INDEX_MEMORY_ONLY: u32 = 1 << 0;

thread_local! {
    /// This global is used by expand_index() to determine if we should give the
    /// advice for advice.sparseIndexExpanded when expanding a sparse index to a
    /// full one. However, this is sometimes done on purpose, such as in the
    /// sparse-checkout builtin, even when index.sparse=false. This may be
    /// disabled in convert_to_sparse() or by commands that know they will lead to
    /// a full expansion, but this message is not actionable.
    pub static GIVE_ADVICE_ON_EXPANSION: Cell<bool> = const { Cell::new(true) };

    /// This static global helps avoid infinite recursion between
    /// expand_to_path() and file_exists().
    static IN_EXPAND_TO_PATH: Cell<bool> = const { Cell::new(false) };
}

/// `set_sparse_index_config()`
pub fn set_sparse_index_config(r: &'static Repository, enable: bool) -> i32 {
    let value = if enable { b"true".as_slice() } else { b"false" };
    let res = repo_config_set_worktree_gently(r, b"index.sparse", Some(value));
    r.settings_mut().sparse_index = enable;
    res
}

/// `struct path_found_data`
#[derive(Default)]
struct PathFoundData {
    /// The path stored in 'dir', if non-empty, corresponds to the most-recent
    /// path that we checked where:
    ///
    ///   1. The path should be a directory, according to the index.
    ///   2. The path does not exist.
    ///   3. The parent path _does_ exist. (This may be the root of the working
    ///      directory.)
    dir: Vec<u8>,
    lstat_count: i64,
}

impl PathFoundData {
    fn path_found(&mut self, path: &[u8]) -> bool {
        // If data->dir is non-empty, then it contains a path that doesn't exist,
        // including an ending slash ('/'). If it is a prefix of 'path', then we
        // can return 0.
        if !self.dir.is_empty() && path.starts_with(&self.dir) {
            return false;
        }

        // Otherwise, we must check if the current path exists. If it does, then
        // return 1. The cached directory will be skipped until we come across a
        // missing path again.
        self.lstat_count += 1;
        if lstat(path).is_some() {
            return true;
        }

        // At this point, we know that 'path' doesn't exist, and we know that the
        // parent directory of 'data->dir' does exist. Let's set 'data->dir' to be
        // the top-most non-existing directory of 'path'. If the first parent of
        // 'path' exists, then we will act as though 'path' corresponds to a
        // directory (by adding a slash).
        //
        // 'path' and 'data->dir' have a common existing parent directory given by
        // path[0..common_prefix] (which could have length 0). We "grow" the
        // data->dir buffer by checking for existing directories along 'path'.
        let common = path.iter().zip(&self.dir).take_while(|(a, b)| a == b).count();
        let common_prefix = path[..common].iter().rposition(|&c| c == b'/').map_or(0, |i| i + 1);
        self.dir.truncate(common_prefix);
        loop {
            // Find the next directory in 'path'.
            let rest = &path[self.dir.len()..];
            let Some(slash) = rest.iter().position(|&c| c == b'/') else {
                // If there are no more slashes, then 'path' doesn't contain a
                // non-existent _parent_ directory. Set 'data->dir' to be equal to
                // 'path' plus an additional slash, so it can be used for caching
                // in the future. The filename of 'path' is considered a
                // non-existent directory.
                //
                // Note: if "{path}/" exists as a directory, then it will never
                // appear as a prefix of other callers to this method, assuming
                // the context from the clear_skip_worktree... methods. If this
                // method is reused, then this must be reconsidered.
                self.dir.extend_from_slice(rest);
                self.dir.push(b'/');
                return false;
            };
            // Now that we have a slash, let's grow 'data->dir' to include this
            // slash, then test if we should stop.
            self.dir.extend_from_slice(&rest[..=slash]);
            // If the parent dir doesn't exist, then stop here.
            self.lstat_count += 1;
            if lstat(&self.dir).is_none() {
                return false;
            }
        }
    }
}

impl IndexState {
    fn construct_sparse_dir_entry(&self, sparse_dir: &[u8], tree: &CacheTree) -> CeRef {
        // Upstream crashes if the path is invalid.
        let Some(de) = self.make_entry(S_IFDIR, &tree.oid, sparse_dir, 0, 0) else {
            die!("invalid path '{}'", b(sparse_dir));
        };
        de.set_flags(CE_SKIP_WORKTREE);
        de
    }

    /// Appends the entries, or a directory in their place, to `out`.
    fn convert_to_sparse_rec(&self, out: &mut Vec<CeRef>, entries: &[CeRef], ct_path: &[u8], ct: &CacheTree) {
        // Is the current path outside of the sparse cone? Then check if the
        // region can be replaced by a sparse directory entry (everything is
        // sparse and merged).
        if !path_in_sparse_checkout(ct_path, self)
            && entries.iter().all(|ce| ce.stage() == 0 && !ce.is_gitlink() && ce.skip_worktree())
        {
            out.push(self.construct_sparse_dir_entry(ct_path, ct));
            return;
        }

        let mut i = 0;
        while let Some(ce) = entries.get(i) {
            // Detect if this is a normal entry outside of any subtree entry.
            let base = &ce.name()[ct_path.len()..];
            let slash = base.iter().position(|&c| c == b'/');
            let sub = slash.and_then(|slash| Some((slash, &ct.down[ct.subtree_pos(&base[..slash]).ok()?].cache_tree)));
            // An invalidated cache-tree entry cannot collapse.
            let Some((slash, sub)) = sub.filter(|(_, sub)| sub.entry_count >= 0) else {
                out.push(ce.clone());
                i += 1;
                continue;
            };
            let span = sub.entry_count as usize;
            let child_path = &ce.name()[..ct_path.len() + slash + 1];
            let Some(below) = entries.get(i..i + span) else {
                die!("corrupted cache-tree has entries not present in index");
            };
            self.convert_to_sparse_rec(out, below, child_path, sub);
            i += span;
        }
    }

    /// `is_sparse_index_allowed()`
    pub fn is_sparse_index_allowed(&self, flags: u32) -> bool {
        let cfg = the_repository().cfg();
        if !cfg.apply_sparse_checkout.get() || !cfg.core_sparse_checkout_cone.get() {
            return false;
        }
        if flags & SPARSE_INDEX_MEMORY_ONLY == 0 {
            // The sparse index is not (yet) integrated with a split index.
            if self.split_index.borrow().is_some() || git_env_bool("GIT_TEST_SPLIT_INDEX", false) {
                return false;
            }
            // The GIT_TEST_SPARSE_INDEX environment variable triggers the
            // index.sparse config variable to be on.
            if getenv("GIT_TEST_SPARSE_INDEX").is_some() {
                set_sparse_index_config(self.repo, git_env_bool("GIT_TEST_SPARSE_INDEX", false));
            }
            // Only convert to sparse if index.sparse is set.
            if !self.repo.settings().sparse_index {
                return false;
            }
        }
        // We need cone-mode patterns to use sparse-index. If a user edits their
        // sparse-checkout file manually, then we can detect during parsing that
        // they are not actually using cone-mode patterns and hence we need to
        // abort this conversion _without error_. Warnings already exist in the
        // pattern parsing to inform the user of their bad patterns.
        sparse_checkout_patterns(self).is_some_and(|pl| pl.use_cone_patterns)
    }

    /// The entries have changed so much that the monitor has to start again.
    fn reset_fsmonitor(&self) {
        self.fsmonitor_has_run_once.set(false);
        *self.fsmonitor_dirty.borrow_mut() = None;
        *self.fsmonitor_last_update.borrow_mut() = None;
    }

    /// `convert_to_sparse()`; it is not an error if the index stays full.
    pub fn convert_to_sparse(&self, flags: u32) {
        // If the index is already sparse, empty, or otherwise cannot be converted
        // to sparse, do not convert.
        if self.sparse_index.get() == SparseIndexMode::Collapsed
            || self.nr() == 0
            || !self.is_sparse_index_allowed(flags)
        {
            return;
        }

        // If we are purposefully collapsing a full index, then don't give advice
        // when it is expanded later.
        GIVE_ADVICE_ON_EXPANSION.set(false);

        // NEEDSWORK: If we have unmerged entries, then stay full. Unmerged
        // entries prevent the cache-tree extension from working.
        if self.is_unmerged() {
            return;
        }
        if !self.cache_tree_fully_valid() {
            // Clear and recompute the cache-tree
            *self.cache_tree.borrow_mut() = None;
            // Silently return if there is a problem with the cache tree update,
            // which might just be due to a conflict state in some entry.
            //
            // This might create new tree objects, so be sure to use
            // WRITE_TREE_MISSING_OK.
            if !self.cache_tree_update(WRITE_TREE_MISSING_OK) {
                return;
            }
        }
        self.remove_fsmonitor();

        trace2::region_enter("index", "convert_to_sparse", Some(self.repo));
        if let Some(ct) = self.cache_tree.take() {
            let entries = self.cache.take();
            let mut out = Vec::new();
            self.convert_to_sparse_rec(&mut out, &entries, b"", &ct);
            *self.cache.borrow_mut() = out;
        }
        // Clear and recompute the cache-tree
        self.cache_tree_update(0);
        self.reset_fsmonitor();
        self.sparse_index.set(SparseIndexMode::Collapsed);
        trace2::region_leave("index", "convert_to_sparse", Some(self.repo));
    }

    /// Adds the contents of a sparse directory to `out`.
    fn expand_directory(&self, ce: &CacheEntry, pl: Option<&PatternList>, out: &mut Vec<CeRef>) {
        let ps = Pathspec { recursive: true, has_wildcard: true, max_depth: -1, ..Pathspec::default() };
        let Some(tree) = lookup_tree(self.repo, &ce.oid()) else {
            die!("unable to read the tree {} of '{}'", ce.oid(), b(ce.name()));
        };
        let mut add = |oid: &ObjectId, base: &mut Vec<u8>, path: &[u8], mode: u32| {
            let mut name = [base, path].concat();
            if s_isdir(mode) {
                let Some(pl) = pl else { return ReadTree::Recurse };
                // Have we expanded to a point outside of the sparse-checkout?
                //
                // Artificially pad the path name with a slash "/" to indicate it
                // as a directory, and add an arbitrary file name ("-") so we can
                // consider base->buf as a file name to match against the
                // cone-mode patterns.
                //
                // If we compared just "path", then we would expand more than we
                // should. Since every file at root is always included, we would
                // expand every directory at root at least one level deep instead
                // of using sparse directory entries.
                name.extend_from_slice(b"/-");
                if pl.path_matches(&name, 0, &mut { libc::DT_DIR }, self) != PatternMatch::NotMatched {
                    return ReadTree::Recurse;
                }
                // The path "{base}{path}/" is a sparse directory. Create the
                // correct name for inserting the entry into the index.
                name.pop();
            }
            // Upstream crashes if the path is invalid.
            let Some(ce) = self.make_entry(mode, oid, &name, 0, 0) else {
                die!("invalid path '{}'", b(&name));
            };
            ce.set_flags(CE_SKIP_WORKTREE | CE_EXTENDED);
            self.add_name_hash(&ce);
            out.push(ce);
            ReadTree::Continue
        };
        read_tree_at(self.repo, tree, &mut ce.name().to_vec(), 0, &ps, &mut add);
    }

    /// `expand_index()`: compares the entries to the given pattern list. If the
    /// index is sparse and the pattern list uses cone mode patterns, then modify
    /// the index to contain the all of the file entries within that new pattern
    /// list. This expands sparse directories only as far as needed.
    ///
    /// Without a pattern list or if it does not use cone mode patterns, the index
    /// is expanded to a full index.
    pub fn expand(&self, pl: Option<&PatternList>) {
        // If the index is already full, then keep it full. We will convert it to
        // a sparse index on write, if possible.
        if !self.is_sparse() {
            return;
        }

        // If our index is sparse, but our new pattern set does not use cone mode
        // patterns, then we need to expand the index before we continue. A NULL
        // pattern set indicates a full expansion to a full index.
        let mut cone = pl.filter(|pl| pl.use_cone_patterns);
        if pl.is_none() || cone.is_some() {
            // We might contract file entries into sparse-directory entries, and
            // for that we will need the cache tree to be recomputed.
            *self.cache_tree.borrow_mut() = None;
            // If there is a problem creating the cache tree, then we need to
            // expand to a full index since we cannot satisfy the current request
            // as a sparse index.
            if !self.cache_tree_update(0) {
                cone = None;
            }
        }
        let pl = cone;

        if pl.is_none() && GIVE_ADVICE_ON_EXPANSION.replace(false) {
            advise_if_enabled!(
                Advice::SparseIndexExpanded,
                "The sparse index is expanding to a full index, a slow operation.\n\
                 Your working directory likely has contents that are outside of\n\
                 your sparse-checkout patterns. Use 'git sparse-checkout list' to\n\
                 see your sparse-checkout definition and compare it to your working\n\
                 directory contents. Cleaning up any merge conflicts or staged\n\
                 changes before running 'git sparse-checkout clean' or 'git\n\
                 sparse-checkout reapply' may assist in this cleanup."
            );
        }

        // A NULL pattern set indicates we are expanding a full index, so we use a
        // special region name that indicates the full expansion. This is used by
        // test cases, but also helps to differentiate the two cases.
        let tr_region = if pl.is_some() { "expand_index" } else { "ensure_full_index" };
        trace2::region_enter("index", tr_region, Some(self.repo));

        let entries = self.entries().to_vec();
        let mut out = Vec::with_capacity(3 * entries.len() / 2);
        for ce in entries {
            if ce.is_sparse_dir() {
                // We now have a sparse directory entry. Should we expand?
                if pl.is_none_or(|pl| {
                    pl.path_matches(ce.name(), 0, &mut { libc::DT_DIR }, self) != PatternMatch::NotMatched
                }) {
                    if !ce.skip_worktree() {
                        warning!("index entry is a directory, but not sparse ({:08x})", ce.flags());
                    }
                    self.expand_directory(&ce, pl, &mut out);
                    continue;
                }
            }
            self.add_name_hash(&ce);
            out.push(ce);
        }
        // The result might still be sparse if we are only modifying the list of
        // sparse directories.
        let expanded = pl.map_or(SparseIndexMode::Expanded, |_| SparseIndexMode::PartiallySparse);
        self.sparse_index.set(expanded);
        *self.cache.borrow_mut() = out;
        self.reset_fsmonitor();

        // Clear and recompute the cache-tree
        *self.cache_tree.borrow_mut() = None;
        self.cache_tree_update(0);
        trace2::region_leave("index", tr_region, Some(self.repo));
    }

    /// `ensure_full_index()`
    pub fn ensure_full_index(&self) {
        self.expand(None);
    }

    pub(crate) fn ensure_correct_sparsity(&self) {
        // If the index can be sparse, make it sparse. Otherwise, ensure the index
        // is full.
        if self.is_sparse_index_allowed(0) {
            self.convert_to_sparse(0);
        } else {
            self.ensure_full_index();
        }
    }

    /// Returns whether the index has to be expanded first because a sparse
    /// directory exists.
    fn clear_skip_worktree_from_present(&self, sparse: bool) -> bool {
        let name = if sparse { "sparse" } else { "full" };
        let region = format!("clear_skip_worktree_from_present_files_{name}");
        trace2::region_enter("index", &region, Some(self.repo));
        let mut data = PathFoundData::default();
        let mut path_count = 0;
        let mut to_restart = false;
        for ce in self.entries().iter() {
            if !sparse && ce.is_sparse_dir() {
                BUG!("ensure-full-index did not fully flatten?");
            }
            if ce.skip_worktree() {
                path_count += 1;
                if data.path_found(ce.name()) {
                    if ce.is_sparse_dir() {
                        to_restart = true;
                        break;
                    }
                    ce.clear_flags(CE_SKIP_WORKTREE);
                }
            }
        }
        trace2::data_intmax("index", Some(self.repo), &format!("{name}_path_count"), path_count);
        trace2::data_intmax("index", Some(self.repo), &format!("{name}_lstat_count"), data.lstat_count);
        trace2::region_leave("index", &region, Some(self.repo));
        to_restart
    }

    /// `clear_skip_worktree_from_present_files()`
    pub fn clear_skip_worktree_from_present_files(&self) {
        let cfg = the_repository().cfg();
        if !cfg.apply_sparse_checkout.get() || cfg.sparse_expect_files_outside_of_patterns.get() {
            return;
        }
        if self.clear_skip_worktree_from_present(true) {
            self.ensure_full_index();
            self.clear_skip_worktree_from_present(false);
        }
    }

    /// `expand_to_path()`: some places in the codebase expect to search for a
    /// specific path. This path might be outside of the sparse-checkout
    /// definition, in which case a sparse-index may not contain a path for that
    /// index.
    ///
    /// Checks if a leading directory for `path` exists in the index as a sparse
    /// directory. In that case, expands the index.
    pub(crate) fn expand_to_path(&self, path: &[u8], icase: bool) {
        // prevent extra recursion
        if !self.is_sparse() || IN_EXPAND_TO_PATH.replace(true) {
            return;
        }
        // We only need to actually expand a region if the following are both
        // true:
        //
        // 1. 'path' is not already in the index.
        // 2. Some parent directory of 'path' is a sparse directory.
        if self.file_exists(path, icase).is_none() {
            // Check the name hash for all parent directories
            let path = [path, b"/"].concat();
            let mut slashes = path.iter().enumerate().filter(|(_, c)| **c == b'/');
            // We may find a parent directory in the name-hash hashtable, because
            // only sparse directory entries have a trailing '/' character.  Since
            // "path" wasn't in the index, perhaps it exists within this
            // sparse-directory.  Expand accordingly.
            if slashes.any(|(i, _)| self.file_exists(&path[..=i], icase).is_some()) {
                self.ensure_full_index();
            }
        }
        IN_EXPAND_TO_PATH.set(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_directories_are_remembered() {
        let dir = std::env::temp_dir().join(format!("ori-path-found-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("a/b")).expect("create");
        std::fs::write(dir.join("a/file"), b"").expect("write");
        let root = dir.to_str().expect("utf-8").to_owned();
        let mut data = PathFoundData::default();
        let mut check = |path: &str| (data.path_found(format!("{root}/{path}").as_bytes()), data.lstat_count);
        assert!(check("a/file").0);
        let (found, count) = check("a/none/x/y");
        assert!(!found);
        assert_eq!(check("a/none/x/z"), (false, count));
        assert_eq!(check("a/none/file"), (false, count));
        assert_eq!(check("a/file"), (true, count + 1));
        // Only the last component is looked at: "a/" is known to exist.
        assert_eq!(check("a/other"), (false, count + 2));
        std::fs::remove_dir_all(dir).expect("remove");
    }
}
