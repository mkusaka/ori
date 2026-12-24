//! Merging notes trees. Ported from notes-merge.c.

use crate::advice::{Advice, advice_enabled};
use crate::alloc::CommitRef;
use crate::commit::{list_from, lookup_commit_reference};
use crate::commit_reach::repo_get_merge_bases;
use crate::diff::{
    DIFF_FORMAT_NO_OUTPUT, DIFF_STATUS_ADDED, DIFF_STATUS_DELETED, DIFF_STATUS_MODIFIED, DiffOptions, diff_flush,
    diff_setup_done, diffcore_std,
};
use crate::diffcore::DiffFilepair;
use crate::dir::{REMOVE_DIR_KEEP_TOPLEVEL, is_empty_dir, read_dir, remove_dir_recursively};
use crate::hash::ObjectId;
use crate::hex::get_oid_hex;
use crate::merge_ll::{LlMergeFile, LlMergeOptions, LlMergeResult, ll_merge};
use crate::notes::{NotesTree, combine_notes_cat_sort_uniq, combine_notes_concatenate, combine_notes_overwrite};
use crate::notes_utils::{NotesMergeStrategy, create_notes_commit};
use crate::object::ObjectType;
use crate::object_file::{INDEX_WRITE_OBJECT, index_path};
use crate::object_name::repo_get_oid;
use crate::path::{file_exists, repo_git_path, safe_create_leading_directories};
use crate::refs::{check_refname_format, get_main_ref_store};
use crate::repository::Repository;
use crate::stdio;
use crate::tree_diff::diff_tree_oid;
use crate::usage::{b, errno};
use crate::wrapper::{close, stat, write_in_full, xopen};
use crate::xdiff_interface::read_mmblob;

pub const NOTES_MERGE_WORKTREE: &str = "NOTES_MERGE_WORKTREE";

pub const NOTES_MERGE_VERBOSITY_DEFAULT: i32 = 2;

pub struct NotesMergeOptions {
    pub repo: &'static Repository,
    pub local_ref: Vec<u8>,
    pub remote_ref: Vec<u8>,
    pub commit_msg: Vec<u8>,
    pub verbosity: i32,
    pub strategy: NotesMergeStrategy,
    has_worktree: bool,
}

/// `struct notes_merge_pair`: the notes of an object that the remote side
/// changed.
#[derive(Clone)]
struct NotesMergePair {
    obj: ObjectId,
    base: ObjectId,
    /// `None` if the local side did not change it.
    local: Option<ObjectId>,
    remote: ObjectId,
}

/// `%.7s`
fn short(oid: &ObjectId) -> String {
    let mut hex = oid.to_string();
    hex.truncate(7);
    hex
}

impl NotesMergePair {
    fn short_local(&self) -> String {
        self.local.as_ref().map_or_else(|| "fffffff".to_owned(), short)
    }
}

/// `path_to_oid()`: the object a note is for.
fn path_to_oid(path: &[u8], r: &'static Repository) -> Option<ObjectId> {
    let hex: Vec<u8> = path.iter().copied().filter(|&c| c != b'/').collect();
    if hex.len() != r.hash_algo().hexsz() || path.ends_with(b"/") {
        return None;
    }
    get_oid_hex(&hex, r.hash_algo())
}

fn verify_notes_filepair(p: &DiffFilepair, r: &'static Repository) -> Option<ObjectId> {
    let (one, two) = (p.one.oid.get(), p.two.oid.get());
    match p.status.get() {
        DIFF_STATUS_MODIFIED => assert!(!p.mode_changed() && !one.is_null() && !two.is_null()),
        DIFF_STATUS_ADDED => assert!(one.is_null()),
        DIFF_STATUS_DELETED => assert!(two.is_null()),
        _ => return None,
    }
    assert_eq!(p.one.path(), p.two.path());
    path_to_oid(&p.one.path(), r)
}

fn diff_failure(p: &DiffFilepair) {
    trace_printf!(
        "\t\tCannot merge entry '{}' ({}): {} -> {}. Skipping!\n",
        b(&p.one.path()),
        char::from(p.status.get()),
        short(&p.one.oid.get()),
        short(&p.two.oid.get())
    );
}

