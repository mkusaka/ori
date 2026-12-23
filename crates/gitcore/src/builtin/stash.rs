//! `git stash`. Ported from builtin/stash.c and stash.h.

use crate::abspath::absolute_path;
use crate::add_patch::{AddPMode, InteractiveOptions, run_add_p};
use crate::alloc::CommitRef;
use crate::cache_entry::CE_SKIP_WORKTREE;
use crate::commit::{
    CommitList, commit_tree, commit_tree_extended, find_commit_header, list_from, list_iter, lookup_commit,
    lookup_commit_reference,
};
use crate::config::{KeyValueInfo, git_config_bool, repo_config};
use crate::diff::{
    DIFF_FORMAT_CALLBACK, DIFF_FORMAT_DIFFSTAT, DIFF_FORMAT_NO_OUTPUT, DIFF_FORMAT_PATCH, DiffOptions, diff_flush,
    diff_result_code, diff_setup_done, diffcore_std, git_diff_basic_config, git_diff_ui_config, init_diff_ui_defaults,
    setup_diff_pager,
};
use crate::diff_lib::{DIFF_INDEX_CACHED, do_diff_cache, run_diff_files, run_diff_index};
use crate::dir::{DirStruct, fill_directory, remove_path, report_path_error};
use crate::entry::{Checkout, checkout_entry};
use crate::environment::DEFAULT_ABBREV;
use crate::hash::ObjectId;
use crate::ident::{WantIdent, fmt_ident, prepare_fallback_ident, split_ident_line};
use crate::lockfile::{LOCK_DIE_ON_ERROR, LockFile};
use crate::merge_ort::{MergeOptions, MergeResult, merge_finalize, merge_incore_nonrecursive};
use crate::merge_ort_wrappers::merge_ort_nonrecursive;
use crate::object::s_isdir;
use crate::object_name::{
    GET_OID_GENTLY, GET_OID_QUIETLY, repo_find_unique_abbrev, repo_get_oid, repo_get_oid_with_flags,
};
use crate::parse_options::*;
use crate::parse_options_cb::{
    opt_diff_interhunk_context, opt_diff_unified, opt_pathspec_file_nul, opt_pathspec_from_file, opt_quiet,
};
use crate::pathspec::{
    PATHSPEC_PREFER_FULL, PATHSPEC_PREFIX_ORIGIN, Pathspec, ce_path_match, parse_pathspec, parse_pathspec_file,
    pathspec_needs_expanded_index,
};
use crate::pretty::{CmitFmt, pp_commit_easy};
use crate::read_cache::{
    ADD_CACHE_OK_TO_ADD, ADD_CACHE_OK_TO_REPLACE, COMMIT_LOCK, IndexState, REFRESH_QUIET, SKIP_IF_UNCHANGED,
};
use crate::reflog::reflog_delete;
use crate::refs::{
    ActionOnErr, EXPIRE_REFLOGS_REWRITE, EXPIRE_REFLOGS_UPDATE_REF, REF_FORCE_CREATE_REFLOG, REF_ISSYMREF,
    get_main_ref_store, repo_dwim_ref,
};
use crate::repository::{Repository, the_repository};
use crate::rerere::repo_rerere;
use crate::revision::{RevInfo, setup_revisions};
use crate::run_command::{ChildProcess, capture_command, pipe_command, run_command};
use crate::setup::original_cwd;
use crate::stdio::puts;
use crate::strbuf::complete_line;
use crate::tree::{lookup_tree, parse_tree_indirect};
use crate::tree_diff::{diff_root_tree_oid, diff_tree_oid};
use crate::tree_walk::TreeDesc;
use crate::unpack_trees::{
    UnpackReset, UnpackTreesOptions, oneway_merge, stash_worktree_untracked_merge, unpack_trees,
};
use crate::usage::b;
use crate::wrapper::{close, getenv, git_mkstemps_mode, lstat, rename, setenv, unsetenv};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

const INCLUDE_ALL_FILES: i32 = 2;

const LIST_USAGE: &str = "git stash list [<log-options>]";
const SHOW_USAGE: &str = "git stash show [-u | --include-untracked | --only-untracked] [<diff-options>] [<stash>]";
const DROP_USAGE: &str = "git stash drop [-q | --quiet] [<stash>]";
const POP_USAGE: &str = "git stash pop [--index] [-q | --quiet] [<stash>]";
const APPLY_USAGE: &str = "git stash apply [--index] [-q | --quiet] [--label-ours=<label>] \
    [--label-theirs=<label>] [--label-base=<label>] [<stash>]";
const BRANCH_USAGE: &str = "git stash branch <branchname> [<stash>]";
const STORE_USAGE: &str = "git stash store [(-m | --message) <message>] [-q | --quiet] <commit>";
const PUSH_USAGE: &str = "git stash [push] [-p | --patch] [-S | --staged] [-k | --[no-]keep-index] [-q | --quiet]
          [-u | --include-untracked] [-a | --all] [(-m | --message) <message>]
          [--pathspec-from-file=<file> [--pathspec-file-nul]]
          [--] [<pathspec>...]";
const SAVE_USAGE: &str = "git stash save [-p | --patch] [-S | --staged] [-k | --[no-]keep-index] [-q | --quiet]
          [-u | --include-untracked] [-a | --all] [<message>]";
const CREATE_USAGE: &str = "git stash create [<message>]";
const EXPORT_USAGE: &str = "git stash export (--print | --to-ref <ref>) [<stash>...]";
const IMPORT_USAGE: &str = "git stash import <commit>";
const CLEAR_USAGE: &str = "git stash clear";

const USAGE: &[&str] = &[
    LIST_USAGE,
    SHOW_USAGE,
    DROP_USAGE,
    POP_USAGE,
    APPLY_USAGE,
    BRANCH_USAGE,
    PUSH_USAGE,
    CLEAR_USAGE,
    CREATE_USAGE,
    STORE_USAGE,
    EXPORT_USAGE,
    IMPORT_USAGE,
];

const REF_STASH: &[u8] = b"refs/stash";
static STASH_INDEX_PATH: OnceLock<Vec<u8>> = OnceLock::new();

static SHOW_STAT: AtomicBool = AtomicBool::new(true);
static SHOW_PATCH: AtomicBool = AtomicBool::new(false);
static SHOW_INCLUDE_UNTRACKED: AtomicBool = AtomicBool::new(false);
static USE_INDEX: AtomicBool = AtomicBool::new(false);

type Prefix = Option<&'static [u8]>;

/// The parts of a stash entry that `get_stash_info()` finds.
struct StashInfo {
    /// the commit containing the working tree
    w_commit: ObjectId,
    /// the base commit
    b_commit: ObjectId,
    /// the working tree
    w_tree: ObjectId,
    /// the base tree
    b_tree: ObjectId,
    /// the index tree
    i_tree: ObjectId,
    /// the untracked files tree
    u_tree: Option<ObjectId>,
    revision: Vec<u8>,
    is_stash_ref: bool,
    /// The revision names several references.
    is_ambiguous: bool,
}

fn stash_index_path() -> &'static [u8] {
    STASH_INDEX_PATH.get().expect("set by cmd_stash()")
}

/// A Git command that uses the temporary index.
fn stash_index_command(args: &[&str]) -> ChildProcess {
    let mut cp = git_command(args);
    cp.env.push([b"GIT_INDEX_FILE=", stash_index_path()].concat());
    cp
}

fn git_command(args: &[&str]) -> ChildProcess {
    let mut cp = ChildProcess::new();
    cp.git_cmd = true;
    cp.args(args);
    cp
}

fn check_stash_topology(r: &'static Repository, stash: CommitRef) -> i32 {
    let parents: Vec<_> = list_iter(stash.parents()).take(4).collect();
    // stash must have two or three parents
    let (p1, p2, p3) = match parents[..] {
        [p1, p2] => (p1, p2, None),
        [p1, p2, p3] => (p1, p2, Some(p3)),
        _ => return -1,
    };
    if p1.parse(r) != 0 || p2.parse(r) != 0 || p3.is_some_and(|p3| p3.parse(r) != 0) {
        return -1;
    }
    // p2 must have a single parent, p3 must have no parents
    let mut index_parents = list_iter(p2.parents());
    let (Some(base), None) = (index_parents.next(), index_parents.next()) else { return -1 };
    if p3.is_some_and(|p3| p3.parents().is_some()) || base.parse(r) != 0 {
        return -1;
    }
    // p2^1 must equal p1
    if p1.object.oid == base.object.oid { 0 } else { -1 }
}

