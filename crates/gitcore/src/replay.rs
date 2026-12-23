//! Replaying commits onto a new location without touching the working tree, the
//! index or references. Ported from replay.c.

use crate::alloc::{CommitRef, TreeRef};
use crate::commit::{
    commit_tree_extended, find_commit_header, find_commit_subject, list_from, lookup_commit_reference_gently,
    read_commit_extra_headers,
};
use crate::environment::{DEFAULT_ABBREV, get_commit_output_encoding};
use crate::hash::ObjectId;
use crate::ident::reset_ident_date;
use crate::log_tree::get_name_decoration;
use crate::merge_ort::{MergeOptions, MergeResult, merge_finalize, merge_incore_nonrecursive};
use crate::object::ObjectType;
use crate::object_name::{repo_find_unique_abbrev, repo_get_oid, repo_peel_to_type};
use crate::pretty::repo_logmsg_reencode;
use crate::refs::{
    DecorationType, REF_ISSYMREF, RESOLVE_REF_NO_RECURSE, check_refname_format, get_main_ref_store, repo_dwim_ref,
};
use crate::repository::Repository;
use crate::revision::{BOTTOM, RevCmdlineEntry, RevInfo};
use crate::sequencer::sequencer_format_revert_message;
use crate::tree::lookup_tree;
use crate::usage::b;
use std::collections::{HashMap, HashSet};

/// Controls what happens when a replayed commit becomes empty (i.e. its tree
/// is identical to its parent's tree after the replay).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReplayEmptyCommitAction {
    /// Silently discard the empty commit.
    #[default]
    Drop,
    /// Keep the empty commit as-is.
    Keep,
    /// Abort with an error.
    Abort,
}

/// A set of options that can be passed to [`replay_revisions`].
#[derive(Default)]
pub struct ReplayRevisionsOptions {
    /// Starting point at which to create the new commits; must be a branch
    /// name. The branch will be updated to point to the rewritten commits.
    /// This option is mutually exclusive with `onto` and `revert`.
    pub advance: Option<Vec<u8>>,

    /// Starting point at which to create the new commits; must be a
    /// committish. References pointing at descendants of `onto` will be
    /// updated to point to the new commits.
    pub onto: Option<Vec<u8>>,

    /// Reference to update with the result of the replay. This will not
    /// update any refs from `onto`, `advance`, or `revert`. Ignores
    /// `contained`.
    pub ref_: Option<Vec<u8>>,

    /// Starting point at which to create revert commits; must be a branch
    /// name. The branch will be updated to point to the revert commits.
    /// This option is mutually exclusive with `onto` and `advance`.
    pub revert: Option<Vec<u8>>,

    /// Update branches that point at commits in the given revision range.
    /// Requires `onto` to be set.
    pub contained: bool,

    /// Key used to sign newly-created commits. An empty string requests the
    /// default configured signing key, and `None` disables signing.
    pub sign_commit: Option<Vec<u8>>,

    /// Controls what to do when a replayed commit becomes empty.
    pub empty: ReplayEmptyCommitAction,

    /// Whether to linearize the commits (i.e. drop merge commits).
    pub linearize: bool,
}

/// `struct replay_ref_update`
pub struct ReplayRefUpdate {
    pub refname: Vec<u8>,
    pub old_oid: ObjectId,
    pub new_oid: ObjectId,
}

/// `struct replay_result`: the set of reference updates that are caused by
/// replaying the commits.
pub type ReplayResult = Vec<ReplayRefUpdate>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReplayMode {
    Pick,
    Revert,
}

fn short_commit_name(repo: &'static Repository, commit: CommitRef) -> String {
    repo_find_unique_abbrev(repo, &commit.object.oid, DEFAULT_ABBREV.get())
}

fn peel_committish(repo: &'static Repository, name: &[u8], mode: &str) -> CommitRef {
    let Some(oid) = repo_get_oid(repo, name) else { die!("'{}' is not a valid commit-ish for {}", b(name), mode) };
    let obj = repo.parse_object_or_die(&oid, Some(name));
    repo_peel_to_type(repo, Some(name), Some(obj), ObjectType::Commit)
        .and_then(|obj| obj.as_commit())
        .unwrap_or_else(|| die!("'{}' does not point to a commit for {}", b(name), mode))
}