impl NotesMergeOptions {
    /// `init_notes_merge_options()`
    pub fn new(r: &'static Repository) -> NotesMergeOptions {
        NotesMergeOptions {
            repo: r,
            local_ref: Vec::new(),
            remote_ref: Vec::new(),
            commit_msg: Vec::new(),
            verbosity: NOTES_MERGE_VERBOSITY_DEFAULT,
            strategy: NotesMergeStrategy::default(),
            has_worktree: false,
        }
    }

    fn diff_trees(&self, old: &ObjectId, new: &ObjectId) -> DiffOptions {
        let mut opt = DiffOptions::new(self.repo);
        opt.flags.recursive = true;
        opt.output_format = DIFF_FORMAT_NO_OUTPUT;
        diff_setup_done(&mut opt);
        diff_tree_oid(Some(old), Some(new), b"", &mut opt);
        diffcore_std(&mut opt);
        opt
    }

    /// `diff_tree_remote()`: the remote changes, sorted by object.
    fn diff_tree_remote(&self, base: &ObjectId, remote: &ObjectId) -> Vec<NotesMergePair> {
        trace_printf!("\tdiff_tree_remote(base = {}, remote = {})\n", short(base), short(remote));
        let mut opt = self.diff_trees(base, remote);
        let mut changes = Vec::<NotesMergePair>::with_capacity(opt.queue.len());
        for p in &opt.queue {
            let Some(obj) = verify_notes_filepair(p, self.repo) else {
                diff_failure(p);
                continue;
            };
            let (one, two) = (p.one.oid.get(), p.two.oid.get());
            let i = match changes.binary_search_by(|mp| mp.obj.cmp(&obj)) {
                Ok(i) => {
                    // We've found an addition/deletion pair
                    let mp = &mut changes[i];
                    if one.is_null() {
                        assert!(mp.remote.is_null());
                        mp.remote = two;
                    } else if two.is_null() {
                        assert!(mp.base.is_null());
                        mp.base = one;
                    } else {
                        panic!("Invalid existing change recorded");
                    }
                    i
                }
                Err(i) => {
                    changes.insert(i, NotesMergePair { obj, base: one, local: None, remote: two });
                    i
                }
            };
            let mp = &changes[i];
            trace_printf!("\t\tStored remote change for {}: {} -> {}\n", mp.obj, short(&mp.base), short(&mp.remote));
        }
        diff_flush(&mut opt);
        changes
    }

    /// `diff_tree_local()`: fills in the local changes.
    fn diff_tree_local(&self, changes: &mut [NotesMergePair], base: &ObjectId, local: &ObjectId) {
        trace_printf!("\tdiff_tree_local(len = {}, base = {}, local = {})\n", changes.len(), short(base), short(local));
        let mut opt = self.diff_trees(base, local);
        for p in &opt.queue {
            let Some(obj) = verify_notes_filepair(p, self.repo) else {
                diff_failure(p);
                continue;
            };
            let (one, two) = (p.one.oid.get(), p.two.oid.get());
            let Ok(i) = changes.binary_search_by(|mp| mp.obj.cmp(&obj)) else {
                trace_printf!("\t\tIgnoring local-only change for {}: {} -> {}\n", obj, short(&one), short(&two));
                continue;
            };
            let mp = &mut changes[i];
            if two.is_null() {
                // Either this is a true deletion (1), or it is part
                // of an A/D pair (2), or D/A pair (3):
                //
                // (1) mp.local is unset; make it null
                // (2) mp.local is set; don't touch it
                // (3) mp.local is unset; make it null
                //     (will be overwritten by following addition)
                mp.local.get_or_insert(two);
            } else if one.is_null() {
                // Either this is a true addition (1), or it is part
                // of an A/D pair (2), or D/A pair (3):
                //
                // (1) mp.local is unset; set it
                // (2) mp.local is unset; set it
                // (3) mp.local is null;  set it
                assert!(mp.local.is_none_or(|local| local.is_null()));
                mp.local = Some(two);
            } else {
                // This is a true modification. The old side shall match
                // mp.base, and mp.local shall be unset.
                assert!(one == mp.base && mp.local.is_none());
                mp.local = Some(two);
            }
            trace_printf!("\t\tStored local change for {}: {} -> {}\n", mp.obj, short(&mp.base), mp.short_local());
        }
        diff_flush(&mut opt);
    }