/// Returns the base commit, and the trees of the working tree, the base and the
/// index.
fn assert_stash_like(revision: &[u8]) -> [ObjectId; 4] {
    ["^1", ":", "^1:", "^2:"].map(|suffix| {
        repo_get_oid(the_repository(), &[revision, suffix.as_bytes()].concat())
            .unwrap_or_else(|| die!("'{}' is not a stash-like commit", b(revision)))
    })
}

fn parse_stash_revision(commit: Option<&[u8]>, quiet: bool) -> Option<Vec<u8>> {
    match commit {
        None => {
            if !get_main_ref_store(the_repository()).ref_exists(REF_STASH) {
                if !quiet {
                    eprintf!("No stash entries found.\n");
                }
                return None;
            }
            Some([REF_STASH, b"@{0}"].concat())
        }
        Some(commit) if commit.iter().all(u8::is_ascii_digit) => Some([REF_STASH, b"@{", commit, b"}"].concat()),
        Some(commit) => Some(commit.to_vec()),
    }
}

fn get_stash_info(args: &[Vec<u8>]) -> Option<StashInfo> {
    let r = the_repository();
    if args.len() > 1 {
        let mut refs_msg = Vec::new();
        for arg in args {
            addf!(refs_msg, " '{}'", b(arg));
        }
        eprintf!("Too many revisions specified:{}\n", b(&refs_msg));
        return None;
    }

    let revision = parse_stash_revision(args.first().map(Vec::as_slice), false)?;

    let Some(w_commit) = repo_get_oid(r, &revision) else {
        error!("{} is not a valid reference", b(&revision));
        return None;
    };

    let [b_commit, w_tree, b_tree, i_tree] = assert_stash_like(&revision);
    let u_tree = repo_get_oid(r, &[&revision, &b"^3:"[..]].concat());

    let symbolic = revision.split(|&c| c == b'@').next().unwrap_or_default();
    let (count, found) = repo_dwim_ref(r, symbolic, false);
    let is_stash_ref = count == 1 && found.is_some_and(|(_, name)| name == REF_STASH);
    Some(StashInfo {
        w_commit,
        b_commit,
        w_tree,
        b_tree,
        i_tree,
        u_tree,
        revision,
        is_stash_ref,
        is_ambiguous: count > 1,
    })
}

fn do_clear_stash() -> i32 {
    let r = the_repository();
    let Some(obj) = repo_get_oid(r, REF_STASH) else { return 0 };
    get_main_ref_store(r).delete_ref(None, REF_STASH, Some(&obj), 0)
}

fn clear_stash(mut args: Vec<Vec<u8>>, prefix: Prefix, _repo: Option<&'static Repository>) -> i32 {
    if parse_options(&mut args, prefix, &[], &[CLEAR_USAGE], PARSE_OPT_STOP_AT_NON_OPTION) != 0 {
        return error!("git stash clear with arguments is unimplemented");
    }
    do_clear_stash()
}

/// Reads a tree into `dst_index`; returns whether it worked.
fn unpack_tree(tree_id: &ObjectId, dst_index: &Rc<IndexState>, reset: UnpackReset) -> bool {
    let r = the_repository();
    let Some(tree) = parse_tree_indirect(r, tree_id).filter(|tree| tree.parse(r) == 0) else { return false };
    let mut opts = UnpackTreesOptions::new(r.index());
    opts.head_idx = 1;
    opts.dst_index = Some(dst_index.clone());
    opts.merge = true;
    opts.reset = reset;
    opts.func = Some(Box::new(oneway_merge));
    let buffer = tree.buffer().unwrap_or_default();
    unpack_trees(&[TreeDesc::new(r.hash_algo(), &buffer)], &opts) == 0
}

fn reset_tree(i_tree: &ObjectId) -> i32 {
    let r = the_repository();
    r.read_index_preload(None, 0);
    if r.index().refresh(REFRESH_QUIET, None, None, None) {
        return -1;
    }

    let mut lock_file = LockFile::new();
    r.hold_locked_index(&mut lock_file, LOCK_DIE_ON_ERROR);

    if !unpack_tree(i_tree, &r.index(), UnpackReset::None) {
        return -1;
    }

    if !r.index().write_locked(&mut lock_file, COMMIT_LOCK) {
        return error!("unable to write new index file");
    }
    0
}

fn create_index_from_tree(tree_id: &ObjectId, index_path: &[u8], reset: bool) -> i32 {
    let r = the_repository();
    let dst_istate = Rc::new(IndexState::new(r));
    let mut lock_file = LockFile::new();
    lock_file.hold(r, index_path, LOCK_DIE_ON_ERROR);

    let reset = if reset { UnpackReset::ProtectUntracked } else { UnpackReset::None };
    let mut ret = if unpack_tree(tree_id, &dst_istate, reset) { 0 } else { -1 };
    if ret == 0 && !dst_istate.write_locked(&mut lock_file, COMMIT_LOCK) {
        ret = error!("unable to write new index file");
    }
    if ret != 0 {
        lock_file.rollback();
    }
    ret
}

/// This function differs from `is_directory()` of abspath.c in that
/// here we use `lstat()` instead of `stat()`; we do not want to
/// follow symbolic links here.
fn is_path_a_directory(path: &[u8]) -> bool {
    lstat(path).is_some_and(|st| s_isdir(u32::from(st.st_mode)))
}

fn restore_untracked(u_tree: &ObjectId) -> i32 {
    // We need to run restore files from a given index, but without
    // affecting the current index, so we use GIT_INDEX_FILE with
    // run_command to fork processes that will not interfere.
    let mut res = -1;
    if run_command(&mut stash_index_command(&["read-tree", &u_tree.to_string()])) == 0 {
        res = run_command(&mut stash_index_command(&["checkout-index", "--all"]));
    }
    remove_path(stash_index_path());
    res
}

/// When we enter this function, there has been a clean merge of
/// relevant trees, and the merge logic always stages whatever merges
/// cleanly.  We want to unstage those changes, unless it corresponds
/// to a file that didn't exist as of `orig_tree`.
///
/// However, if any SKIP_WORKTREE path is modified relative to
/// `orig_tree`, then we want to clear the SKIP_WORKTREE bit and write
/// it to the worktree before unstaging.
fn unstage_changes_unless_new(orig_tree: &ObjectId) {
    let r = the_repository();
    let index = r.index();

    // If any entries have skip_worktree set, we'll have to check 'em out
    let state =
        Checkout { force: true, quiet: true, refresh_cache: true, istate: Some(index.clone()), ..Checkout::default() };

    // Step 1: get a difference between orig_tree (which corresponding
    // to the index before a merge was run) and the current index
    // (reflecting the changes brought in by the merge).
    let mut diff_opts = DiffOptions::new(r);
    diff_opts.flags.recursive = true;
    diff_opts.detect_rename = 0;
    diff_opts.output_format = DIFF_FORMAT_NO_OUTPUT;
    diff_setup_done(&mut diff_opts);

    do_diff_cache(orig_tree, &mut diff_opts);
    diffcore_std(&mut diff_opts);

    // Iterate over the paths that changed due to the merge...
    for p in &diff_opts.queue {
        // Look up the path's position in the current index.
        let pos = index.name_pos(&p.two.path.borrow());

        // Step 2: Place changes in the working tree
        //
        // Stash is about restoring changes *to the working tree*.
        // So if the merge successfully got a new version of some
        // path, but left it out of the working tree, then clear the
        // SKIP_WORKTREE bit and write it to the working tree.
        if let Some(ce) = pos.ok().map(|pos| index.ce(pos)).filter(|ce| ce.skip_worktree()) {
            if lstat(ce.name()).is_some() {
                // Conflicting path present; relocate it
                let mut new_path = [ce.name(), b".stash.XXXXXX"].concat();
                let fd = git_mkstemps_mode(&mut new_path, 0, 0o600);
                if fd < 0 {
                    die_errno!("Unable to create temporary file '{}'", b(&absolute_path(&new_path)));
                }
                close(fd);
                printf!(
                    "WARNING: Untracked file in way of tracked file!  Renaming\n            \
                     {} -> {}\n         to make room.\n",
                    b(ce.name()),
                    b(&new_path)
                );
                if rename(ce.name(), &new_path) != 0 {
                    die!("Failed to move {} to {}", b(ce.name()), b(&new_path));
                }
            }
            checkout_entry(&ce, &state, None, None);
            ce.clear_flags(CE_SKIP_WORKTREE);
        }

        // Step 3: "unstage" changes, as long as they are still tracked
        let one = &p.one;
        if one.oid_valid.get() {
            // Path existed in orig_tree; restore index entry
            // from that tree in order to "unstage" the changes.
            let option = if pos.is_ok() { ADD_CACHE_OK_TO_REPLACE } else { ADD_CACHE_OK_TO_ADD };
            let path = one.path.borrow();
            let Some(ce) = index.make_entry(one.mode.get(), &one.oid.get(), &path, 0, 0) else {
                die!("make_cache_entry failed for path '{}'", b(&**path));
            };
            index.add_entry(ce, option);
        }
    }
    diff_flush(&mut diff_opts);

    // Step 4: write the new index to disk
    let mut lock = LockFile::new();
    r.hold_locked_index(&mut lock, LOCK_DIE_ON_ERROR);
    if !index.write_locked(&mut lock, COMMIT_LOCK | SKIP_IF_UNCHANGED) {
        die!("could not write index");
    }
}

