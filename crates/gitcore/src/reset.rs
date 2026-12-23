//! Moves HEAD, the index and the working tree to another commit. Ported from
//! reset.c.

use crate::convert::CheckoutMetadata;
use crate::hash::ObjectId;
use crate::hook::run_hooks_l;
use crate::lockfile::{LOCK_REPORT_ON_ERROR, LockFile};
use crate::object_name::repo_get_oid;
use crate::read_cache::{COMMIT_LOCK, IndexState};
use crate::refs::{ActionOnErr, REF_NO_DEREF, get_main_ref_store};
use crate::repository::Repository;
use crate::tree::parse_tree_indirect;
use crate::tree_walk::{TreeDesc, fill_tree_descriptor};
use crate::unpack_trees::{
    UnpackReset, UnpackTreesOptions, clear_unpack_trees_porcelain, oneway_merge, setup_unpack_trees_porcelain,
    twoway_merge, unpack_trees,
};
use crate::usage::b;
use crate::wrapper::getenv;
use std::rc::Rc;

/// Request a detached checkout.
pub const RESET_WORKING_TREE_DETACH: u32 = 1 << 0;
/// Request a reset rather than a checkout.
pub const RESET_WORKING_TREE_HARD: u32 = 1 << 1;
/// Run the post-checkout hook.
pub const RESET_WORKING_TREE_RUN_POST_CHECKOUT_HOOK: u32 = 1 << 2;
/// Only update refs, do not touch the worktree.
pub const RESET_WORKING_TREE_REFS_ONLY: u32 = 1 << 3;
/// Update HEAD.
pub const RESET_WORKING_TREE_UPDATE_HEAD: u32 = 1 << 4;
/// Update ORIG_HEAD.
pub const RESET_WORKING_TREE_UPDATE_ORIG_HEAD: u32 = 1 << 5;
/// Perform a dry-run by performing the operation without updating
/// any user-visible state.
pub const RESET_WORKING_TREE_DRY_RUN: u32 = 1 << 6;

/// `struct reset_working_tree_options`
#[derive(Clone, Copy, Default)]
pub struct ResetWorkingTreeOptions<'a> {
    /// The commit to checkout/reset to. Defaults to HEAD.
    pub oid: Option<&'a ObjectId>,
    /// The commit to checkout/reset from when doing a two-way merge. This
    /// is used as one of the sides to merge.
    pub oid_from: Option<&'a ObjectId>,
    /// Optional value to set ORIG_HEAD. Defaults to HEAD.
    pub orig_head: Option<&'a ObjectId>,
    /// Optional branch to switch to.
    pub branch: Option<&'a [u8]>,
    /// Flags defined above.
    pub flags: u32,
    /// Optional reflog message for branch, defaults to head_msg.
    pub branch_msg: Option<&'a [u8]>,
    /// Optional reflog message for HEAD, if this is omitted then
    /// `default_reflog_action` must be given.
    pub head_msg: Option<&'a [u8]>,
    /// Optional reflog message for ORIG_HEAD, if this is omitted and
    /// ORIG_HEAD is updated then `default_reflog_action` must be given.
    pub orig_head_msg: Option<&'a [u8]>,
    /// Action to use in default reflog messages, only required if a ref is
    /// being updated and the reflog messages above are omitted.
    pub default_reflog_action: Option<&'a [u8]>,
}

fn update_refs(
    repo: &'static Repository,
    opts: &ResetWorkingTreeOptions<'_>,
    oid: &ObjectId,
    head: Option<&ObjectId>,
) -> i32 {
    let update_orig_head = opts.flags & RESET_WORKING_TREE_UPDATE_ORIG_HEAD != 0;
    let refs = get_main_ref_store(repo);

    let mut prefix = Vec::new();
    if (update_orig_head && opts.orig_head_msg.is_none()) || opts.head_msg.is_none() {
        let Some(default_reflog_action) = opts.default_reflog_action else {
            BUG!("default_reflog_action must be given when reflog messages are omitted");
        };
        prefix = getenv("GIT_REFLOG_ACTION").unwrap_or_else(|| default_reflog_action.to_vec());
        prefix.extend_from_slice(b": ");
    }
    let message =
        |given: Option<&[u8]>, default: &[u8]| given.map_or_else(|| [&prefix[..], default].concat(), <[u8]>::to_vec);

    if update_orig_head {
        let old_orig = repo_get_oid(repo, b"ORIG_HEAD");
        if let Some(head) = head {
            let msg = message(opts.orig_head_msg, b"updating ORIG_HEAD");
            let new = opts.orig_head.unwrap_or(head);
            refs.update_ref(Some(&msg), b"ORIG_HEAD", new, old_orig.as_ref(), 0, ActionOnErr::Msg);
        } else if old_orig.is_some() {
            refs.delete_ref(None, b"ORIG_HEAD", old_orig.as_ref(), 0);
        }
    }

    let reflog_head = message(opts.head_msg, b"updating HEAD");
    let ret = if let Some(branch) = opts.branch {
        let msg = opts.branch_msg.unwrap_or(&reflog_head);
        let ret = refs.update_ref(Some(msg), branch, oid, None, 0, ActionOnErr::Msg);
        if ret == 0 { refs.update_symref(b"HEAD", branch, Some(&reflog_head)) } else { ret }
    } else {
        let flags = if opts.flags & RESET_WORKING_TREE_DETACH != 0 { REF_NO_DEREF } else { 0 };
        refs.update_ref(Some(&reflog_head), b"HEAD", oid, head, flags, ActionOnErr::Msg)
    };
    if ret == 0 && opts.flags & RESET_WORKING_TREE_RUN_POST_CHECKOUT_HOOK != 0 {
        let head = head.copied().unwrap_or_else(|| repo.hash_algo().null_oid());
        run_hooks_l(Some(repo), "post-checkout", &[head.to_string(), oid.to_string(), "1".into()]);
    }
    ret
}