fn create_commit(
    repo: &'static Repository,
    tree: TreeRef,
    based_on: CommitRef,
    parent: CommitRef,
    mode: ReplayMode,
    sign_commit: Option<&[u8]>,
) -> Option<CommitRef> {
    let out_enc = get_commit_output_encoding();
    let (message, _) = repo_logmsg_reencode(repo, based_on, Some(&out_enc));
    let (body, subject_len) = find_commit_subject(&message);
    let extra = read_commit_extra_headers(repo, based_on, &["gpgsig", "gpgsig-sha256"]);

    let mut msg = Vec::new();
    let mut author = None;
    match mode {
        // For revert, use current user as author (None = use default)
        ReplayMode::Revert => {
            let parent = based_on.parents().map(|parent| parent.item.get());
            sequencer_format_revert_message(repo, &body[..subject_len], based_on, parent, false, &mut msg);
        }
        ReplayMode::Pick => {
            msg.extend_from_slice(body);
            author = find_commit_header(&message, "author");
        }
    }
    reset_ident_date();
    let parents = list_from([parent]);
    let Some(oid) = commit_tree_extended(&msg, &tree.object.oid, parents, author, None, sign_commit, &extra) else {
        error!("failed to write commit object");
        return None;
    };
    repo.parse_object(&oid)?.as_commit()
}

#[derive(Default)]
struct RefInfo {
    positive_refs: HashSet<Vec<u8>>,
    positive_refexprs: usize,
}

/// Collects the references among the positive revisions. The negative ones that
/// C also collects have no user.
fn get_ref_information(repo: &'static Repository, cmdline: &[RevCmdlineEntry]) -> RefInfo {
    let mut ref_info = RefInfo::default();
    // When the user specifies e.g.
    //   git replay origin/main..mybranch
    //   git replay ^origin/next mybranch1 mybranch2
    // we want to be able to determine where to replay the commits.  In
    // these examples, the branches are probably based on an old version
    // of either origin/main or origin/next, so we want to replay on the
    // newest version of that branch.  In contrast we would want to error
    // out if they ran
    //   git replay ^origin/master ^origin/next mybranch
    //   git replay mybranch~2..mybranch
    // the first of those because there's no unique base to choose, and
    // the second because they'd likely just be replaying commits on top
    // of the same commit and not making any difference.
    for (i, e) in cmdline.iter().enumerate() {
        let refexpr = e.name.strip_prefix(b"^").unwrap_or(&e.name);
        let (count, found) = repo_dwim_ref(repo, refexpr, false);
        if e.flags & BOTTOM != 0 {
            // Reports an object of another type, as C does while it looks up
            // the first of them.
            if let Some(item) = e.item
                && !cmdline[..i].iter().any(|e| e.flags & BOTTOM != 0)
            {
                lookup_commit_reference_gently(repo, &item.oid, true);
            }
            continue;
        }
        if count == 1
            && let Some((_, fullname)) = found
        {
            ref_info.positive_refs.insert(fullname);
        }
        ref_info.positive_refexprs += 1;
    }
    ref_info
}

/// Returns the full name of the branch and the commit it points to.
fn set_up_branch_mode(
    repo: &'static Repository,
    branch_name: &[u8],
    option_name: &str,
    rinfo: &RefInfo,
) -> (Vec<u8>, CommitRef) {
    let (1, Some((_, fullname))) = repo_dwim_ref(repo, branch_name, false) else {
        die!("argument to {} must be a reference", option_name)
    };
    let onto = peel_committish(repo, &fullname, option_name);
    if rinfo.positive_refexprs > 1 {
        die!(
            "'{}' cannot be used with multiple revision ranges because the ordering would be ill-defined",
            option_name
        );
    }
    (fullname, onto)
}

struct ReplaySetup {
    /// The reference that `--advance` or `--revert` updates
    branch: Option<Vec<u8>>,
    onto: CommitRef,
    /// The references that `--onto` updates
    update_refs: Option<HashSet<Vec<u8>>>,
}