/// The names of the sides in conflict markers, if not the usual ones.
#[derive(Default)]
struct Labels {
    ours: Option<Vec<u8>>,
    theirs: Option<Vec<u8>>,
    base: Option<Vec<u8>>,
}

/// Merges the index of the stash; returns `None` after an error.
fn merge_index(o: &mut MergeOptions, info: &StashInfo, c_tree: &ObjectId) -> Option<ObjectId> {
    o.branch1 = b"Current index".to_vec();
    o.branch2 = b"Stashed index changes".to_vec();
    o.ancestor = Some(b"Stash base".to_vec());

    let [head, merge, merge_base] = lookup_trees([c_tree, &info.i_tree, &info.b_tree]);
    let mut result = MergeResult::default();
    merge_incore_nonrecursive(o, merge_base, head, merge, &mut result);
    let tree = result.tree.map(|tree| tree.object.oid);
    let clean = result.clean;
    merge_finalize(o, &mut result);
    match clean {
        ..0 => {
            error!("index merge failed");
            None
        }
        0 => {
            error!("conflicts in index. Try without --index.");
            None
        }
        _ => tree,
    }
}

fn lookup_trees<const N: usize>(oids: [&ObjectId; N]) -> [crate::alloc::TreeRef; N] {
    oids.map(|oid| lookup_tree(the_repository(), oid).unwrap_or_else(|| BUG!("{} is not a tree", oid)))
}

/// Returns 0 if the stash was applied cleanly, or there was nothing to apply, 1
/// (`STASH_APPLY_CONFLICT`) if that resulted in conflicts, and -1 if something
/// went wrong.
fn do_apply_stash(prefix: Prefix, info: &StashInfo, index: bool, quiet: bool, labels: Labels) -> i32 {
    let r = the_repository();
    r.read_index_preload(None, 0);
    if r.refresh_and_write_index(REFRESH_QUIET, 0, false, None, None, None) != 0 {
        return error!("could not write index");
    }

    let Ok(c_tree) = r.index().write_as_tree(r.index_file(), 0, None) else {
        return error!("cannot apply a stash in the middle of a merge");
    };

    let mut o = MergeOptions::new_ui(r);
    if quiet {
        o.verbosity = 0;
    }

    let mut index_tree = None;
    if index && info.b_tree != info.i_tree && c_tree != info.i_tree {
        index_tree = merge_index(&mut o, info, &c_tree);
        if index_tree.is_none() {
            return -1;
        }
    }

    o.branch1 = labels.ours.unwrap_or_else(|| b"Updated upstream".to_vec());
    o.branch2 = labels.theirs.unwrap_or_else(|| b"Stashed changes".to_vec());
    o.ancestor = Some(labels.base.unwrap_or_else(|| b"Stash base".to_vec()));

    if info.b_tree == c_tree {
        o.branch1 = b"Version stash was based on".to_vec();
    }

    if o.verbosity >= 3 {
        printf!("Merging {} with {}\n", b(&o.branch1), b(&o.branch2));
    }

    let [head, merge, merge_base] = lookup_trees([&c_tree, &info.w_tree, &info.b_tree]);

    let mut lock = LockFile::new();
    r.hold_locked_index(&mut lock, LOCK_DIE_ON_ERROR);
    let clean = merge_ort_nonrecursive(&mut o, head, merge, merge_base);

    // If 'clean' >= 0, reverse the value for 'ret' so 'ret' is 0 when the
    // merge was clean, and 1 if the merge was unclean or a negative value
    // if it encountered an error.
    let mut ret = if clean >= 0 { i32::from(clean == 0) } else { clean };

    if ret < 0 {
        lock.rollback();
    } else if !r.index().write_locked(&mut lock, COMMIT_LOCK | SKIP_IF_UNCHANGED) {
        ret = error!("could not write index");
    }

    if ret != 0 {
        repo_rerere(r, 0);

        if index {
            eprintf!("Index was not unstashed.\n");
        }
    } else if let Some(index_tree) = index_tree {
        if reset_tree(&index_tree) != 0 {
            ret = -1;
        }
    } else {
        unstage_changes_unless_new(&c_tree);
    }

    if info.u_tree.is_some_and(|u_tree| restore_untracked(&u_tree) != 0) {
        ret = error!("could not restore untracked files from stash");
    }

    if !quiet {
        // Status is quite simple and could be replaced with calls to
        // wt_status in the future, but it adds complexities which may
        // require more tests.
        let mut cp = git_command(&["status"]);
        cp.dir = prefix.map(<[u8]>::to_vec);
        let work_tree = r.work_tree().unwrap_or_default();
        cp.env.push([b"GIT_WORK_TREE=".to_vec(), absolute_path(work_tree)].concat());
        cp.env.push([b"GIT_DIR=".to_vec(), absolute_path(r.git_dir())].concat());
        run_command(&mut cp);
    }

    ret
}

fn apply_stash(mut args: Vec<Vec<u8>>, prefix: Prefix, _repo: Option<&'static Repository>) -> i32 {
    let (quiet, index) = (Cell::new(0i32), Cell::new(USE_INDEX.load(Relaxed)));
    let [ours, theirs, base] = [(); 3].map(|()| RefCell::new(OptString::None));
    let options = [
        opt_quiet(&quiet, "be quiet, only report errors"),
        opt_bool(0, "index", &index, "attempt to recreate the index"),
        opt_string(0, "label-ours", &ours, "label", "label for the upstream side in conflict markers"),
        opt_string(0, "label-theirs", &theirs, "label", "label for the stashed side in conflict markers"),
        opt_string(0, "label-base", &base, "label", "label for the base in diff3 conflict markers"),
    ];
    let argc = parse_options(&mut args, prefix, &options, &[APPLY_USAGE], 0);
    drop(options);

    let Some(info) = get_stash_info(&args[..argc]).filter(|info| !info.is_ambiguous) else { return -1 };
    let label = |label: RefCell<OptString>| label.borrow().as_deref().map(<[u8]>::to_vec);
    let labels = Labels { ours: label(ours), theirs: label(theirs), base: label(base) };
    do_apply_stash(prefix, &info, index.get(), quiet.get() != 0, labels)
}

fn reflog_is_empty(refname: &[u8]) -> bool {
    get_main_ref_store(the_repository()).for_each_reflog_ent(refname, &mut |_| 1) == 0
}

fn do_drop_stash(info: &StashInfo, quiet: bool) -> i32 {
    let flags = EXPIRE_REFLOGS_REWRITE | EXPIRE_REFLOGS_UPDATE_REF;
    if reflog_delete(the_repository(), &info.revision, flags, false) != 0 {
        return error!("{}: Could not drop stash entry", b(&info.revision));
    }
    if !quiet {
        printf!("Dropped {} ({})\n", b(&info.revision), info.w_commit);
    }

    if reflog_is_empty(REF_STASH) {
        do_clear_stash();
    }
    0
}

fn get_stash_info_assert(args: &[Vec<u8>]) -> Option<StashInfo> {
    let info = get_stash_info(args)?;
    if !info.is_stash_ref {
        error!("'{}' is not a stash reference", b(&info.revision));
        return None;
    }
    Some(info)
}

fn drop_stash(mut args: Vec<Vec<u8>>, prefix: Prefix, _repo: Option<&'static Repository>) -> i32 {
    let quiet = Cell::new(0i32);
    let options = [opt_quiet(&quiet, "be quiet, only report errors")];
    let argc = parse_options(&mut args, prefix, &options, &[DROP_USAGE], 0);
    drop(options);

    get_stash_info_assert(&args[..argc]).map_or(-1, |info| do_drop_stash(&info, quiet.get() != 0))
}