    fn check_worktree(&mut self) {
        let path = repo_git_path(self.repo, NOTES_MERGE_WORKTREE);
        if self.has_worktree {
            if !file_exists(&path) {
                // NOTES_MERGE_WORKTREE should already be established
                die!("missing '{}'. This should not happen", b(&path));
            }
            return;
        }
        // Must establish NOTES_MERGE_WORKTREE.
        // Abort if NOTES_MERGE_WORKTREE already exists
        if file_exists(&path) && !is_empty_dir(&path) {
            let path = repo_git_path(self.repo, "NOTES_MERGE_*");
            if advice_enabled(Advice::ResolveConflict) {
                die!(
                    "You have not concluded your previous notes merge ({} exists).\n\
                     Please, use 'git notes merge --commit' or 'git notes merge --abort' to commit/abort the \
                     previous merge before you start a new notes merge.",
                    b(&path)
                );
            }
            die!("You have not concluded your notes merge ({} exists).", b(&path));
        }
        let test = repo_git_path(self.repo, format!("{NOTES_MERGE_WORKTREE}/.test"));
        if safe_create_leading_directories(Some(self.repo), &test).is_err() {
            die_errno!(raw "unable to create directory {}", b(&path));
        }
        self.has_worktree = true;
    }

    fn write_buf_to_worktree(&self, obj: &ObjectId, buf: &[u8]) {
        let path = repo_git_path(self.repo, format!("{NOTES_MERGE_WORKTREE}/{obj}"));
        if safe_create_leading_directories(Some(self.repo), &path).is_err() {
            die_errno!("unable to create directory for '{}'", b(&path));
        }
        let fd = xopen(&path, libc::O_WRONLY | libc::O_EXCL | libc::O_CREAT, 0o666);
        if !write_in_full(fd, buf) && errno() != libc::EPIPE {
            die_errno!("notes-merge");
        }
        close(fd);
    }

    fn write_note_to_worktree(&self, obj: &ObjectId, note: &ObjectId) {
        match self.repo.objects().read_object(note) {
            None => die!("cannot read note {} for object {}", note, obj),
            Some((ObjectType::Blob, buf)) => self.write_buf_to_worktree(obj, &buf),
            Some(_) => die!("blob expected in note {} for object {}", note, obj),
        }
    }

    fn ll_merge_in_worktree(&self, p: &NotesMergePair, local: &ObjectId) {
        let odb = self.repo.objects();
        let file = |oid, label| LlMergeFile { content: read_mmblob(odb, oid), label };
        let base = file(&p.base, None);
        let ours = file(local, Some(self.local_ref.as_slice()));
        let theirs = file(&p.remote, Some(self.remote_ref.as_slice()));
        let path = p.obj.to_string();
        let opts = LlMergeOptions::default();
        let (status, result) = ll_merge(path.as_bytes(), base, ours, theirs, Some(&self.repo.index()), &opts);
        match status {
            LlMergeResult::BinaryConflict => {
                warning!("Cannot merge binary files: {} ({} vs. {})", p.obj, b(&self.local_ref), b(&self.remote_ref))
            }
            LlMergeResult::Error => die!(raw "Failed to execute internal merge"),
            LlMergeResult::Ok | LlMergeResult::Conflict => {}
        }
        self.write_buf_to_worktree(&p.obj, &result);
    }

    /// `merge_one_change_manual()`: leaves the conflict in the worktree.
    fn merge_one_change_manual(&mut self, p: &NotesMergePair, local: &ObjectId, t: &mut NotesTree) {
        trace_printf!(
            "\t\t\tmerge_one_change_manual(obj = {}, base = {}, local = {}, remote = {})\n",
            short(&p.obj),
            short(&p.base),
            short(local),
            short(&p.remote)
        );

        // add "Conflicts:" section to commit message first time through
        if !self.has_worktree {
            self.commit_msg.extend_from_slice(b"\n\nConflicts:\n");
        }
        addf!(self.commit_msg, "\t{}\n", p.obj);

        if self.verbosity >= 2 {
            printf!("Auto-merging notes for {}\n", p.obj);
        }
        self.check_worktree();
        let deleted = |deleted: &[u8], modified: &[u8]| {
            if self.verbosity >= 1 {
                let modified = b(modified);
                printf!(
                    "CONFLICT (delete/modify): Notes for object {} deleted in {} and modified in {}. \
                     Version from {} left in tree.\n",
                    p.obj,
                    b(deleted),
                    modified,
                    modified
                );
            }
        };
        if local.is_null() {
            // D/F conflict, checkout p.remote
            assert!(!p.remote.is_null());
            deleted(&self.local_ref, &self.remote_ref);
            self.write_note_to_worktree(&p.obj, &p.remote);
        } else if p.remote.is_null() {
            // D/F conflict, checkout p.local
            deleted(&self.remote_ref, &self.local_ref);
            self.write_note_to_worktree(&p.obj, local);
        } else {
            // "regular" conflict, checkout result of ll_merge()
            let reason = if p.base.is_null() { "add/add" } else { "content" };
            if self.verbosity >= 1 {
                printf!("CONFLICT ({}): Merge conflict in notes for object {}\n", reason, p.obj);
            }
            self.ll_merge_in_worktree(p, local);
        }

        trace_printf!("\t\t\tremoving from partial merge result\n");
        t.remove(&p.obj);
    }