fn set_up_replay_mode(
    repo: &'static Repository,
    cmdline: &[RevCmdlineEntry],
    opts: &ReplayRevisionsOptions,
) -> ReplaySetup {
    let rinfo = get_ref_information(repo, cmdline);
    if rinfo.positive_refexprs == 0 {
        die!("need some commits to replay");
    }

    if let Some(onto_name) = &opts.onto {
        let onto = peel_committish(repo, onto_name, "--onto");
        if rinfo.positive_refexprs < rinfo.positive_refs.len() {
            die!("all positive revisions given must be references");
        }
        return ReplaySetup { branch: None, onto, update_refs: Some(rinfo.positive_refs) };
    }
    let (branch, onto) = match (&opts.advance, &opts.revert) {
        (Some(advance), _) => set_up_branch_mode(repo, advance, "--advance", &rinfo),
        (None, Some(revert)) => set_up_branch_mode(repo, revert, "--revert", &rinfo),
        (None, None) => BUG!("expected one of onto_name, *advance_name, or *revert_name"),
    };
    ReplaySetup { branch: Some(branch), onto, update_refs: None }
}

/// Whether HEAD does not point to a branch.
pub(crate) fn head_is_detached(repo: &'static Repository) -> bool {
    let flags = match get_main_ref_store(repo).resolve_ref_unsafe(b"HEAD", RESOLVE_REF_NO_RECURSE) {
        Ok(head) => head.flags,
        Err(flags) => flags,
    };
    flags & REF_ISSYMREF == 0
}

/// Returns `None` after an error (`result.clean` is negative) or a conflict (it
/// is 0). If the commit cannot be written, `result.clean` stays 1, as in C.
fn pick_regular_commit(
    pickme: CommitRef,
    replayed_base: CommitRef,
    merge_opt: &mut MergeOptions,
    result: &mut MergeResult,
    mode: ReplayMode,
    opts: &ReplayRevisionsOptions,
) -> Option<CommitRef> {
    let repo = merge_opt.repo;
    let tree_of = |commit: CommitRef| {
        commit.tree(repo).unwrap_or_else(|| die!("unable to read tree of commit {}", commit.object.oid))
    };
    let base_tree = match pickme.parents() {
        Some(parent) => tree_of(parent.item.get()),
        None => lookup_tree(repo, repo.hash_algo().empty_tree()).expect("the empty tree is a tree"),
    };
    let replayed_base_tree = tree_of(replayed_base);
    let pickme_tree = tree_of(pickme);

    merge_opt.branch1 = short_commit_name(repo, replayed_base).into_bytes();
    let pickme_name = short_commit_name(repo, pickme);
    match mode {
        // Cherry-pick: normal order
        ReplayMode::Pick => {
            merge_opt.ancestor = Some(match pickme.parents() {
                Some(_) => format!("parent of {pickme_name}").into_bytes(),
                None => b"empty tree".to_vec(),
            });
            merge_opt.branch2 = pickme_name.into_bytes();
            merge_incore_nonrecursive(merge_opt, base_tree, replayed_base_tree, pickme_tree, result);
        }
        // Revert: swap base and pickme to reverse the diff
        ReplayMode::Revert => {
            merge_opt.branch2 = format!("parent of {pickme_name}").into_bytes();
            merge_opt.ancestor = Some(pickme_name.into_bytes());
            merge_incore_nonrecursive(merge_opt, pickme_tree, replayed_base_tree, base_tree, result);
        }
    }

    if result.clean < 0 {
        error!("merge of {} onto {} failed", pickme.object.oid, replayed_base.object.oid);
        return None;
    }
    if result.clean == 0 {
        return None;
    }
    let tree = result.tree.expect("a clean merge has a tree");

    // Handle commits that become empty
    if replayed_base_tree.object.oid == tree.object.oid && pickme_tree.object.oid != base_tree.object.oid {
        match opts.empty {
            ReplayEmptyCommitAction::Drop => return Some(replayed_base),
            ReplayEmptyCommitAction::Keep => {}
            ReplayEmptyCommitAction::Abort => {
                result.clean = error!("commit {} became empty after replay", pickme.object.oid);
                return None;
            }
        }
    }

    create_commit(repo, tree, pickme, replayed_base, mode, opts.sign_commit.as_deref())
}