fn pop_stash(mut args: Vec<Vec<u8>>, prefix: Prefix, _repo: Option<&'static Repository>) -> i32 {
    let (quiet, index) = (Cell::new(0i32), Cell::new(USE_INDEX.load(Relaxed)));
    let options = [
        opt_quiet(&quiet, "be quiet, only report errors"),
        opt_bool(0, "index", &index, "attempt to recreate the index"),
    ];
    let argc = parse_options(&mut args, prefix, &options, &[POP_USAGE], 0);
    drop(options);
    let quiet = quiet.get() != 0;

    let Some(info) = get_stash_info_assert(&args[..argc]) else { return -1 };
    match do_apply_stash(prefix, &info, index.get(), quiet, Labels::default()) {
        0 => do_drop_stash(&info, quiet),
        ret => {
            printf!("The stash entry is kept in case you need it again.\n");
            ret
        }
    }
}

fn branch_stash(mut args: Vec<Vec<u8>>, prefix: Prefix, _repo: Option<&'static Repository>) -> i32 {
    let argc = parse_options(&mut args, prefix, &[], &[BRANCH_USAGE], 0);
    let [branch, rest @ ..] = &args[..argc] else {
        eprintf!("No branch name specified\n");
        return -1;
    };

    let Some(info) = get_stash_info(rest).filter(|info| !info.is_ambiguous) else { return -1 };

    let mut cp = git_command(&["checkout", "-b"]);
    cp.arg(branch);
    cp.arg(info.b_commit.to_string());
    let mut ret = run_command(&mut cp);
    if ret == 0 {
        ret = do_apply_stash(prefix, &info, true, false, Labels::default());
    }
    if ret == 0 && info.is_stash_ref {
        ret = do_drop_stash(&info, false);
    }
    ret
}

fn list_stash(mut args: Vec<Vec<u8>>, prefix: Prefix, _repo: Option<&'static Repository>) -> i32 {
    let argc = parse_options(&mut args, prefix, &[], &[LIST_USAGE], PARSE_OPT_KEEP_UNKNOWN_OPT);

    if !get_main_ref_store(the_repository()).ref_exists(REF_STASH) {
        return 0;
    }

    let mut cp = git_command(&["log", "--format=%gd: %gs", "-g", "--first-parent"]);
    cp.args(&args[..argc]);
    cp.arg(REF_STASH);
    cp.arg("--");
    run_command(&mut cp)
}

fn git_stash_config(var: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
    let setting = match var {
        b"stash.showstat" => &SHOW_STAT,
        b"stash.showpatch" => &SHOW_PATCH,
        b"stash.showincludeuntracked" => &SHOW_INCLUDE_UNTRACKED,
        b"stash.index" => &USE_INDEX,
        _ => return git_diff_basic_config(var, value, kvi),
    };
    setting.store(git_config_bool(var, value), Relaxed);
    0
}

fn diff_include_untracked(info: &StashInfo, u_tree: &ObjectId, diff_opt: &mut DiffOptions) {
    let r = the_repository();
    let buffers = [&info.w_commit, u_tree].map(|oid| {
        let Some(tree) = parse_tree_indirect(r, oid).filter(|tree| tree.parse(r) >= 0) else {
            die!("failed to parse tree");
        };
        tree.buffer().unwrap_or_default()
    });
    let tree_desc: Vec<_> = buffers.iter().map(|buf| TreeDesc::new(r.hash_algo(), buf)).collect();

    let mut unpack_tree_opt = UnpackTreesOptions::new(r.index());
    unpack_tree_opt.dst_index = Some(r.index());
    unpack_tree_opt.merge = true;
    unpack_tree_opt.func = Some(Box::new(stash_worktree_untracked_merge));

    if unpack_trees(&tree_desc, &unpack_tree_opt) != 0 {
        die!("failed to unpack trees");
    }

    do_diff_cache(&info.b_commit, diff_opt);
}

fn show_stash(mut args: Vec<Vec<u8>>, prefix: Prefix, _repo: Option<&'static Repository>) -> i32 {
    const UNTRACKED_NONE: i32 = 0;
    const UNTRACKED_INCLUDE: i32 = 1;
    const UNTRACKED_ONLY: i32 = 2;

    let r = the_repository();
    let include = SHOW_INCLUDE_UNTRACKED.load(Relaxed);
    let show_untracked = Cell::new(if include { UNTRACKED_INCLUDE } else { UNTRACKED_NONE });
    let options = [
        opt_set_int(
            b'u',
            "include-untracked",
            &show_untracked,
            "include untracked files in the stash",
            UNTRACKED_INCLUDE,
        ),
        opt_set_int(0, "only-untracked", &show_untracked, "only show untracked files in the stash", UNTRACKED_ONLY)
            .flags(PARSE_OPT_NONEG),
    ];

    init_diff_ui_defaults();
    repo_config(Some(r), &mut |var, value, ctx| git_diff_ui_config(var, value, ctx));
    let mut rev = RevInfo::new(r, prefix);

    let argc = parse_options(
        &mut args,
        prefix,
        &options,
        &[SHOW_USAGE],
        PARSE_OPT_KEEP_ARGV0 | PARSE_OPT_KEEP_UNKNOWN_OPT | PARSE_OPT_KEEP_DASHDASH,
    );

    args.truncate(argc);
    let argv0 = args.remove(0);
    let (mut revision_args, stash_args): (Vec<_>, Vec<_>) = args.into_iter().partition(|arg| arg.starts_with(b"-"));
    revision_args.insert(0, argv0);

    let Some(info) = get_stash_info(&stash_args).filter(|info| !info.is_ambiguous) else { return -1 };

    // The config settings are applied only if there are not passed
    // any options.
    if revision_args.len() == 1 {
        let (show_stat, show_patch) = (SHOW_STAT.load(Relaxed), SHOW_PATCH.load(Relaxed));
        if show_stat {
            rev.diffopt.output_format = DIFF_FORMAT_DIFFSTAT;
        }
        if show_patch {
            rev.diffopt.output_format |= DIFF_FORMAT_PATCH;
        }
        if !show_stat && !show_patch {
            return 0;
        }
    }

    if setup_revisions(revision_args, &mut rev, None).len() > 1 {
        usage_with_options(&[SHOW_USAGE], &options);
    }
    if rev.diffopt.output_format == 0 {
        rev.diffopt.output_format = DIFF_FORMAT_PATCH;
        diff_setup_done(&mut rev.diffopt);
    }

    rev.diffopt.flags.recursive = true;
    setup_diff_pager(&rev.diffopt);
    match (show_untracked.get(), &info.u_tree) {
        (UNTRACKED_ONLY, None) => {}
        (UNTRACKED_ONLY, Some(u_tree)) => diff_root_tree_oid(u_tree, b"", &mut rev.diffopt),
        (UNTRACKED_INCLUDE, Some(u_tree)) => diff_include_untracked(&info, u_tree, &mut rev.diffopt),
        _ => diff_tree_oid(Some(&info.b_commit), Some(&info.w_commit), b"", &mut rev.diffopt),
    }
    rev.log_tree_diff_flush();

    diff_result_code(&rev.diffopt)
}

fn do_store_stash(w_commit: &ObjectId, stash_msg: Option<&[u8]>, quiet: bool) -> i32 {
    assert_stash_like(w_commit.to_string().as_bytes());

    let stash_msg = stash_msg.unwrap_or(b"Created via \"git stash store\".");
    let onerr = if quiet { ActionOnErr::Quiet } else { ActionOnErr::Msg };
    let refs = get_main_ref_store(the_repository());
    if refs.update_ref(Some(stash_msg), REF_STASH, w_commit, None, REF_FORCE_CREATE_REFLOG, onerr) != 0 {
        if !quiet {
            eprintf!("Cannot update {} with {}\n", b(REF_STASH), w_commit);
        }
        return -1;
    }
    0
}

fn store_stash(mut args: Vec<Vec<u8>>, prefix: Prefix, _repo: Option<&'static Repository>) -> i32 {
    let quiet = Cell::new(0i32);
    let stash_msg = RefCell::new(OptString::None);
    let options = [opt_quiet(&quiet, "be quiet"), opt_string(b'm', "message", &stash_msg, "message", "stash message")];
    let argc = parse_options(&mut args, prefix, &options, &[STORE_USAGE], PARSE_OPT_KEEP_UNKNOWN_OPT);
    drop(options);
    let quiet = quiet.get() != 0;

    let [commit] = &args[..argc] else {
        if !quiet {
            eprintf!("\"git stash store\" requires one <commit> argument\n");
        }
        return -1;
    };

    let flags = if quiet { GET_OID_QUIETLY } else { 0 };
    let Ok(obj) = repo_get_oid_with_flags(the_repository(), commit, flags) else {
        if !quiet {
            eprintf!("Cannot update {} with {}\n", b(REF_STASH), b(commit));
        }
        return -1;
    };

    do_store_stash(&obj, stash_msg.borrow().as_deref(), quiet)
}