    /// `merge_one_change()`: false if the change results in a conflict, which is
    /// written to NOTES_MERGE_WORKTREE with conflict markers instead of being
    /// stored in the notes tree.
    fn merge_one_change(&mut self, p: &NotesMergePair, local: &ObjectId, t: &mut NotesTree) -> bool {
        let verbose = self.verbosity >= 2;
        match self.strategy {
            NotesMergeStrategy::Manual => {
                self.merge_one_change_manual(p, local, t);
                return false;
            }
            NotesMergeStrategy::Ours => {
                if verbose {
                    printf!("Using local notes for {}\n", p.obj);
                }
            }
            NotesMergeStrategy::Theirs => {
                if verbose {
                    printf!("Using remote notes for {}\n", p.obj);
                }
                if t.add(&p.obj, &p.remote, Some(combine_notes_overwrite)) != 0 {
                    BUG!("combine_notes_overwrite failed");
                }
            }
            NotesMergeStrategy::Union => {
                if verbose {
                    printf!("Concatenating local and remote notes for {}\n", p.obj);
                }
                if t.add(&p.obj, &p.remote, Some(combine_notes_concatenate)) != 0 {
                    die!("failed to concatenate notes (combine_notes_concatenate)");
                }
            }
            NotesMergeStrategy::CatSortUniq => {
                if verbose {
                    printf!("Concatenating unique lines in local and remote notes for {}\n", p.obj);
                }
                if t.add(&p.obj, &p.remote, Some(combine_notes_cat_sort_uniq)) != 0 {
                    die!("failed to concatenate notes (combine_notes_cat_sort_uniq)");
                }
            }
        }
        true
    }

    /// `merge_changes()`: returns the number of conflicts.
    fn merge_changes(&mut self, changes: &[NotesMergePair], t: &mut NotesTree) -> usize {
        let mut conflicts = 0;
        trace_printf!("\tmerge_changes(num_changes = {})\n", changes.len());
        for p in changes {
            trace_printf!("\t\t{}: {} -> {}/{}\n", short(&p.obj), short(&p.base), p.short_local(), short(&p.remote));
            if p.base == p.remote {
                // no remote change; nothing to do
                trace_printf!("\t\t\tskipping (no remote change)\n");
            } else if p.local == Some(p.remote) {
                // same change in local and remote; nothing to do
                trace_printf!("\t\t\tskipping (local == remote)\n");
            } else if let Some(local) = p.local.filter(|local| *local != p.base) {
                // need file-level merge between local and remote
                trace_printf!("\t\t\tneed content-level merge\n");
                conflicts += usize::from(!self.merge_one_change(p, &local, t));
            } else {
                // no local change; adopt remote change
                trace_printf!("\t\t\tno local change, adopted remote\n");
                if t.add(&p.obj, &p.remote, Some(combine_notes_overwrite)) != 0 {
                    BUG!("combine_notes_overwrite failed");
                }
            }
        }
        conflicts
    }

    /// `merge_from_diffs()`: false if there are conflicts.
    fn merge_from_diffs(&mut self, base: &ObjectId, local: &ObjectId, remote: &ObjectId, t: &mut NotesTree) -> bool {
        trace_printf!(
            "\tmerge_from_diffs(base = {}, local = {}, remote = {})\n",
            short(base),
            short(local),
            short(remote)
        );
        let mut changes = self.diff_tree_remote(base, remote);
        self.diff_tree_local(&mut changes, base, local);
        let conflicts = self.merge_changes(&changes, t);
        if self.verbosity >= 4 {
            let state = if t.dirty { "dirty" } else { "clean" };
            printf!("Merge result: {} unmerged notes and a {} notes tree\n", conflicts, state);
        }
        conflicts == 0
    }

