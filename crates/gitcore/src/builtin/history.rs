//! `git history`. Ported from builtin/history.c.

use super::replay::apply_ref_updates;
use crate::add_patch::{ADD_P_DISALLOW_EDIT, InteractiveOptions, run_add_p_index};
use crate::advice::Advice;
use crate::alloc::{CommitRef, TreeRef};
use crate::color::GitColorbool;
use crate::commit::{
    CommitList, RevSortOrder, commit_tree_extended, find_commit_header, find_commit_subject, list_from, list_iter,
    lookup_commit_or_die, lookup_commit_reference, lookup_commit_reference_by_name, read_commit_extra_headers,
};
use crate::commit_reach::repo_is_descendant_of;
use crate::config::{git_config_bool, repo_config};
use crate::ctype::isspace;
use crate::diff::DiffFile;
use crate::editor::launch_editor;
use crate::environment::{DEFAULT_ABBREV, comment_line_str, git_default_config};
use crate::hash::ObjectId;
use crate::lockfile::LockFile;
use crate::log_tree::get_name_decoration;
use crate::merge_ort::{MergeOptions, MergeResult, merge_incore_nonrecursive};
use crate::object_name::repo_find_unique_abbrev;
use crate::parse_options::*;
use crate::path::repo_git_path;
use crate::pathspec::{
    PATHSPEC_PREFER_FULL, PATHSPEC_PREFIX_ORIGIN, PATHSPEC_SYMLINK_LEADING_PATH, Pathspec, parse_pathspec,
};
use crate::pretty::repo_logmsg_reencode;
use crate::read_cache::{COMMIT_LOCK, IndexState};
use crate::ref_filter::{
    FILTER_REFS_BRANCHES, RefArray, RefFilter, RefFormat, filter_refs, ref_sorting_options, verify_ref_format,
};
use crate::refs::{DecorationType, RESOLVE_REF_NO_RECURSE, RESOLVE_REF_READING, get_main_ref_store};
use crate::remote::AheadBehindFlags;
use crate::replay::{
    ReplayEmptyCommitAction, ReplayRefUpdate, ReplayResult, ReplayRevisionsOptions, head_is_detached, replay_revisions,
};
use crate::repository::{Repository, the_repository};
use crate::reset::{RESET_WORKING_TREE_DRY_RUN, ResetWorkingTreeOptions, reset_working_tree};
use crate::revision::{BOTTOM, RevInfo, reset_revision_walk, setup_revisions};
use crate::sequencer::{
    CommitMsgCleanupMode, ReplayAction, ReplayOpts, TODO_REPLACE_FIXUP_MSG, TodoCommand, TodoList,
    add_squash_combination_header, add_squash_message_header, cleanup_message, git_path_commit_editmsg,
    squash_subject_comment_len,
};
use crate::strbuf::{add_commented_lines, commented_addf, complete_line, stripspace};
use crate::string_list::StringList;
use crate::strmap::StrMap;
use crate::tree::parse_tree_indirect;
use crate::tree_walk::TreeDesc;
use crate::unpack_trees::{UnpackTreesOptions, unpack_trees};
use crate::usage::b;
use crate::wrapper::{fopen_write, unlink};
use crate::wt_status::{CommitWhence, WtStatus};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const DROP_USAGE: &str = "git history drop <commit> [--dry-run] [--update-refs=(branches|head)] \
    [--empty=(drop|keep|abort)] [--[no-]gpg-sign[=<key-id>]]";
const FIXUP_USAGE: &str = "git history fixup <commit> [--dry-run] [--update-refs=(branches|head)] \
    [--reedit-message] [--empty=(drop|keep|abort)] [--[no-]gpg-sign[=<key-id>]]";
const REWORD_USAGE: &str =
    "git history reword <commit> [--dry-run] [--update-refs=(branches|head)] [--[no-]gpg-sign[=<key-id>]]";
const SPLIT_USAGE: &str = "git history split <commit> [--dry-run] [--update-refs=(branches|head)] \
    [--[no-]gpg-sign[=<key-id>]] [--] [<pathspec>...]";
const SQUASH_USAGE: &str = "git history squash [--dry-run] [--update-refs=(branches|head)] [--[no-]edit] \
    [--[no-]gpg-sign[=<key-id>]] <revision-range>";

fn fill_commit_message(
    repo: &'static Repository,
    old_tree: &ObjectId,
    new_tree: &ObjectId,
    default_message: &[u8],
    action: &str,
    out: &mut Vec<u8>,
) -> i32 {
    let path = git_path_commit_editmsg();
    let comment = comment_line_str();

    let mut s = WtStatus::new(repo);
    s.branch = None;
    s.ahead_behind_flags = AheadBehindFlags::Quick;
    s.commit_template = true;
    s.display_comment_prefix = true;
    s.use_color = GitColorbool::Never;
    s.whence = CommitWhence::FromCommit;
    s.committable = true;

    let Some(stream) = fopen_write(&path, libc::O_TRUNC) else {
        return error_errno!("could not open '{}'", b(&path));
    };
    let stream = Rc::new(RefCell::new(stream));
    s.fp = DiffFile::Stream(stream.clone());

    out.extend_from_slice(default_message);
    out.push(b'\n');
    commented_addf(
        out,
        &comment,
        fmt!(
            _("Please enter the commit message for the {} changes. Lines starting\n\
            with '{}' will be ignored, and an empty message aborts the commit.\n"),
            action,
            b(&comment)
        ),
    );
    stream.borrow_mut().write(out);
    if stream.borrow().error() {
        die_errno!("could not write to '{}'", b(&path));
    }

    s.collect_changes_trees(old_tree, new_tree);
    s.print();
    s.fp = DiffFile::Stdout;
    if !Rc::into_inner(stream).is_some_and(|stream| stream.into_inner().close()) {
        die_errno!("could not write to '{}'", b(&path));
    }

    out.clear();
    if launch_editor(&path, Some(out), &[]) != 0 {
        eprintf!(_("Aborting commit as launching the editor failed.\n"));
        return -1;
    }
    stripspace(out, Some(&comment));

    cleanup_message(out, CommitMsgCleanupMode::All, false);

    if out.is_empty() {
        eprintf!(_("Aborting commit due to empty commit message.\n"));
        return -1;
    }
    0
}