fn originals(ps: &Pathspec) -> impl Iterator<Item = &[u8]> {
    ps.items.iter().map(|item| item.original.as_slice())
}

/// Returns the names of untracked files, each with a NUL: will be fed to
/// update-index -z
fn get_untracked_files(ps: &Pathspec, include_untracked: i32) -> Vec<u8> {
    let mut dir = DirStruct::default();
    if include_untracked != INCLUDE_ALL_FILES {
        dir.setup_standard_excludes();
    }

    fill_directory(&mut dir, &the_repository().index(), ps);
    let mut untracked_files = Vec::new();
    for name in &dir.entries {
        untracked_files.extend_from_slice(name);
        untracked_files.push(0);
    }
    untracked_files
}

/// Also returns true if there is no commit.
fn check_changes_tracked_files(ps: &Pathspec) -> bool {
    let r = the_repository();
    // No initial commit.
    if repo_get_oid(r, b"HEAD").is_none() {
        return true;
    }

    let mut rev = RevInfo::new(r, None);
    rev.prune_data = ps.clone();

    rev.diffopt.flags.quick = true;
    rev.diffopt.flags.ignore_submodules = true;
    rev.abbrev = 0;

    rev.add_head_to_pending();
    diff_setup_done(&mut rev.diffopt);

    run_diff_index(&mut rev, DIFF_INDEX_CACHED);
    if diff_result_code(&rev.diffopt) != 0 {
        return true;
    }

    run_diff_files(&mut rev, 0);
    diff_result_code(&rev.diffopt) != 0
}

/// Writes the temporary index as a tree.
fn write_stash_index_as_tree() -> Option<ObjectId> {
    IndexState::new(the_repository()).write_as_tree(stash_index_path(), 0, None).ok()
}

/// Returns the commit with the untracked files.
fn save_untracked_files(msg: &[u8], files: &[u8]) -> Option<ObjectId> {
    let mut cp_upd_index = stash_index_command(&["update-index", "-z", "--add", "--remove", "--stdin"]);
    let commit = (pipe_command(&mut cp_upd_index, Some(files), None, None) == 0)
        .then(write_stash_index_as_tree)
        .flatten()
        .and_then(|u_tree| commit_tree(&[b"untracked files on ", msg, b"\n"].concat(), &u_tree, None, None, None));
    remove_path(stash_index_path());
    commit
}

/// Why no stash was created.
#[derive(Clone, Copy, PartialEq, Eq)]
enum NotCreated {
    Error,
    /// No changes were stashed
    Empty,
    /// There were no changes to stash
    NoChanges,
}

/// Returns the tree of the working tree and the patch from HEAD.
fn stash_staged(quiet: bool) -> Result<(ObjectId, Vec<u8>), NotCreated> {
    let r = the_repository();
    let w_tree = IndexState::new(r).write_as_tree(r.index_file(), 0, None).map_err(|_| NotCreated::Error)?;

    let args = ["diff-tree", "-p", "--binary", "--no-color", "-U1", "HEAD", &w_tree.to_string(), "--"];
    let mut patch = Vec::new();
    if capture_command(&mut git_command(&args), &mut patch, 0) != 0 {
        return Err(NotCreated::Error);
    }

    if patch.is_empty() {
        if !quiet {
            eprintf!("No staged changes\n");
        }
        return Err(NotCreated::Empty);
    }
    Ok((w_tree, patch))
}

fn stash_patch(
    b_commit: &ObjectId,
    ps: &Pathspec,
    quiet: bool,
    interactive_opts: &InteractiveOptions,
) -> Result<(ObjectId, Vec<u8>), NotCreated> {
    remove_path(stash_index_path());
    let ret = stash_patch_1(b_commit, ps, quiet, interactive_opts);
    remove_path(stash_index_path());
    ret
}

fn stash_patch_1(
    b_commit: &ObjectId,
    ps: &Pathspec,
    quiet: bool,
    interactive_opts: &InteractiveOptions,
) -> Result<(ObjectId, Vec<u8>), NotCreated> {
    const INDEX_ENVIRONMENT: &str = "GIT_INDEX_FILE";
    let r = the_repository();
    let head_tree = lookup_commit(r, b_commit)
        .filter(|commit| commit.parse(r) == 0)
        .and_then(|commit| commit.tree_oid(r))
        .ok_or(NotCreated::Error)?;

    if create_index_from_tree(&head_tree, stash_index_path(), true) != 0 {
        return Err(NotCreated::Error);
    }

    // Find out what the user wants.
    let old_repo_index_file = r.index_file.replace(Some(stash_index_path()));
    let old_index_env = getenv(INDEX_ENVIRONMENT);
    setenv(INDEX_ENVIRONMENT, stash_index_path());

    let failed = run_add_p(r, AddPMode::Stash, interactive_opts, None, ps, 0) != 0;

    r.index_file.set(old_repo_index_file);
    match old_index_env {
        Some(old) if !old.is_empty() => setenv(INDEX_ENVIRONMENT, &old),
        _ => unsetenv(INDEX_ENVIRONMENT),
    }

    // State of the working tree.
    let w_tree = write_stash_index_as_tree().ok_or(NotCreated::Error)?;

    let mut patch = Vec::new();
    let args = ["diff-tree", "-p", "-U1", "HEAD", "--no-color", &w_tree.to_string(), "--"];
    if capture_command(&mut git_command(&args), &mut patch, 0) != 0 {
        return Err(NotCreated::Error);
    }

    if patch.is_empty() {
        if !quiet {
            eprintf!("No changes selected\n");
        }
        return Err(NotCreated::Empty);
    }
    if failed { Err(NotCreated::Empty) } else { Ok((w_tree, patch)) }
}

/// Returns the tree of the working tree.
fn stash_working_tree(b_commit: &ObjectId, i_tree: &ObjectId, ps: &Pathspec) -> Option<ObjectId> {
    let w_tree = stash_working_tree_1(b_commit, i_tree, ps);
    remove_path(stash_index_path());
    w_tree
}

fn stash_working_tree_1(b_commit: &ObjectId, i_tree: &ObjectId, ps: &Pathspec) -> Option<ObjectId> {
    let r = the_repository();
    let mut rev = RevInfo::new(r, None);
    rev.prune_data = ps.clone();

    if create_index_from_tree(i_tree, stash_index_path(), false) != 0 {
        return None;
    }

    let diff_output = Rc::new(RefCell::new(Vec::new()));
    let output = diff_output.clone();
    rev.diffopt.output_format = DIFF_FORMAT_CALLBACK;
    rev.diffopt.format_callback = Some(Rc::new(move |queue, _| {
        let mut output = output.borrow_mut();
        for p in queue {
            let path = p.one.path.borrow();
            if !is_path_a_directory(&path) {
                output.extend_from_slice(&path);
                // NUL-terminate: will be fed to update-index -z
                output.push(0);
            }
        }
    }));

    rev.add_pending_object(r.parse_object(b_commit), b"");
    run_diff_index(&mut rev, 0);

    let args = ["update-index", "--ignore-skip-worktree-entries", "-z", "--add", "--remove", "--stdin"];
    if pipe_command(&mut stash_index_command(&args), Some(&diff_output.borrow()), None, None) != 0 {
        return None;
    }

    write_stash_index_as_tree()
}

/// What to stash, and how.
struct PushOptions {
    quiet: bool,
    /// -1 if not given.
    keep_index: i32,
    patch_mode: bool,
    interactive_opts: InteractiveOptions,
    include_untracked: i32,
    only_staged: bool,
}

struct Created {
    w_commit: ObjectId,
    i_tree: ObjectId,
    patch: Vec<u8>,
}