    /// `notes_merge()`: merges notes from `remote_ref` into `local_ref`, whose
    /// tree is `local_tree`. Either ref (although not both) may refer to a
    /// non-existing notes ref, in which case that notes ref is interpreted as
    /// an empty notes tree. Returns one of these with the resulting commit:
    ///
    /// - 0: The merge trivially results in an existing commit (e.g.
    ///   fast-forward or already-up-to-date). `local_tree` is untouched.
    /// - 1: The merge successfully completes, producing a merge commit.
    ///   `local_tree` contains the updated notes tree.
    /// - -1: The merge results in conflicts. The partial merge result (i.e.
    ///   merge result minus the unmerged entries) is stored in `local_tree` and
    ///   the commit (to be amended when the conflicts have been resolved). The
    ///   unmerged entries are written into the .git/NOTES_MERGE_WORKTREE
    ///   directory with conflict markers.
    pub fn merge(&mut self, local_tree: &mut NotesTree) -> (i32, ObjectId) {
        assert_eq!(self.local_ref, local_tree.ref_());
        let (local_ref, remote_ref) = (self.local_ref.clone(), self.remote_ref.clone());
        trace_printf!("notes_merge(o->local_ref = {}, o->remote_ref = {})\n", b(&local_ref), b(&remote_ref));
        let (result, oid) = self.merge_refs(local_tree, &local_ref, &remote_ref);
        self.commit_msg.clear();
        trace_printf!("notes_merge(): result = {}, result_oid = {}\n", result, short(&oid));
        (result, oid)
    }

    fn merge_refs(&mut self, local_tree: &mut NotesTree, local_ref: &[u8], remote_ref: &[u8]) -> (i32, ObjectId) {
        let r = self.repo;
        let null = r.hash_algo().null_oid();

        // Dereference the local ref; null indicates an unborn ref.
        let Ok(resolved) = get_main_ref_store(r).resolve_ref_unsafe(local_ref, 0) else {
            die!("Failed to resolve local notes ref '{}'", b(local_ref));
        };
        let local_oid = resolved.oid;
        let local = (!check_refname_format(local_ref, 0) || !local_oid.is_null()).then(|| {
            lookup_commit_reference(r, &local_oid)
                .unwrap_or_else(|| die!("Could not parse local commit {} ({})", local_oid, b(local_ref)))
        });
        trace_printf!("\tlocal commit: {}\n", short(&local_oid));

        // Dereference the remote ref
        let remote_oid = repo_get_oid(r, remote_ref);
        // Failed to get remote_oid. If the ref looks like an
        // unborn ref, perform the merge using an empty notes tree.
        if remote_oid.is_none() && !check_refname_format(remote_ref, 0) {
            die!("Failed to resolve remote notes ref '{}'", b(remote_ref));
        }
        let remote = remote_oid.map(|oid| {
            lookup_commit_reference(r, &oid)
                .unwrap_or_else(|| die!("Could not parse remote commit {} ({})", oid, b(remote_ref)))
        });
        let remote_oid = remote_oid.unwrap_or(null);
        trace_printf!("\tremote commit: {}\n", short(&remote_oid));

        let (local, remote) = match (local, remote) {
            (None, None) => {
                die!("Cannot merge empty notes ref ({}) into empty notes ref ({})", b(remote_ref), b(local_ref))
            }
            (None, Some(_)) => return (0, remote_oid),
            (Some(_), None) => return (0, local_oid),
            (Some(local), Some(remote)) => (local, remote),
        };

        // Find merge bases
        let tree_oid = |commit: CommitRef| {
            commit.tree_oid(r).unwrap_or_else(|| die!("unable to read tree of commit {}", commit.object.oid))
        };
        let Some(bases) = repo_get_merge_bases(r, local, remote) else { stdio::exit(128) };
        let (base_oid, base_tree_oid) = match bases.first() {
            None => {
                if self.verbosity >= 4 {
                    printf!("No merge base found; doing history-less merge\n");
                }
                (null, *r.hash_algo().empty_tree())
            }
            Some(base) => {
                let oid = base.object.oid;
                if bases.len() == 1 && self.verbosity >= 4 {
                    printf!("One merge base found ({})\n", short(&oid));
                } else if bases.len() > 1 && self.verbosity >= 3 {
                    // TODO: How to handle multiple merge-bases?
                    printf!("Multiple merge bases found. Using the first ({})\n", short(&oid));
                }
                (oid, tree_oid(*base))
            }
        };

        let (local_oid, remote_oid) = (local.object.oid, remote.object.oid);
        if self.verbosity >= 4 {
            printf!(
                "Merging remote commit {} into local commit {} with merge-base {}\n",
                short(&remote_oid),
                short(&local_oid),
                short(&base_oid)
            );
        }

        if remote_oid == base_oid {
            // Already merged; result == local commit
            if self.verbosity >= 2 {
                printf!("Already up to date.\n");
            }
            return (0, local_oid);
        }
        if local_oid == base_oid {
            // Fast-forward; result == remote commit
            if self.verbosity >= 2 {
                printf!("Fast-forward\n");
            }
            return (0, remote_oid);
        }

        let clean = self.merge_from_diffs(&base_tree_oid, &tree_oid(local), &tree_oid(remote), local_tree);

        // non-trivial merge (with or without conflicts): commit (partial) result
        let parents = list_from([local, remote]);
        let oid = create_notes_commit(r, local_tree, parents, &self.commit_msg);
        (if clean { 1 } else { -1 }, oid)
    }