/// Moves the index and the working tree, and with the flags also HEAD, to a
/// commit. Returns 0 on success.
pub fn reset_working_tree(r: &'static Repository, opts: &ResetWorkingTreeOptions<'_>) -> i32 {
    let mut lock = LockFile::new();
    let ret = reset_working_tree_locked(r, opts, &mut lock);
    // Dropping the lock would keep it until exit.
    lock.rollback();
    ret
}

fn reset_working_tree_locked(r: &'static Repository, opts: &ResetWorkingTreeOptions<'_>, lock: &mut LockFile) -> i32 {
    let given = |flag: u32| opts.flags & flag != 0;
    let reset_hard = given(RESET_WORKING_TREE_HARD);
    let refs_only = given(RESET_WORKING_TREE_REFS_ONLY);
    let update_head = given(RESET_WORKING_TREE_UPDATE_HEAD);
    let update_orig_head = given(RESET_WORKING_TREE_UPDATE_ORIG_HEAD);
    let dry_run = given(RESET_WORKING_TREE_DRY_RUN);

    if let Some(branch) = opts.branch
        && !branch.starts_with(b"refs/")
    {
        BUG!("Not a fully qualified branch: '{}'", b(branch));
    }

    if opts.orig_head_msg.is_some() && !update_orig_head {
        BUG!("ORIG_HEAD reflog message given without updating ORIG_HEAD");
    }

    if opts.branch_msg.is_some() && opts.branch.is_none() {
        BUG!("branch reflog message given without a branch");
    }

    if update_orig_head && !update_head {
        BUG!("cannot update ORIG_HEAD without updating HEAD");
    }

    if !refs_only && !dry_run && r.hold_locked_index(lock, LOCK_REPORT_ON_ERROR) < 0 {
        return -1;
    }

    let head = opts.oid_from.copied().or_else(|| repo_get_oid(r, b"HEAD"));
    if head.is_none() && (opts.oid.is_none() || !reset_hard) {
        return error!("could not determine HEAD revision");
    }
    let Some(oid) = opts.oid.or(head.as_ref()) else { BUG!("nothing to reset to") };

    if refs_only {
        return if !dry_run && update_head { update_refs(r, opts, oid, head.as_ref()) } else { 0 };
    }

    let istate = if dry_run {
        let scratch_index = IndexState::new(r);
        scratch_index.read_from(r.index_file(), r.git_dir());
        if scratch_index.unmerged_to_stage0() < 0 {
            return error!("could not read index");
        }
        Rc::new(scratch_index)
    } else {
        if r.read_index_unmerged() < 0 {
            return error!("could not read index");
        }
        r.index()
    };

    let mut unpack_tree_opts = UnpackTreesOptions::new(istate.clone());
    setup_unpack_trees_porcelain(&mut unpack_tree_opts, if reset_hard { "reset" } else { "checkout" });
    unpack_tree_opts.head_idx = 1;
    unpack_tree_opts.dst_index = Some(istate);
    unpack_tree_opts.func = Some(if reset_hard { Box::new(oneway_merge) } else { Box::new(twoway_merge) });
    unpack_tree_opts.update = !dry_run;
    unpack_tree_opts.dry_run = dry_run;
    unpack_tree_opts.merge = true;
    unpack_tree_opts.preserve_ignored = false; // FIXME: !overwrite_ignore
    unpack_tree_opts.meta = CheckoutMetadata::new(opts.branch, Some(oid), None);
    if reset_hard {
        unpack_tree_opts.skip_cache_tree_update = true;
        unpack_tree_opts.reset = UnpackReset::ProtectUntracked;
    }

    let from = head.as_ref().filter(|_| !reset_hard);
    let buffers: Vec<_> = from.into_iter().chain([oid]).map(|oid| fill_tree_descriptor(r, Some(oid))).collect();
    let trees: Vec<_> = buffers.iter().map(|buffer| TreeDesc::new(r.hash_algo(), buffer)).collect();
    let ret = unpack_trees(&trees, &unpack_tree_opts);
    clear_unpack_trees_porcelain(&mut unpack_tree_opts);
    if ret != 0 {
        return -1;
    }

    if dry_run {
        return 0;
    }

    let Some(tree) = parse_tree_indirect(r, oid) else { return error!("unable to read tree ({})", oid) };

    let index = r.index();
    if reset_hard {
        index.prime_cache_tree(r, tree);
    }

    if !index.write_locked(lock, COMMIT_LOCK) {
        return error!("could not write index");
    }

    if update_head && (opts.oid.is_some() || update_orig_head || opts.branch.is_some()) {
        return update_refs(r, opts, oid, head.as_ref());
    }
    0
}