fn do_create_stash(ps: &Pathspec, stash_msg_buf: &mut Vec<u8>, o: &PushOptions) -> Result<Created, NotCreated> {
    let r = the_repository();
    let fail = |msg: &str| {
        if !o.quiet {
            eprintf!("{}\n", msg);
        }
        NotCreated::Error
    };

    prepare_fallback_ident(b"git stash", b"git@stash");

    if r.refresh_and_write_index(REFRESH_QUIET, 0, false, None, None, None) < 0 {
        error!("could not write index");
        return Err(NotCreated::Error);
    }

    let b_commit = repo_get_oid(r, b"HEAD").ok_or_else(|| fail("You do not have the initial commit yet"))?;
    let head_commit = lookup_commit(r, &b_commit).unwrap_or_else(|| BUG!("{} is not a commit", b_commit));

    let has_changes = check_changes_tracked_files(ps);
    let untracked_files =
        if o.include_untracked != 0 { get_untracked_files(ps, o.include_untracked) } else { Vec::new() };
    if !has_changes && untracked_files.is_empty() {
        return Err(NotCreated::NoChanges);
    }

    let head = get_main_ref_store(r).resolve_ref_unsafe(b"HEAD", 0).ok();
    let branch_name = head
        .filter(|head| head.flags & REF_ISSYMREF != 0)
        .and_then(|head| head.name.strip_prefix(b"refs/heads/").map(<[u8]>::to_vec))
        .unwrap_or_else(|| b"(no branch)".to_vec());

    let head_short_sha1 = repo_find_unique_abbrev(r, &head_commit.object.oid, DEFAULT_ABBREV.get());
    let mut msg = xstrfmt!("{}: {} ", b(&branch_name), head_short_sha1);
    pp_commit_easy(CmitFmt::Oneline, head_commit, &mut msg);

    let label = [b"index on ", msg.as_slice(), b"\n"].concat();
    let i_tree = r.index().write_as_tree(r.index_file(), 0, None).ok();
    let index =
        i_tree.and_then(|i_tree| Some((i_tree, commit_tree(&label, &i_tree, list_from([head_commit]), None, None)?)));
    let (i_tree, i_commit) = index.ok_or_else(|| fail("Cannot save the current index state"))?;

    let mut u_commit = None;
    if o.include_untracked != 0 {
        let commit = save_untracked_files(&msg, &untracked_files);
        u_commit = Some(commit.ok_or_else(|| fail("Cannot save the untracked files"))?);
    }

    let explain = |why, msg| if why == NotCreated::Error { fail(msg) } else { why };
    let (w_tree, patch) = if o.patch_mode {
        stash_patch(&b_commit, ps, o.quiet, &o.interactive_opts)
            .map_err(|why| explain(why, "Cannot save the current worktree state"))?
    } else if o.only_staged {
        stash_staged(o.quiet).map_err(|why| explain(why, "Cannot save the current staged state"))?
    } else {
        let w_tree = stash_working_tree(&b_commit, &i_tree, ps);
        (w_tree.ok_or_else(|| fail("Cannot save the current worktree state"))?, Vec::new())
    };

    *stash_msg_buf = if stash_msg_buf.is_empty() {
        [b"WIP on ", msg.as_slice()].concat()
    } else {
        [b"On ", branch_name.as_slice(), b": ", stash_msg_buf].concat()
    };

    let others = [Some(i_commit), u_commit].into_iter().flatten().filter_map(|oid| lookup_commit(r, &oid));
    let parents = list_from([head_commit].into_iter().chain(others));
    let w_commit = commit_tree(stash_msg_buf, &w_tree, parents, None, None)
        .ok_or_else(|| fail("Cannot record working tree state"))?;
    Ok(Created { w_commit, i_tree, patch })
}

fn create_stash(args: Vec<Vec<u8>>, _prefix: Prefix, _repo: Option<&'static Repository>) -> i32 {
    // Starting with args[1], since args[0] is "create"
    let mut stash_msg_buf = args[1..].join(&b' ');

    the_repository().read_index();
    let opts = PushOptions {
        quiet: false,
        keep_index: 0,
        patch_mode: false,
        interactive_opts: InteractiveOptions::default(),
        include_untracked: 0,
        only_staged: false,
    };
    match do_create_stash(&Pathspec::default(), &mut stash_msg_buf, &opts) {
        Ok(created) => {
            printf!("{}\n", created.w_commit);
            0
        }
        Err(NotCreated::Error) => -1,
        // Do not return an error if there are no changes
        Err(_) => 0,
    }
}

fn do_push_stash(ps: &Pathspec, stash_msg: Option<&[u8]>, mut o: PushOptions) -> i32 {
    let r = the_repository();
    let quiet = o.quiet;
    if o.patch_mode && o.keep_index == -1 {
        o.keep_index = 1;
    }

    if o.patch_mode && o.include_untracked != 0 {
        eprintf!("Can't use --patch and --include-untracked or --all at the same time\n");
        return -1;
    }

    // --patch overrides --staged
    if o.patch_mode {
        o.only_staged = false;
    }

    if o.only_staged && o.include_untracked != 0 {
        eprintf!("Can't use --staged and --include-untracked or --all at the same time\n");
        return -1;
    }

    r.read_index();
    if o.include_untracked == 0 && ps.nr() != 0 {
        let index = r.index();
        let mut ps_matched = vec![0; ps.nr()];

        if pathspec_needs_expanded_index(&index, ps) {
            index.ensure_full_index();
        }
        for i in 0..index.nr() {
            ce_path_match(&index, &index.ce(i), ps, Some(&mut ps_matched));
        }

        if report_path_error(&ps_matched, ps) != 0 {
            eprintf!("Did you forget to 'git add'?\n");
            return -1;
        }
    }

    if !get_main_ref_store(r).reflog_exists(REF_STASH) && do_clear_stash() != 0 {
        if !quiet {
            eprintf!("Cannot initialize stash\n");
        }
        return -1;
    }

    let mut stash_msg_buf = stash_msg.unwrap_or_default().to_vec();
    let created = match do_create_stash(ps, &mut stash_msg_buf, &o) {
        Ok(created) => created,
        Err(NotCreated::NoChanges) => {
            if !quiet {
                printf!("No local changes to save\n");
            }
            return 0;
        }
        Err(NotCreated::Error | NotCreated::Empty) => return -1,
    };

    if do_store_stash(&created.w_commit, Some(&stash_msg_buf), true) != 0 {
        if !quiet {
            eprintf!("Cannot save the current status\n");
        }
        return -1;
    }

    if !quiet {
        printf!("Saved working directory and index state {}\n", b(&stash_msg_buf));
    }

    if o.patch_mode || o.only_staged {
        if pipe_command(&mut git_command(&["apply", "-R"]), Some(&created.patch), None, None) != 0 {
            if !quiet {
                eprintf!("Cannot remove worktree changes\n");
            }
            return -1;
        }

        if o.keep_index < 1 {
            let mut cp = git_command(&["reset", "-q", "--refresh", "--"]);
            cp.args(originals(ps));
            if run_command(&mut cp) != 0 {
                return -1;
            }
        }
        return 0;
    }

    if o.include_untracked != 0 && ps.nr() == 0 {
        let mut cp = git_command(&["clean", "--force", "--quiet", "-d", ":/"]);
        if let Some(cwd) = original_cwd() {
            cp.dir = Some(cwd.to_vec());
            cp.env.push([b"GIT_WORK_TREE=", r.work_tree().unwrap_or_default()].concat());
        }
        if o.include_untracked == INCLUDE_ALL_FILES {
            cp.arg("-x");
        }
        if run_command(&mut cp) != 0 {
            return -1;
        }
    }
    r.index().discard();
    if ps.nr() != 0 {
        let mut cp_add = git_command(&["add"]);
        if o.include_untracked == 0 {
            cp_add.arg("-u");
        }
        if o.include_untracked == INCLUDE_ALL_FILES {
            cp_add.arg("--force");
        }
        cp_add.arg("--");
        cp_add.args(originals(ps));
        if run_command(&mut cp_add) != 0 {
            return -1;
        }

        let mut cp_diff = git_command(&["diff-index", "-p", "--no-color", "--cached", "--binary", "HEAD", "--"]);
        cp_diff.args(originals(ps));
        let mut out = Vec::new();
        if capture_command(&mut cp_diff, &mut out, 0) != 0 {
            return -1;
        }

        if pipe_command(&mut git_command(&["apply", "--index", "-R"]), Some(&out), None, None) != 0 {
            return -1;
        }
    } else {
        // BUG: this nukes untracked files in the way
        let args = ["reset", "--hard", "-q", "--no-recurse-submodules"];
        if run_command(&mut git_command(&args)) != 0 {
            return -1;
        }
    }

    // When keeping staged entries, we need to reset the working
    // directory to match the state of our index. This can be
    // skipped when the index is the empty tree, because there is
    // nothing to reset in that case:
    //
    //   - When the index has any file, regardless of whether
    //     staged or not, the tree cannot be empty by definition
    //     and thus we enter the condition.
    //
    //   - When the index has no files, the only thing we need to
    //     care about is untracked files when `--include-untracked`
    //     is given. But as we already execute git-clean(1) further
    //     up to delete such untracked files we don't have to do
    //     anything here, either.
    //
    // We thus skip calling git-checkout(1) in this case, also
    // because running it on an empty tree will cause it to fail
    // due to the pathspec not matching anything.
    if o.keep_index == 1 && created.i_tree != *r.hash_algo().empty_tree() {
        let mut cp = git_command(&["checkout", "--no-overlay", &created.i_tree.to_string(), "--"]);
        if ps.nr() == 0 {
            cp.arg(":/");
        } else {
            cp.args(originals(ps));
        }
        if run_command(&mut cp) != 0 {
            return -1;
        }
    }
    0
}