    /// `notes_merge_commit()`: finalizes conflict resolution from an earlier
    /// [`Self::merge`]. Adds the (now resolved) notes in
    /// .git/NOTES_MERGE_WORKTREE to `partial_tree`, which must be the tree of
    /// `partial_commit`, and creates the final notes merge commit with the
    /// message and parents of `partial_commit`.
    pub fn commit(&mut self, partial_tree: &mut NotesTree, partial_commit: CommitRef) -> ObjectId {
        let r = self.repo;
        let buffer = partial_commit.buffer(r);
        let mut path = repo_git_path(r, NOTES_MERGE_WORKTREE);
        if self.verbosity >= 3 {
            printf!("Committing notes in notes merge worktree at {}\n", b(&path));
        }

        let text = buffer.split(|&c| c == 0).next().unwrap_or_default();
        let msg = text.windows(2).position(|w| w == b"\n\n").map_or(&[][..], |i| &text[i + 2..]);
        if msg.is_empty() {
            die!("partial notes commit has empty message");
        }

        let Some(mut dir) = read_dir(&path) else { die_errno!(raw "could not open {}", b(&path)) };
        path.push(b'/');
        let baselen = path.len();
        for e in dir.by_ref() {
            let Some(obj_oid) = get_oid_hex(&e.name, r.hash_algo()) else {
                if self.verbosity >= 3 {
                    printf!("Skipping non-SHA1 entry '{}{}'\n", b(&path), b(&e.name));
                }
                continue;
            };
            path.extend_from_slice(&e.name);
            // write file as blob, and add to partial_tree
            let Some(st) = stat(&path) else { die_errno!("Failed to stat '{}'", b(&path)) };
            let Some(blob_oid) = index_path(&r.index(), &path, &st, INDEX_WRITE_OBJECT) else {
                die!("Failed to write blob object from '{}'", b(&path));
            };
            if partial_tree.add(&obj_oid, &blob_oid, None) != 0 {
                die!("Failed to add resolved note '{}' to notes tree", b(&path));
            }
            if self.verbosity >= 4 {
                printf!("Added resolved note for object {}: {}\n", obj_oid, blob_oid);
            }
            path.truncate(baselen);
        }

        let oid = create_notes_commit(r, partial_tree, partial_commit.parents(), msg);
        if self.verbosity >= 4 {
            printf!("Finalized notes merge commit: {}\n", oid);
        }
        drop(dir);
        oid
    }

    /// `notes_merge_abort()`: removes all files within
    /// .git/NOTES_MERGE_WORKTREE. We do not remove the directory itself, since
    /// it might be the current working directory of the user. Non-zero after an
    /// error.
    pub fn abort(&self) -> i32 {
        let path = repo_git_path(self.repo, NOTES_MERGE_WORKTREE);
        if self.verbosity >= 3 {
            printf!("Removing notes merge worktree at {}/*\n", b(&path));
        }
        remove_dir_recursively(&path, REMOVE_DIR_KEEP_TOPLEVEL)
    }
}