/// `history_config()`
fn read_config(repo: &'static Repository, sign_commit: &RefCell<OptString>) {
    repo_config(Some(repo), &mut |var, value, kvi| {
        if var == b"commit.gpgsign" {
            *sign_commit.borrow_mut() = git_config_bool(var, value).then(Vec::new);
            return 0;
        }
        git_default_config(var, value, kvi)
    });
}

fn opt_history_gpg_sign(sign_commit: &RefCell<OptString>) -> Opt<'_> {
    opt_string(b'S', "gpg-sign", sign_commit, "key-id", "GPG-sign rewritten commits").flags(PARSE_OPT_OPTARG).defval("")
}

/// `commit_tree_ext()`: writes a commit with the authorship and the extra
/// headers of another one. If `edit` is given, the user edits its message.
#[allow(clippy::too_many_arguments)]
fn commit_tree_ext(
    repo: &'static Repository,
    action: &str,
    commit_with_message: CommitRef,
    message_template: Option<&[u8]>,
    parents: CommitList,
    old_tree: &ObjectId,
    new_tree: &ObjectId,
    sign_commit: Option<&[u8]>,
    edit: bool,
) -> Option<CommitRef> {
    // We retain authorship of the original commit.
    let (original_message, _) = repo_logmsg_reencode(repo, commit_with_message, None);
    let original_author = find_commit_header(&original_message, "author");
    let message_template = message_template.unwrap_or_else(|| find_commit_subject(&original_message).0);

    let mut commit_message = Vec::new();
    if edit {
        if fill_commit_message(repo, old_tree, new_tree, message_template, action, &mut commit_message) < 0 {
            return None;
        }
    } else {
        commit_message.extend_from_slice(message_template);
    }

    let exclude = [
        // We reencode the message, so the encoding needs to be stripped.
        "encoding",
        // We need to strip signatures as those will become invalid.
        "gpgsig",
        "gpgsig-sha256",
    ];
    let extra = read_commit_extra_headers(repo, commit_with_message, &exclude);
    let oid = commit_tree_extended(&commit_message, new_tree, parents, original_author, None, sign_commit, &extra)?;
    Some(lookup_commit_or_die(&oid, b"rewritten commit"))
}

fn commit_tree_oid(repo: &'static Repository, commit: CommitRef) -> ObjectId {
    match commit.tree(repo) {
        Some(tree) => tree.object.oid,
        None => die!("unable to read tree of commit {}", commit.object.oid),
    }
}