/// The variables of the options that `push` and `save` have in common.
struct PushCells {
    keep_index: Cell<i32>,
    only_staged: Cell<bool>,
    patch_mode: Cell<bool>,
    auto_advance: Cell<bool>,
    context: Cell<i32>,
    interhunkcontext: Cell<i32>,
    quiet: Cell<i32>,
    include_untracked: Cell<i32>,
    stash_msg: RefCell<OptString>,
}

impl PushCells {
    fn new() -> PushCells {
        PushCells {
            keep_index: Cell::new(-1),
            only_staged: Cell::new(false),
            patch_mode: Cell::new(false),
            auto_advance: Cell::new(true),
            context: Cell::new(-1),
            interhunkcontext: Cell::new(-1),
            quiet: Cell::new(0),
            include_untracked: Cell::new(0),
            stash_msg: RefCell::default(),
        }
    }

    fn options(&self) -> Vec<Opt<'_>> {
        vec![
            opt_bool(b'k', "keep-index", &self.keep_index, "keep index"),
            opt_bool(b'S', "staged", &self.only_staged, "stash staged changes only"),
            opt_bool(b'p', "patch", &self.patch_mode, "stash in patch mode"),
            opt_bool(
                0,
                "auto-advance",
                &self.auto_advance,
                "auto advance to the next file when selecting hunks interactively",
            ),
            opt_diff_unified(&self.context),
            opt_diff_interhunk_context(&self.interhunkcontext),
            opt_quiet(&self.quiet, "quiet mode"),
            opt_bool(b'u', "include-untracked", &self.include_untracked, "include untracked files in stash"),
            opt_set_int(b'a', "all", &self.include_untracked, "include ignore files", INCLUDE_ALL_FILES),
            opt_string(b'm', "message", &self.stash_msg, "message", "stash message"),
        ]
    }

    fn check_requires_patch(&self) {
        if self.patch_mode.get() {
            return;
        }
        for (given, option) in [
            (self.context.get() != -1, "--unified"),
            (self.interhunkcontext.get() != -1, "--inter-hunk-context"),
            (!self.auto_advance.get(), "--no-auto-advance"),
        ] {
            if given {
                die!("the option '{}' requires '{}'", option, "--patch");
            }
        }
    }

    fn check_not_negative(&self) {
        if self.context.get() < -1 {
            die!("'{}' cannot be negative", "--unified");
        }
        if self.interhunkcontext.get() < -1 {
            die!("'{}' cannot be negative", "--inter-hunk-context");
        }
    }

    fn push(&self, ps: &Pathspec, stash_msg: Option<&[u8]>) -> i32 {
        let opts = PushOptions {
            quiet: self.quiet.get() != 0,
            keep_index: self.keep_index.get(),
            patch_mode: self.patch_mode.get(),
            interactive_opts: InteractiveOptions {
                context: self.context.get(),
                interhunkcontext: self.interhunkcontext.get(),
                auto_advance: self.auto_advance.get(),
            },
            include_untracked: self.include_untracked.get(),
            only_staged: self.only_staged.get(),
        };
        do_push_stash(ps, stash_msg, opts)
    }
}

fn push_stash(mut args: Vec<Vec<u8>>, prefix: Prefix, push_assumed: bool) -> i32 {
    let cells = PushCells::new();
    let pathspec_file_nul = Cell::new(false);
    let pathspec_from_file = RefCell::new(OptString::None);
    let mut force_assume = false;

    let mut argc = 0;
    if !args.is_empty() {
        let mut options = cells.options();
        options.push(opt_pathspec_from_file(&pathspec_from_file));
        options.push(opt_pathspec_file_nul(&pathspec_file_nul));
        let mut flags = PARSE_OPT_KEEP_DASHDASH;
        if push_assumed {
            flags |= PARSE_OPT_STOP_AT_NON_OPTION;
        }
        argc = parse_options(&mut args, prefix, &options, if push_assumed { USAGE } else { &[PUSH_USAGE] }, flags);
        force_assume = cells.patch_mode.get();
    }

    let mut args = &args[..argc];
    if let Some(first) = args.first() {
        if first == b"--" {
            args = &args[1..];
        } else if push_assumed && !force_assume {
            die!("subcommand wasn't specified; 'push' can't be assumed due to unexpected token '{}'", b(first));
        }
    }

    const FLAGS: u32 = PATHSPEC_PREFER_FULL | PATHSPEC_PREFIX_ORIGIN;
    let mut ps = parse_pathspec(0, FLAGS, prefix, args);

    if let Some(file) = pathspec_from_file.borrow().as_deref() {
        if cells.patch_mode.get() {
            die!("options '{}' and '{}' cannot be used together", "--pathspec-from-file", "--patch");
        }
        if cells.only_staged.get() {
            die!("options '{}' and '{}' cannot be used together", "--pathspec-from-file", "--staged");
        }
        if ps.nr() != 0 {
            die!("'{}' and pathspec arguments cannot be used together", "--pathspec-from-file");
        }
        ps = parse_pathspec_file(0, FLAGS, prefix, file, pathspec_file_nul.get());
    } else if pathspec_file_nul.get() {
        die!("the option '{}' requires '{}'", "--pathspec-file-nul", "--pathspec-from-file");
    }

    cells.check_requires_patch();
    cells.check_not_negative();

    cells.push(&ps, cells.stash_msg.borrow().as_deref())
}

fn push_stash_unassumed(args: Vec<Vec<u8>>, prefix: Prefix, _repo: Option<&'static Repository>) -> i32 {
    push_stash(args, prefix, false)
}

fn save_stash(mut args: Vec<Vec<u8>>, prefix: Prefix, _repo: Option<&'static Repository>) -> i32 {
    let cells = PushCells::new();
    let argc = parse_options(&mut args, prefix, &cells.options(), &[SAVE_USAGE], PARSE_OPT_KEEP_DASHDASH);

    if argc != 0 {
        *cells.stash_msg.borrow_mut() = Some(args[..argc].join(&b' '));
    }

    cells.check_not_negative();
    cells.check_requires_patch();

    cells.push(&Pathspec::default(), cells.stash_msg.borrow().as_deref())
}

/// The message in the buffer of a commit.
fn message(buffer: &[u8]) -> Option<&[u8]> {
    buffer.windows(2).position(|window| window == b"\n\n").map(|p| &buffer[p + 2..])
}

fn write_commit_with_parents(r: &'static Repository, this: CommitRef, parents: CommitList) -> Option<ObjectId> {
    let oid = &this.object.oid;
    let buffer = this.buffer(r);
    let (Some(author), Some(committer)) =
        (find_commit_header(&buffer, "author"), find_commit_header(&buffer, "committer"))
    else {
        error!("cannot parse commit {}", oid);
        return None;
    };

    if split_ident_line(author).is_none() || split_ident_line(committer).is_none() {
        error!("invalid author or committer for {}", oid);
        return None;
    }

    let mut msg = [b"git stash: ", message(&buffer).unwrap_or_default()].concat();
    complete_line(&mut msg);

    let tree = *r.hash_algo().empty_tree();
    let out = commit_tree_extended(&msg, &tree, parents, Some(author), Some(committer), None, &[]);
    if out.is_none() {
        error!("could not write commit");
    }
    out
}