/// Replay a set of commits onto a new location. Leaves both the working tree,
/// index and references untouched. Reference updates caused by the replay will
/// be recorded in `out`.
///
/// Returns 0 on success, 1 on conflict and a negative error code otherwise.
pub fn replay_revisions(revs: &mut RevInfo, opts: &ReplayRevisionsOptions, out: &mut ReplayResult) -> i32 {
    let repo = revs.repo;
    let mode = if opts.revert.is_some() { ReplayMode::Revert } else { ReplayMode::Pick };
    let detached_head = head_is_detached(repo);
    let ReplaySetup { branch, onto, update_refs } = set_up_replay_mode(repo, &revs.cmdline, opts);
    let several_refs = update_refs.as_ref().is_some_and(|refs| refs.len() > 1);

    if opts.linearize && several_refs {
        return error!("'--linearize' cannot be used with multiple branches");
    }

    let (ref_, old_oid) = match &opts.ref_ {
        Some(ref_) => {
            if several_refs {
                return error!("'--ref' cannot be used with multiple revision ranges");
            }
            if !check_refname_format(ref_, 0) || !ref_.starts_with(b"refs/") {
                return error!("'{}' is not a valid refname", b(ref_));
            }
            let old_oid = get_main_ref_store(repo).read_ref(ref_);
            (Some(ref_.clone()), old_oid.unwrap_or_else(|| repo.hash_algo().null_oid()))
        }
        None => (branch, onto.object.oid),
    };

    if !revs.prepare_walk() {
        return error!("error preparing revisions");
    }

    let mut merge_opt = MergeOptions::new_basic(repo);
    merge_opt.show_rename_progress = false;
    let mut result = MergeResult::default();
    result.clean = 1;
    let mut last_commit = Some(onto);
    let mut replayed_commits = HashMap::<ObjectId, CommitRef>::new();
    while let Some(commit) = revs.get_revision() {
        let parents = commit.parents();
        if parents.is_some_and(|parent| parent.next.get().is_some()) {
            if !opts.linearize {
                die!("replaying merge commits is not supported yet!");
            }
            // Drop the merge commit: do not pick it, leave
            // `last_commit` unchanged, and fall through to the
            // rest of the loop. As a result:
            // - refs pointing to the merge commit will be updated
            //   to `last_commit`.
            // - the next replayed commit uses `last_commit` as its
            //   `base`.
        } else {
            // Decide where to replay this commit onto.
            // If the parent commit was replayed already, the replayed result
            // can be found in `replayed_commits`. Otherwise fall back to `onto`.
            // When reverting, commits are replayed in reverse order and thus
            // its parent isn't replayed yet. Therefore revert commits are
            // always replayed onto `last_commit`.
            // Also when opts->linearize is true, set the base to
            // `last_commit` to create a single linear history.
            let base = match last_commit {
                Some(last_commit) if opts.linearize || mode == ReplayMode::Revert => last_commit,
                _ => parents
                    .and_then(|parent| replayed_commits.get(&parent.item.get().object.oid).copied())
                    .unwrap_or(onto),
            };
            last_commit = pick_regular_commit(commit, base, &mut merge_opt, &mut result, mode, opts);
        }

        let Some(new_commit) = last_commit else { break };

        // Record commit -> last_commit mapping
        if replayed_commits.insert(commit.object.oid, new_commit).is_some() {
            BUG!("Duplicate rewritten commit: {}", commit.object.oid);
        }

        // Update any necessary branches
        if ref_.is_some() {
            continue;
        }

        for decoration in get_name_decoration(commit.obj()) {
            match decoration.decoration_type {
                DecorationType::RefLocal => {}
                // We only need to update HEAD separately in case it's
                // detached. If it's not we'd already update the branch
                // it is pointing to.
                DecorationType::RefHead if detached_head => {}
                _ => continue,
            }
            if !opts.contained && !update_refs.as_ref().is_some_and(|refs| refs.contains(&decoration.name)) {
                continue;
            }
            out.push(ReplayRefUpdate {
                refname: decoration.name,
                old_oid: commit.object.oid,
                new_oid: new_commit.object.oid,
            });
        }
    }
    merge_finalize(&merge_opt, &mut result);

    if result.clean < 0 {
        return -1;
    }
    if result.clean == 0 {
        return 1;
    }
    if let Some(refname) = ref_ {
        // C dereferences a null pointer if the last commit could not be written.
        let Some(last_commit) = last_commit else { return -1 };
        out.push(ReplayRefUpdate { refname, old_oid, new_oid: last_commit.object.oid });
    }
    0
}