fn first_parent_tree_oid(repo: &'static Repository, commit: CommitRef) -> Option<ObjectId> {
    let Some(parent) = commit.parents() else { return Some(*repo.hash_algo().empty_tree()) };
    let parent = parent.item.get();
    if parent.parse(repo) != 0 {
        error!("unable to parse parent commit {}", parent.object.oid);
        return None;
    }
    Some(commit_tree_oid(repo, parent))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RefAction {
    Branches,
    Head,
}

fn opt_update_refs<'a>(action: &'a Cell<RefAction>, help: &'a str) -> Opt<'a> {
    opt_callback(0, "update-refs", "(branches|head)", help, |opt, value, unset| {
        match bug_on_opt_neg_noarg(unset, value) {
            b"branches" => action.set(RefAction::Branches),
            b"head" => action.set(RefAction::Head),
            _ => return error!("{} expects one of 'branches' or 'head'", b(opt.long_name.unwrap_or_default())),
        }
        0
    })
    .flags(PARSE_OPT_NONEG)
}

const UPDATE_REFS_HELP: &str = "control which refs should be updated";
const DRY_RUN_HELP: &str = "perform a dry-run without updating any refs";

fn setup_revwalk_args(repo: &'static Repository, args: &[Vec<u8>]) -> RevInfo {
    let mut revs = RevInfo::new(repo, None);
    if setup_revisions(args.to_vec(), &mut revs, None).len() != 1 {
        BUG!("revisions were set up with invalid argument");
    }
    revs
}

fn revwalk_contains_merges(repo: &'static Repository, args: &[Vec<u8>]) -> i32 {
    let mut revs = setup_revwalk_args(repo, &[args, &[b"--min-parents=2".to_vec()]].concat());
    if !revs.prepare_walk() {
        return error!("error preparing revisions");
    }
    if revs.get_revision().is_some() {
        return error!("replaying merge commits is not supported yet!");
    }
    reset_revision_walk();
    0
}

fn setup_revwalk(repo: &'static Repository, action: RefAction, original: CommitRef) -> Option<RevInfo> {
    let mut args: Vec<Vec<u8>> =
        ["ignored", "--reverse", "--topo-order", "--full-history"].map(|arg| arg.as_bytes().to_vec()).to_vec();

    // We only want to see commits that are descendants of the old commit.
    args.push(format!("--ancestry-path={}", original.object.oid).into_bytes());

    // Ancestry path may also show ancestors of the old commit, but we
    // don't want to see those, either.
    args.push(format!("^{}", original.object.oid).into_bytes());

    // When we're asked to update HEAD we need to verify that the commit
    // that we want to rewrite is actually an ancestor of it and, if so,
    // update it. Otherwise we'll update (or print) all descendant
    // branches.
    if action == RefAction::Head {
        let Some(head) = lookup_commit_reference_by_name(b"HEAD") else {
            error!("cannot look up HEAD");
            return None;
        };
        match repo_is_descendant_of(repo, head, &[original]) {
            None => {
                error!("cannot determine descendance");
                return None;
            }
            Some(false) => {
                error!("rewritten commit must be an ancestor of HEAD when using --update-refs=head");
                return None;
            }
            Some(true) => {}
        }
    } else {
        args.push(b"--branches".to_vec());
    }
    args.push(b"HEAD".to_vec());

    if revwalk_contains_merges(repo, &args) < 0 {
        return None;
    }
    Some(setup_revwalk_args(repo, &args))
}

fn compute_pending_ref_updates(
    revs: &mut RevInfo,
    action: RefAction,
    original: CommitRef,
    rewritten: CommitRef,
    sign_commit: OptString,
    empty: ReplayEmptyCommitAction,
    result: &mut ReplayResult,
) -> i32 {
    let detached_head = head_is_detached(revs.repo);
    let onto = Some(rewritten.object.oid.to_string().into_bytes());
    let opts = ReplayRevisionsOptions { onto, sign_commit, empty, ..Default::default() };
    let ret = replay_revisions(revs, &opts, result);
    if ret != 0 {
        return ret;
    }

    // `replay_revisions()` only updates references that are
    // ancestors of `rewritten`, so we need to manually
    // handle updating references that point to `original`.
    for decoration in get_name_decoration(original.obj()) {
        match (decoration.decoration_type, action) {
            (DecorationType::RefLocal, RefAction::Branches) | (DecorationType::RefHead, RefAction::Head) => {}
            // We only need to update HEAD separately in case it's
            // detached. If it's not we'd already update the branch
            // it is pointing to.
            (DecorationType::RefHead, RefAction::Branches) if detached_head => {}
            _ => continue,
        }
        result.push(ReplayRefUpdate {
            refname: decoration.name,
            old_oid: original.object.oid,
            new_oid: rewritten.object.oid,
        });
    }
    0
}

/// What the rewriting commands have in common after they parsed their options.
struct Rewrite {
    repo: &'static Repository,
    action: RefAction,
    dry_run: bool,
    sign_commit: OptString,
}

impl Rewrite {
    /// `handle_reference_updates()`. As in C, a conflict (1) is not reported by
    /// the callers.
    fn update_references(
        &self,
        revs: &mut RevInfo,
        original: CommitRef,
        rewritten: CommitRef,
        reflog_msg: &[u8],
        empty: ReplayEmptyCommitAction,
    ) -> i32 {
        let mut result = ReplayResult::new();
        let sign_commit = self.sign_commit.clone();
        let mut ret =
            compute_pending_ref_updates(revs, self.action, original, rewritten, sign_commit, empty, &mut result);
        if ret == 0 {
            ret = apply_ref_updates(self.repo, &result, reflog_msg, !self.dry_run);
        }
        if ret < 0 {
            return error!("failed replaying descendants");
        }
        0
    }
}

fn opt_empty<'a>(empty: &'a Cell<ReplayEmptyCommitAction>, help: &'a str) -> Opt<'a> {
    opt_callback(0, "empty", "(drop|keep|abort)", help, |_, arg, unset| {
        empty.set(match bug_on_opt_neg_noarg(unset, arg) {
            b"drop" => ReplayEmptyCommitAction::Drop,
            b"keep" => ReplayEmptyCommitAction::Keep,
            b"abort" => ReplayEmptyCommitAction::Abort,
            arg => {
                die!("unrecognized '--empty=' action '{}'; valid values are \"drop\", \"keep\", and \"abort\".", b(arg))
            }
        });
        0
    })
    .flags(PARSE_OPT_NONEG)
}

fn lookup_original(name: &[u8]) -> Option<CommitRef> {
    let original = lookup_commit_reference_by_name(name);
    if original.is_none() {
        error!("commit cannot be found: {}", b(name));
    }
    original
}

fn cmd_history_fixup(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: &'static Repository) -> i32 {
    let empty = Cell::new(ReplayEmptyCommitAction::Drop);
    let action = Cell::new(RefAction::Branches);
    let edit = Cell::new(false);
    let sign_commit = RefCell::new(None);
    let dry_run = Cell::new(false);
    let options = [
        opt_update_refs(&action, UPDATE_REFS_HELP),
        opt_bool(b'n', "dry-run", &dry_run, DRY_RUN_HELP),
        opt_bool(0, "reedit-message", &edit, "open an editor to modify the commit message"),
        opt_empty(&empty, "how to handle commits that become empty"),
        opt_history_gpg_sign(&sign_commit),
    ];
    read_config(repo, &sign_commit);
    parse_options(&mut args, prefix, &options, &[FIXUP_USAGE], 0);
    let [name] = &args[..] else { return error!("command expects a single revision") };
    let cmd = Rewrite { repo, action: action.get(), dry_run: dry_run.get(), sign_commit: sign_commit.take() };

    if repo.is_bare() {
        return error!("cannot run fixup in a bare repository");
    }

    // Resolve the original commit, which is the one we want to fix up.
    let Some(original) = lookup_original(name) else { return -1 };

    // Resolve HEAD so we can use its tree as the merge base: the staged
    // changes are expressed as a diff from HEAD's tree to the index tree.
    let Some(head_commit) = lookup_commit_reference_by_name(b"HEAD") else { return error!("cannot look up HEAD") };
    let Some(head_tree) = head_commit.tree(repo) else { return error!("cannot get tree for HEAD") };

    repo.read_index();
    if !repo.index_has_changes(Some(head_tree), None) {
        return error!("nothing to fixup: no staged changes");
    }

    // Write the index as a tree object. This is the "theirs" side of the
    // three-way merge: it is HEAD's tree with the staged changes applied.
    let Some(index_tree) = repo.index().write_in_core_as_tree() else {
        return error!("unable to write index as a tree");
    };
    let Some(original_tree) = original.tree(repo) else { return error!("cannot get tree for commit {}", b(name)) };

    // Perform the three-way merge to reapply changes in the index onto the
    // target commit. This is using basically the same logic as a
    // cherry-pick, where the base commit is our HEAD, ours is the original
    // tree and theirs is the index tree.
    let mut merge_opts = MergeOptions::new_basic(repo);
    merge_opts.ancestor = Some(b"HEAD".to_vec());
    merge_opts.branch1 = name.clone();
    merge_opts.branch2 = b"staged".to_vec();
    let mut merge_result = MergeResult::default();
    merge_incore_nonrecursive(&mut merge_opts, head_tree, original_tree, index_tree, &mut merge_result);
    if merge_result.clean < 0 {
        return error!("merge failed while applying fixup");
    }
    if merge_result.clean == 0 {
        return error!("fixup would produce conflicts; aborting");
    }
    let merged = merge_result.tree.expect("a clean merge has a tree");

    let mut rewritten = None;
    let Some(parent_tree_oid) = first_parent_tree_oid(repo, original) else { return -1 };
    if merged.object.oid == parent_tree_oid {
        match empty.get() {
            // Drop the target commit by replaying its descendants
            // directly onto its parent.
            ReplayEmptyCommitAction::Drop => {
                // TODO: we don't yet have the ability to drop root
                // commits, but there's ultimately no good reason for
                // this restriction to exist other than a technical
                // limitation.
                let Some(parent) = original.parents() else {
                    return error!("cannot drop root commit {}: it has no parent to replay onto", b(name));
                };
                rewritten = Some(parent.item.get());
            }
            // Proceed and record the empty commit.
            ReplayEmptyCommitAction::Keep => {}
            ReplayEmptyCommitAction::Abort => return error!("fixup makes commit {} empty", b(name)),
        }
    }

    let Some(mut revs) = setup_revwalk(repo, cmd.action, original) else { return -1 };

    let rewritten = rewritten.or_else(|| {
        let (old_tree, new_tree) = (&original_tree.object.oid, &merged.object.oid);
        let sign_commit = cmd.sign_commit.as_deref();
        commit_tree_ext(repo, "fixup", original, None, original.parents(), old_tree, new_tree, sign_commit, edit.get())
    });
    let Some(rewritten) = rewritten else { return error!("failed writing fixed-up commit") };

    let reflog_msg = [b"fixup: updating ", &name[..]].concat();
    cmd.update_references(&mut revs, original, rewritten, &reflog_msg, empty.get())
}

fn cmd_history_reword(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: &'static Repository) -> i32 {
    let action = Cell::new(RefAction::Branches);
    let sign_commit = RefCell::new(None);
    let dry_run = Cell::new(false);
    let options = [
        opt_update_refs(&action, UPDATE_REFS_HELP),
        opt_bool(b'n', "dry-run", &dry_run, DRY_RUN_HELP),
        opt_history_gpg_sign(&sign_commit),
    ];
    read_config(repo, &sign_commit);
    parse_options(&mut args, prefix, &options, &[REWORD_USAGE], 0);
    let [name] = &args[..] else { return error!("command expects a single revision") };
    let cmd = Rewrite { repo, action: action.get(), dry_run: dry_run.get(), sign_commit: sign_commit.take() };

    let Some(original) = lookup_original(name) else { return -1 };
    let Some(mut revs) = setup_revwalk(repo, cmd.action, original) else { return -1 };

    // `commit_tree_with_edited_message()`
    let tree_oid = commit_tree_oid(repo, original);
    let rewritten = first_parent_tree_oid(repo, original).and_then(|parent_tree_oid| {
        let sign_commit = cmd.sign_commit.as_deref();
        let parents = original.parents();
        commit_tree_ext(repo, "reworded", original, None, parents, &parent_tree_oid, &tree_oid, sign_commit, true)
    });
    let Some(rewritten) = rewritten else { return error!("failed writing reworded commit") };

    let reflog_msg = [b"reword: updating ", &name[..]].concat();
    cmd.update_references(&mut revs, original, rewritten, &reflog_msg, ReplayEmptyCommitAction::Abort)
}

fn write_ondisk_index(repo: &'static Repository, oid: &ObjectId, path: &[u8]) -> i32 {
    let index = Rc::new(IndexState::new(repo));
    let mut opts = UnpackTreesOptions::new(index.clone());
    opts.dst_index = Some(index.clone());

    let Some(tree) = parse_tree_indirect(repo, oid) else { return error!("unable to parse tree {}", oid) };
    let buffer = tree.buffer().unwrap_or_default();
    if unpack_trees(&[TreeDesc::new(tree.object.oid.algo(), &buffer)], &opts) != 0 {
        return error!("unable to populate index with tree");
    }

    index.prime_cache_tree(repo, tree);

    let mut lock = LockFile::new();
    if lock.hold(repo, path, 0) < 0 {
        return error_errno!("unable to acquire index lock");
    }
    if !index.write_locked(&mut lock, COMMIT_LOCK) {
        lock.rollback();
        return error!("unable to write new index file");
    }
    0
}

/// Constructs the tree of the first commit in a temporary index. This is done
/// by taking the original commit parent's tree and selectively patching changes
/// from the diff between that parent and its child.
fn split_tree(
    repo: &'static Repository,
    original: CommitRef,
    parent_tree_oid: &ObjectId,
    pathspec: &Pathspec,
    index_file: &[u8],
) -> Option<TreeRef> {
    if write_ondisk_index(repo, parent_tree_oid, index_file) < 0 {
        return None;
    }
    let index = Rc::new(IndexState::new(repo));
    index.read_from(index_file, repo.git_dir());

    let original_commit_oid = original.object.oid.to_string();
    let opts = InteractiveOptions::default();
    let revision = original_commit_oid.as_bytes();
    if run_add_p_index(repo, index.clone(), index_file, &opts, revision, pathspec, ADD_P_DISALLOW_EDIT) < 0 {
        return None;
    }

    let split_tree = index.write_in_core_as_tree();
    if split_tree.is_none() {
        error!("failed split tree");
    }
    split_tree
}

fn split_commit(
    repo: &'static Repository,
    original: CommitRef,
    pathspec: &Pathspec,
    sign_commit: Option<&[u8]>,
) -> Option<CommitRef> {
    let parent_tree_oid = first_parent_tree_oid(repo, original)?;
    let original_tree_oid = commit_tree_oid(repo, original);

    let index_file = repo_git_path(repo, "history-split.index");
    let split_tree = split_tree(repo, original, &parent_tree_oid, pathspec, &index_file);
    unlink(&index_file);
    let split_tree_oid = split_tree?.object.oid;

    // We disallow the cases where either the split-out commit or the
    // original commit would become empty. Consequently, if we see that the
    // new tree ID matches either of those trees we abort.
    if split_tree_oid == parent_tree_oid {
        error!("split commit is empty");
        return None;
    } else if split_tree_oid == original_tree_oid {
        error!("split commit tree matches original commit");
        return None;
    }

    let split_out = |parents: CommitList, old_tree: &ObjectId, new_tree: &ObjectId| {
        commit_tree_ext(repo, "split-out", original, None, parents, old_tree, new_tree, sign_commit, true)
    };

    // The first commit is constructed from the split-out tree. The base
    // that shall be diffed against is the parent of the original commit.
    let Some(first_commit) = split_out(original.parents(), &parent_tree_oid, &split_tree_oid) else {
        error!("failed writing first commit");
        return None;
    };

    // The second commit is constructed from the original tree. The base to
    // diff against and the parent in this case is the first split-out
    // commit.
    let second_commit = split_out(list_from([first_commit]), &split_tree_oid, &original_tree_oid);
    if second_commit.is_none() {
        error!("failed writing second commit");
    }
    second_commit
}

fn cmd_history_split(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: &'static Repository) -> i32 {
    let action = Cell::new(RefAction::Branches);
    let sign_commit = RefCell::new(None);
    let dry_run = Cell::new(false);
    let options = [
        opt_update_refs(&action, "control ref update behavior"),
        opt_bool(b'n', "dry-run", &dry_run, DRY_RUN_HELP),
        opt_history_gpg_sign(&sign_commit),
    ];
    read_config(repo, &sign_commit);
    parse_options(&mut args, prefix, &options, &[SPLIT_USAGE], 0);
    let [name, paths @ ..] = &args[..] else { return error!("command expects a committish") };
    let cmd = Rewrite { repo, action: action.get(), dry_run: dry_run.get(), sign_commit: sign_commit.take() };

    let flags = PATHSPEC_PREFER_FULL | PATHSPEC_SYMLINK_LEADING_PATH | PATHSPEC_PREFIX_ORIGIN;
    let pathspec = parse_pathspec(0, flags, prefix, paths);

    let Some(original) = lookup_original(name) else { return -1 };
    let Some(mut revs) = setup_revwalk(repo, cmd.action, original) else { return -1 };

    if original.parents().is_some_and(|parent| parent.next.get().is_some()) {
        return error!("cannot split up merge commit");
    }

    let Some(rewritten) = split_commit(repo, original, &pathspec, cmd.sign_commit.as_deref()) else { return -1 };

    let reflog_msg = [b"split: updating ", &name[..]].concat();
    cmd.update_references(&mut revs, original, rewritten, &reflog_msg, ReplayEmptyCommitAction::Abort)
}

const SQUASH_SEEN: u32 = 1 << 11;
const SQUASH_TIP: u32 = 1 << 12;
const SQUASH_AMEND_TARGET: u32 = 1 << 13;

fn skip_one_autosquash_prefix(s: &[u8]) -> Option<&[u8]> {
    let rest = [&b"amend!"[..], b"fixup!", b"squash!"].iter().find_map(|prefix| s.strip_prefix(*prefix))?;
    let spaces = rest.iter().take_while(|&&c| c == b' ').count();
    Some(&rest[spaces..])
}

fn truncate_message_to_subject(msg: &mut Vec<u8>) {
    if let Some(eos) = msg.windows(2).position(|w| w == b"\n\n") {
        msg.truncate(eos + 1);
    }
}

/// `struct subject_data`
struct SubjectData {
    repo: &'static Repository,
    subjects: StrMap<u32>,
    squash_message: Vec<u8>,
    edit_message: bool,
}

impl SubjectData {
    fn abbrev(&self, commit: CommitRef) -> String {
        repo_find_unique_abbrev(self.repo, &commit.object.oid, DEFAULT_ABBREV.get())
    }

    fn flags_of(&self, subject: &[u8]) -> u32 {
        self.subjects.get(subject).copied().unwrap_or(0)
    }

    fn does_not_target_base(&self, commit: CommitRef, subject: &[u8]) -> i32 {
        error!(
            "cannot squash {} ({}) that does not target base commit without '--edit'",
            self.abbrev(commit),
            b(subject)
        )
    }

    /// `squash_amend_message()`
    fn amend_message(&mut self, commit: CommitRef, subject: &[u8], body: &[u8], flags: u32) -> i32 {
        if body.is_empty() {
            warning!("ignoring {} ({}): message body is empty", self.abbrev(commit), b(subject));
            return 0;
        }
        if self.edit_message {
            return 0;
        }
        if flags & SQUASH_AMEND_TARGET == 0 {
            return self.does_not_target_base(commit, subject);
        }
        if self.squash_message.starts_with(b"squash!") {
            return error!(
                "squashing {} ({}) would overwrite 'squash!' message, please combine them using '--edit'",
                self.abbrev(commit),
                b(subject)
            );
        }
        let message = &mut self.squash_message;
        if message.starts_with(b"fixup!") {
            message.splice(..5, *b"amend");
        }
        if message.starts_with(b"amend!") {
            truncate_message_to_subject(message);
            message.push(b'\n');
        } else {
            message.clear();
        }
        message.extend_from_slice(body);
        complete_line(message);
        0
    }

    /// `squash_squash_message()`
    fn add_squash_message(&mut self, commit: CommitRef, subject: &[u8], body: &[u8], flags: u32) -> i32 {
        if self.edit_message {
            return 0;
        }
        if flags & SQUASH_AMEND_TARGET == 0 {
            return self.does_not_target_base(commit, subject);
        }
        let message = &mut self.squash_message;
        if message.starts_with(b"fixup!") {
            truncate_message_to_subject(message);
            message.splice(..5, *b"squash");
        }
        if !message.starts_with(b"squash!") {
            return error!(
                "squashing {} ({}) would discard its message, please combine them using '--edit'",
                self.abbrev(commit),
                b(subject)
            );
        }
        message.push(b'\n');
        message.extend_from_slice(body);
        complete_line(message);
        0
    }

    /// `squash_check_can_autosquash()`
    fn check_can_autosquash(&mut self, commit: CommitRef, subject: &[u8], message: &[u8], flags: u32) -> i32 {
        let body = &message[subject.len()..];
        let body = &body[body.iter().take_while(|&&c| isspace(c)).count()..];
        commit.object.set_flags(flags & SQUASH_AMEND_TARGET);
        if subject.starts_with(b"amend!") {
            self.amend_message(commit, subject, body, flags)
        } else if subject.starts_with(b"squash!") {
            self.add_squash_message(commit, subject, body, flags)
        } else {
            0
        }
    }

    /// `squash_check_autosquash_subject()`
    fn check_autosquash_subject(&mut self, commit: CommitRef, subject: &[u8], message: &[u8]) -> i32 {
        // Try skipping autosquash prefixes one at a time to allow
        // squashing
        //     a commit
        //     fixup! fixup! a commit
        //
        // where we may have started with
        //     a commit
        //     fixup! a commit
        //     fixup! fixup! a commit
        //
        // and squashed the first fixup separately from the second
        let mut s = subject;
        while let Some(rest) = skip_one_autosquash_prefix(s) {
            s = rest;
            let flags = self.flags_of(s);
            if flags != 0 {
                return self.check_can_autosquash(commit, subject, message, flags);
            }
        }
        // Allow "fixup! <hex object id>", but not "fixup! HEAD^" or
        // "fixup! main". If the target is not being squashed check the subject
        // to allow "fixup! abc123" and "fixup! <subject of abc123>" to be
        // squashed together.
        if let Some(target) = lookup_commit_reference_by_name(s)
            && target.object.oid.to_string().as_bytes().starts_with(s)
        {
            let mut flags = target.object.flags() & (SQUASH_SEEN | SQUASH_AMEND_TARGET);
            if flags == 0 {
                let (buffer, _) = repo_logmsg_reencode(self.repo, target, None);
                let (body, len) = find_commit_subject(&buffer);
                flags = self.flags_of(&body[..len]);
            }
            if flags != 0 {
                return self.check_can_autosquash(commit, subject, message, flags);
            }
        }
        // Try subject prefix matches
        let found = self.subjects.iter().find_map(|(key, &flags)| {
            let mut s = subject;
            while let Some(rest) = skip_one_autosquash_prefix(s) {
                s = rest;
                if key.starts_with(s) {
                    return Some(flags);
                }
            }
            None
        });
        if let Some(flags) = found {
            return self.check_can_autosquash(commit, subject, message, flags);
        }
        error!("cannot squash {} ({}): its target is not being squashed", self.abbrev(commit), b(subject))
    }

    /// `squash_check_subject()`
    fn check_subject(&mut self, commit: CommitRef) -> i32 {
        let (buf, _) = repo_logmsg_reencode(self.repo, commit, None);
        let (message, subject_len) = find_commit_subject(&buf);
        let subject = &message[..subject_len];

        if self.subjects.is_empty() {
            self.squash_message.extend_from_slice(message);
            complete_line(&mut self.squash_message);
            // Strip a single autosquash prefix to allow squashing
            //     fixup! base
            //     amend! base
            let s = skip_one_autosquash_prefix(subject).unwrap_or(subject);
            self.subjects.put(s, SQUASH_AMEND_TARGET | SQUASH_SEEN);
            commit.object.set_flags(SQUASH_AMEND_TARGET);
        } else if skip_one_autosquash_prefix(subject).is_some() {
            return self.check_autosquash_subject(commit, subject, message);
        } else {
            self.subjects.put(subject, SQUASH_SEEN);
        }
        0
    }
}

fn setup_squash_revisions(repo: &'static Repository, args: &[Vec<u8>]) -> Option<RevInfo> {
    let mut revs = RevInfo::new(repo, None);
    let configure = |revs: &mut RevInfo| {
        revs.reverse = true;
        revs.topo_order = true;
        revs.sort_order = RevSortOrder::InGraphOrder;
        revs.simplify_history = false;
        revs.ancestry_path = true;
        revs.limited = true;
        revs.ancestry_path_implicit_bottoms = true;
    };
    configure(&mut revs);

    let args = setup_revisions(args.to_vec(), &mut revs, None);
    if let Some(arg) = args.get(1) {
        error!("unrecognized argument: {}", b(arg));
        return None;
    }

    if !revs.reverse
        || !revs.topo_order
        || revs.sort_order != RevSortOrder::InGraphOrder
        || revs.simplify_history
        || revs.boundary == 1
        || !revs.ancestry_path
        || !revs.limited
        || !revs.ancestry_path_implicit_bottoms
    {
        warning!("ignoring rev-list options that would change how the range is walked");
        configure(&mut revs);
        revs.boundary = 0;
    }

    // A squash needs a base to reparent onto, so the range has to exclude
    // something, as in "<base>..<tip>". A revision range with no such
    // bottom commit cannot be squashed.
    if !revs.cmdline.iter().any(|e| e.flags & BOTTOM != 0) {
        error!("not a '<base>..<tip>' revision range");
        return None;
    }
    Some(revs)
}

/// The oldest commit, the tip and the message for the squashed commit.
type SquashRange = (CommitRef, CommitRef, Vec<u8>);

/// Resolve a revision range into its oldest commit and single tip. Every
/// parent after the oldest commit must either be selected or also be a parent
/// of the oldest commit.
fn resolve_squash_range(
    repo: &'static Repository,
    update_branches: bool,
    edit_message: bool,
    args: &[Vec<u8>],
) -> Option<SquashRange> {
    let mut walk_started = false;
    let range = resolve_squash_range_1(repo, update_branches, edit_message, args, &mut walk_started);
    repo.parsed_objects.clear_flags(SQUASH_SEEN | SQUASH_TIP | SQUASH_AMEND_TARGET);
    if walk_started {
        reset_revision_walk();
    }
    range
}

fn resolve_squash_range_1(
    repo: &'static Repository,
    update_branches: bool,
    edit_message: bool,
    args: &[Vec<u8>],
    walk_started: &mut bool,
) -> Option<SquashRange> {
    let mut subject_data = SubjectData { repo, subjects: StrMap::new(), squash_message: Vec::new(), edit_message };
    let mut filter = RefFilter::default();
    let mut todo_buf = Vec::new();
    let mut revs = setup_squash_revisions(repo, args)?;

    if !revs.prepare_walk() {
        error!("error preparing revisions");
        return None;
    }
    *walk_started = true;
    let mut range = None::<(CommitRef, CommitRef)>;
    let mut tip_count = 0;
    while let Some(commit) = revs.get_revision() {
        if edit_message {
            addf!(todo_buf, "pick {}\n", commit.object.oid);
        }

        if commit.parents().is_none() {
            error!("cannot squash down to root commit");
            return None;
        }
        if let Some((oldest, _)) = range {
            for parent in list_iter(commit.parents()) {
                if parent.parse(repo) != 0 {
                    error!("cannot parse commit");
                    return None;
                }
                let mut seen = parent.object.has(SQUASH_SEEN);
                // Allow parents that match the parents of the
                // squashed commit.
                if !seen && list_iter(oldest.parents()).any(|q| q == parent) {
                    seen = true;
                    filter.with_commit.insert(0, commit);
                }
                if !seen {
                    error!(
                        "parent {} of commit {} is outside the revision range",
                        subject_data.abbrev(parent),
                        subject_data.abbrev(commit)
                    );
                    return None;
                }
                if parent.object.has(SQUASH_TIP) {
                    tip_count -= 1;
                    parent.object.clear_flags(SQUASH_TIP);
                }
            }
        } else {
            filter.with_commit.insert(0, commit);
        }
        if subject_data.check_subject(commit) != 0 {
            return None;
        }
        range = Some((range.map_or(commit, |(oldest, _)| oldest), commit));
        commit.object.set_flags(SQUASH_SEEN | SQUASH_TIP);
        tip_count += 1;
    }
    repo.parsed_objects.clear_flags(SQUASH_SEEN | SQUASH_TIP);
    reset_revision_walk();
    *walk_started = false;

    let (oldest, tip) = match range {
        Some(range) if tip_count == 1 => range,
        _ => {
            if tip_count == 0 {
                error!("the revision range is empty");
            } else {
                error!("the revision range contains more than one tip commit");
            }
            return None;
        }
    };
    if oldest == tip {
        error!("the revision range holds a single commit; nothing to squash");
        return None;
    }

    if update_branches {
        filter.no_commit.push(tip);
        filter.kind = FILTER_REFS_BRANCHES;
        let mut refs = RefArray::default();
        if filter_refs(&mut refs, &mut filter, FILTER_REFS_BRANCHES) != 0 {
            error!("could not filter refs");
            return None;
        }
        if !refs.items.is_empty() {
            report_unrelated_branches(refs);
            return None;
        }
    }
    if edit_message {
        subject_data.squash_message.clear();
        build_squash_message(repo, todo_buf, &mut subject_data.squash_message)?;
    }
    Some((oldest, tip, subject_data.squash_message))
}

fn report_unrelated_branches(mut refs: RefArray) {
    let mut format = RefFormat { format: b"%(refname:short)".to_vec(), ..Default::default() };
    if verify_ref_format(&mut format) != 0 {
        BUG!("invalid branch format");
    }
    let mut sorting_options = StringList::new();
    sorting_options.append(b"refname");
    refs.sort(&ref_sorting_options(&sorting_options));
    let mut branches = Vec::new();
    for item in &refs.items {
        branches.extend_from_slice(b"\n  ");
        if let Err(err) = item.format(&format, &mut branches) {
            BUG!("could not format branch name: {}", b(&err));
        }
    }
    // TODO: also check HEADS from other worktrees.
    error!("the following branches cannot be rewritten as descendants of the squashed commit:{}", b(&branches));
    advise_if_enabled!(
        Advice::HistoryUpdateRefs,
        "Use --update-refs=head to rewrite only the current branch and leave such branches untouched."
    );
}

fn amend_replaces_target(todo: &TodoList, target: usize) -> bool {
    let fixups = todo.items[target + 1..].iter().take_while(|item| item.command != TodoCommand::Pick);
    for item in fixups {
        if item.command == TodoCommand::Squash {
            return false;
        }
        if item.flags & TODO_REPLACE_FIXUP_MSG != 0 {
            return true;
        }
    }
    false
}

fn build_squash_message(repo: &'static Repository, todo_buf: Vec<u8>, out: &mut Vec<u8>) -> Option<()> {
    let mut todo = TodoList::default();
    todo.buf = todo_buf;
    let opts = ReplayOpts::new(ReplayAction::Pick);
    if todo.parse_insn_buffer(repo, &opts) < 0 || todo.rearrange_squash() < 0 {
        error!("could not prepare the squash message");
        return None;
    }

    for (i, item) in todo.items.iter().enumerate() {
        let squashing = item.command == TodoCommand::Squash || item.flags & TODO_REPLACE_FIXUP_MSG != 0;
        let skip = if item.command == TodoCommand::Pick { amend_replaces_target(&todo, i) } else { !squashing };

        let commit = item.commit.expect("every item picks a commit");
        let (message, _) = repo_logmsg_reencode(repo, commit, None);
        let (body, _) = find_commit_subject(&message);
        let commented_len = if skip {
            body.len()
        } else if squashing {
            squash_subject_comment_len(body, true)
        } else {
            0
        };

        if i == 0 {
            add_squash_combination_header(out, todo.items.len());
        }
        out.push(b'\n');
        add_squash_message_header(out, i + 1, skip);
        out.extend_from_slice(b"\n\n");
        add_commented_lines(out, &body[..commented_len], &comment_line_str());
        out.extend_from_slice(&body[commented_len..]);
        complete_line(out);
    }
    Some(())
}

fn cmd_history_squash(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: &'static Repository) -> i32 {
    let action = Cell::new(RefAction::Branches);
    let sign_commit = RefCell::new(None);
    let dry_run = Cell::new(false);
    let edit = Cell::new(true);
    let options = [
        opt_update_refs(&action, UPDATE_REFS_HELP),
        opt_bool(b'n', "dry-run", &dry_run, DRY_RUN_HELP),
        opt_bool(b'e', "edit", &edit, "edit the commit message"),
        opt_history_gpg_sign(&sign_commit),
    ];
    read_config(repo, &sign_commit);
    parse_options(&mut args, prefix, &options, &[SQUASH_USAGE], PARSE_OPT_KEEP_UNKNOWN_OPT | PARSE_OPT_KEEP_ARGV0);
    if args.len() < 2 {
        return error!("command expects a revision range");
    }
    let cmd = Rewrite { repo, action: action.get(), dry_run: dry_run.get(), sign_commit: sign_commit.take() };

    let reflog_msg = [b"squash: updating ", &args[1..].join(&b' ')[..]].concat();

    let update_branches = cmd.action == RefAction::Branches;
    let Some((oldest, tip, message)) = resolve_squash_range(repo, update_branches, edit.get(), &args) else {
        return -1;
    };
    let Some(mut revs) = setup_revwalk(repo, cmd.action, tip) else { return -1 };

    let base = oldest.parents().unwrap_or_else(|| BUG!("an in-range commit must have a parent")).item.get();
    let rewritten = commit_tree_ext(
        repo,
        "squash",
        oldest,
        Some(&message),
        oldest.parents(),
        &commit_tree_oid(repo, base),
        &commit_tree_oid(repo, tip),
        cmd.sign_commit.as_deref(),
        edit.get(),
    );
    let Some(rewritten) = rewritten else { return error!("failed writing squashed commit") };

    cmd.update_references(&mut revs, tip, rewritten, &reflog_msg, ReplayEmptyCommitAction::Abort)
}

fn update_worktree(repo: &'static Repository, old_head: CommitRef, new_head: CommitRef, dry_run: bool) -> i32 {
    let opts = ResetWorkingTreeOptions {
        oid_from: Some(&old_head.object.oid),
        oid: Some(&new_head.object.oid),
        flags: if dry_run { RESET_WORKING_TREE_DRY_RUN } else { 0 },
        ..Default::default()
    };
    reset_working_tree(repo, &opts)
}

/// Returns the old and the new commit of HEAD if their trees differ, or `Err`
/// after an error.
fn find_head_tree_change(
    repo: &'static Repository,
    result: &ReplayResult,
) -> Result<Option<(CommitRef, CommitRef)>, i32> {
    let flags = RESOLVE_REF_NO_RECURSE | RESOLVE_REF_READING;
    let Ok(head) = get_main_ref_store(repo).resolve_ref_unsafe(b"HEAD", flags) else {
        return Err(error!("cannot look up HEAD"));
    };
    let Some(head_update) = result.iter().find(|update| update.refname == head.name) else { return Ok(None) };

    let old_head = lookup_commit_reference(repo, &head_update.old_oid);
    let new_head = lookup_commit_reference(repo, &head_update.new_oid);
    let (Some(old_head), Some(new_head)) = (old_head, new_head) else {
        return Err(error!("cannot resolve HEAD commit"));
    };
    let (Some(old_tree), Some(new_tree)) = (old_head.tree(repo), new_head.tree(repo)) else {
        return Err(error!("cannot resolve tree for HEAD"));
    };
    Ok((old_tree.object.oid != new_tree.object.oid).then_some((old_head, new_head)))
}

fn cmd_history_drop(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: &'static Repository) -> i32 {
    let empty = Cell::new(ReplayEmptyCommitAction::Drop);
    let action = Cell::new(RefAction::Branches);
    let sign_commit = RefCell::new(None);
    let dry_run = Cell::new(false);
    let options = [
        opt_update_refs(&action, UPDATE_REFS_HELP),
        opt_bool(b'n', "dry-run", &dry_run, DRY_RUN_HELP),
        opt_empty(&empty, "how to handle descendants that become empty"),
        opt_history_gpg_sign(&sign_commit),
    ];
    read_config(repo, &sign_commit);
    parse_options(&mut args, prefix, &options, &[DROP_USAGE], 0);
    let [name] = &args[..] else { return error!("command expects a single revision") };
    let (action, dry_run) = (action.get(), dry_run.get());

    let Some(original) = lookup_original(name) else { return -1 };
    let Some(parent) = original.parents() else {
        return error!("cannot drop root commit {}: it has no parent to replay onto", b(name));
    };
    if parent.next.get().is_some() {
        return error!("cannot drop merge commit: {}", b(name));
    }

    let Some(mut revs) = setup_revwalk(repo, action, original) else { return -1 };

    let rewritten = parent.item.get();
    let mut result = ReplayResult::new();
    let sign_commit = sign_commit.take();
    if compute_pending_ref_updates(&mut revs, action, original, rewritten, sign_commit, empty.get(), &mut result) != 0 {
        return error!("failed replaying descendants");
    }

    // If HEAD will move as a result of the rewrite then we'll have to
    // merge in the changes into the worktree and index. This merge can of
    // course conflict, which will cause the whole operation to abort.
    //
    // If we had already updated the refs at that point then we'd have an
    // inconsistent repository state. So we first perform a dry-run merge
    // here before updating refs.
    let mut head_move = None;
    if !repo.is_bare() {
        head_move = match find_head_tree_change(repo, &result) {
            Ok(head_move) => head_move,
            Err(ret) => return ret,
        };
        if let Some((old_head, new_head)) = head_move
            && update_worktree(repo, old_head, new_head, true) < 0
        {
            return error!("dropping this commit would overwrite local changes; aborting");
        }
    }

    let reflog_msg = [b"drop: dropping ", &name[..]].concat();
    if apply_ref_updates(repo, &result, &reflog_msg, !dry_run) < 0 {
        return error!("failed to update references");
    }

    if let Some((old_head, new_head)) = head_move
        && !dry_run
        && update_worktree(repo, old_head, new_head, false) < 0
    {
        return error!("could not update working tree to new commit {}", new_head.object.oid);
    }
    0
}

pub fn cmd_history(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    type Subcommand = fn(Vec<Vec<u8>>, Option<&'static [u8]>, &'static Repository) -> i32;
    let subcommand = Cell::new(None);
    let options = [
        opt_subcommand("drop", &subcommand, cmd_history_drop as Subcommand),
        opt_subcommand("fixup", &subcommand, cmd_history_fixup),
        opt_subcommand("reword", &subcommand, cmd_history_reword),
        opt_subcommand("split", &subcommand, cmd_history_split),
        opt_subcommand("squash", &subcommand, cmd_history_squash),
    ];
    let usage = [DROP_USAGE, FIXUP_USAGE, REWORD_USAGE, SPLIT_USAGE, SQUASH_USAGE];
    parse_options(&mut args, prefix, &options, &usage, 0);
    let subcommand = subcommand.get().unwrap_or_else(|| BUG!("parse_options() needs a subcommand"));
    subcommand(args, prefix, the_repository())
}