fn do_import_stash(r: &'static Repository, rev: &[u8]) -> i32 {
    const EXPECTED: &[u8] = b"git stash <git@stash> 1000684800 +0000";
    const PREFIX: &[u8] = b"git stash: ";

    let Some(chain) = repo_get_oid(r, rev) else {
        return error!("not a valid revision: {}", b(rev));
    };

    let Some(mut this) = lookup_commit_reference(r, &chain) else {
        return error!("not a commit: {}", b(rev));
    };

    // Walk the commit history, finding each stash entry, and load data into
    // the array.
    let mut items = Vec::new();
    loop {
        let oid = &this.object.oid;
        let parents: Vec<_> = list_iter(this.parents()).take(3).collect();
        let is_empty = this.tree(r).is_some_and(|tree| tree.object.oid == *r.hash_algo().empty_tree());
        if !is_empty || !matches!(parents.len(), 0 | 2) {
            return error!("{} is not a valid exported stash commit", oid);
        }

        let buffer = this.buffer(r);
        let [previous, stash] = parents[..] else {
            // We don't have any parents.  Make sure this is our
            // root commit.
            let author = find_commit_header(&buffer, "author");
            let committer = find_commit_header(&buffer, "committer");
            if author.is_none() || committer.is_none() {
                error!("cannot parse commit {}", oid);
                return 0; // as upstream
            }
            if author != Some(EXPECTED) || committer != Some(EXPECTED) {
                return error!("found root commit {} with invalid data", oid);
            }
            break;
        };

        let Some(msg) = message(&buffer) else {
            return error!("cannot parse commit {}", oid);
        };
        if !msg.starts_with(PREFIX) {
            return error!("found stash commit {} without expected prefix", oid);
        }

        if previous.parse(r) != 0 || stash.parse(r) != 0 {
            return error!("cannot parse parents of commit: {}", oid);
        }

        if check_stash_topology(r, stash) != 0 {
            return error!("{} does not look like a stash commit", stash.object.oid);
        }

        items.push(stash);
        this = previous;
    }

    // Now, walk each entry, adding it to the stash as a normal stash
    // commit.
    for this in items.into_iter().rev() {
        let oid = &this.object.oid;
        let buffer = this.buffer(r);
        let Some(msg) = message(&buffer) else {
            return error!("cannot parse commit {}", oid);
        };
        if do_store_stash(oid, Some(msg), true) != 0 {
            return error!("cannot save the stash for {}", oid);
        }
    }
    0
}

fn import_stash(mut args: Vec<Vec<u8>>, prefix: Prefix, repo: Option<&'static Repository>) -> i32 {
    let argc = parse_options(&mut args, prefix, &[], &[IMPORT_USAGE], PARSE_OPT_KEEP_DASHDASH);
    let [rev] = &args[..argc] else {
        usage_msg_opt(format_args!("a revision is required"), &[IMPORT_USAGE], &[]);
    };
    do_import_stash(repo.unwrap_or_else(the_repository), rev)
}

/// The commit, if it has the form of a stash entry.
fn lookup_stash(r: &'static Repository, oid: &ObjectId, name: &[u8]) -> Option<CommitRef> {
    let stash = lookup_commit_reference(r, oid).filter(|stash| check_stash_topology(r, *stash) == 0);
    if stash.is_none() {
        error!("{} does not look like a stash commit", b(name));
    }
    stash
}

fn do_export_stash(r: &'static Repository, ref_: Option<&[u8]>, args: &[Vec<u8>]) -> i32 {
    let refs = get_main_ref_store(r);
    // This is an arbitrary, fixed date, specifically the one used by git
    // format-patch.  The goal is merely to produce reproducible output.
    prepare_fallback_ident(b"git stash", b"git@stash");
    let ident = fmt_ident(Some(b"git stash"), Some(b"git@stash"), WantIdent::Blank, Some(b"2001-09-17T00:00:00Z"), 0);

    // First, we create a single empty commit.
    let tree = *r.hash_algo().empty_tree();
    let base = commit_tree_extended(b"", &tree, None, Some(&ident), Some(&ident), None, &[]);
    let Some(prev) = base.and_then(|base| lookup_commit_reference(r, &base)) else {
        return error!("unable to write base commit");
    };
    let mut prev = prev;

    let mut items = Vec::new();
    if args.is_empty() {
        // Walk the reflog, finding each stash entry, and load data into the
        // array.
        let mut count = 0;
        let res = refs.for_each_reflog_ent_reverse(REF_STASH, &mut |ent| {
            count += 1;
            match lookup_stash(r, &ent.new_oid, ent.new_oid.to_string().as_bytes()) {
                Some(stash) => {
                    items.push(stash);
                    0
                }
                None => -1,
            }
        });
        if res != 0 && count != 0 {
            return 0; // as upstream
        }
    } else {
        // Find each specified stash, and load data into the array.
        for arg in args {
            let revision = parse_stash_revision(Some(arg), true).unwrap_or_default();
            let Ok(oid) = repo_get_oid_with_flags(r, &revision, GET_OID_QUIETLY | GET_OID_GENTLY) else {
                return error!("unable to find stash entry {}", b(arg));
            };
            let Some(stash) = lookup_stash(r, &oid, &revision) else { return -1 };
            items.push(stash);
        }
    }

    // Now, create a set of commits identical to the regular stash commits,
    // but where their first parents form a chain to our original empty
    // base commit.
    for stash in items.into_iter().rev() {
        let Some(out) = write_commit_with_parents(r, stash, list_from([prev, stash])) else { return -1 };
        prev = lookup_commit_reference(r, &out).unwrap_or_else(|| BUG!("{} is not a commit", out));
    }
    if let Some(ref_) = ref_ {
        refs.update_ref(None, ref_, &prev.object.oid, None, 0, ActionOnErr::Die);
    } else {
        puts(prev.object.oid.to_string());
    }
    0
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExportAction {
    None,
    Print,
}

fn export_stash(mut args: Vec<Vec<u8>>, prefix: Prefix, repo: Option<&'static Repository>) -> i32 {
    let ref_ = RefCell::new(OptString::None);
    let action = Cell::new(ExportAction::None);
    let options = [
        opt_cmdmode(0, "print", &action, "print the object ID instead of writing it to a ref", ExportAction::Print),
        opt_string(0, "to-ref", &ref_, "ref", "save the data to the given ref"),
    ];
    let argc = parse_options(&mut args, prefix, &options, &[EXPORT_USAGE], PARSE_OPT_KEEP_DASHDASH);
    drop(options);

    let ref_ = ref_.borrow();
    if ref_.is_some() == (action.get() == ExportAction::Print) {
        return error!("exactly one of --print and --to-ref is required");
    }
    do_export_stash(repo.unwrap_or_else(the_repository), ref_.as_deref(), &args[..argc])
}

type SubcommandFn = fn(Vec<Vec<u8>>, Prefix, Option<&'static Repository>) -> i32;

pub fn cmd_stash(mut args: Vec<Vec<u8>>, prefix: Prefix, repo: Option<&'static Repository>) -> i32 {
    let r = the_repository();
    let func: Cell<Option<SubcommandFn>> = Cell::new(None);
    let options = [
        opt_subcommand("apply", &func, apply_stash as SubcommandFn),
        opt_subcommand("clear", &func, clear_stash),
        opt_subcommand("drop", &func, drop_stash),
        opt_subcommand("pop", &func, pop_stash),
        opt_subcommand("branch", &func, branch_stash),
        opt_subcommand("list", &func, list_stash),
        opt_subcommand("show", &func, show_stash),
        opt_subcommand("store", &func, store_stash),
        opt_subcommand("create", &func, create_stash),
        opt_subcommand("push", &func, push_stash_unassumed),
        opt_subcommand("export", &func, export_stash),
        opt_subcommand("import", &func, import_stash),
        opt_subcommand("save", &func, save_stash).flags(PARSE_OPT_NOCOMPLETE),
    ];

    repo_config(Some(r), &mut |var, value, ctx| git_stash_config(var, value, ctx));

    let argc = parse_options(
        &mut args,
        prefix,
        &options,
        USAGE,
        PARSE_OPT_SUBCOMMAND_OPTIONAL | PARSE_OPT_KEEP_UNKNOWN_OPT | PARSE_OPT_KEEP_DASHDASH,
    );
    args.truncate(argc);

    r.settings_mut().command_requires_full_index = false;

    let pid = std::process::id();
    STASH_INDEX_PATH.get_or_init(|| xstrfmt!("{}.stash.{}", b(r.index_file()), pid));

    if let Some(func) = func.get() {
        // The subcommand implementations return 0 on success, a
        // negative value on failure, and STASH_APPLY_CONFLICT
        // when applying a stash entry resulted in conflicts.
        // Map failures to 128, the status die() uses, so that
        // exit status 1 unambiguously indicates conflicts.
        let ret = func(args, prefix, repo);
        return if ret < 0 { 128 } else { ret };
    }
    if args.is_empty() {
        return i32::from(push_stash_unassumed(args, prefix, repo) != 0);
    }

    // Assume 'stash push'
    args.insert(0, b"push".to_vec());
    i32::from(push_stash(args, prefix, true) != 0)
}
