//! Carries out sequences: starts, stops, continues and ends them.

use super::*;
use crate::color::GitColorbool;
use crate::commit::{
    commit_tree, find_commit_subject, lookup_commit_object, lookup_commit_reference_by_name,
    lookup_commit_reference_gently,
};
use crate::commit_reach::repo_get_merge_bases;
use crate::convert::CheckoutMetadata;
use crate::diff::{DIFF_FORMAT_DIFFSTAT, DIFF_FORMAT_PATCH, DiffFile};
use crate::ident::git_author_info;
use crate::merge_ort::MergeOptions;
use crate::merge_ort_wrappers::merge_ort_recursive;
use crate::pager::term_clear_line;
use crate::rebase_interactive::{edit_todo_list, todo_list_check_against_backup};
use crate::reset::*;
use crate::revision::RevCmd;
use crate::run_command::capture_command;
use crate::strbuf::{complete, trim_trailing_newline};
use crate::tree_diff::diff_tree_oid;
use crate::tree_walk::{TreeDesc, fill_tree_descriptor};
use crate::unpack_trees::{
    UnpackTreesOptions, clear_unpack_trees_porcelain, oneway_merge, setup_unpack_trees_porcelain, unpack_trees,
};
use crate::wrapper::{mkdir, stat};
use std::cell::RefCell;

fn read_and_refresh_cache(r: &'static Repository, opts: &ReplayOpts) -> i32 {
    let mut index_lock = LockFile::new();
    let index_fd = r.hold_locked_index(&mut index_lock, 0);
    r.read_index();
    let index = r.index();
    index.refresh(REFRESH_QUIET | REFRESH_UNMERGED, None, None, None);

    if index_fd >= 0 && !index.write_locked(&mut index_lock, COMMIT_LOCK | SKIP_IF_UNCHANGED) {
        return error!("git {}: failed to refresh the index", opts.action.name());
    }

    // If we are resolving merges in any way other than "ort", then
    // expand the sparse index.
    if opts.strategy.as_ref().is_some_and(|strategy| strategy != b"ort") {
        index.ensure_full_index();
    }
    0
}

/// `walk_revs_populate_todo()`
fn walk_revs_populate_todo(todo_list: &mut TodoList, opts: &mut ReplayOpts) -> i32 {
    let action = opts.action;
    let Some(revs) = &mut opts.revs else { BUG!("no revisions to walk") };
    let command = if action == ReplayAction::Pick { TodoCommand::Pick } else { TodoCommand::Revert };

    // picking (but not reverting) ranges (but not individual revisions)
    // should be done in reverse
    if action == ReplayAction::Pick && !revs.no_walk {
        revs.reverse ^= true;
    }

    if !revs.prepare_walk() {
        return error!("revision walk setup failed");
    }

    let r = the_repository();
    let encoding = get_log_output_encoding();
    while let Some(commit) = revs.get_revision() {
        let commit_buffer = repo_logmsg_reencode(r, commit, Some(&encoding)).0;
        let (subject, len) = find_commit_subject(&commit_buffer);
        let mut item = TodoItem::new(command);
        item.commit = Some(commit);
        item.offset_in_buf = todo_list.buf.len();
        todo_list.items.push(item);
        let name = short_commit_name(r, commit);
        addf!(todo_list.buf, "{} {} {}\n", b(&command.to_bytes()), name, b(&subject[..len]));
    }

    if todo_list.items.is_empty() {
        return error!("empty commit set passed");
    }
    0
}

fn create_seq_dir(r: &'static Repository) -> i32 {
    let refs = get_main_ref_store(r);
    let advise_skip = refs.ref_exists(b"REVERT_HEAD") || refs.ref_exists(b"CHERRY_PICK_HEAD");

    if let Some(action) = sequencer_get_last_command(r) {
        let skip = if advise_skip { "--skip | " } else { "" };
        let advise = advice_enabled(Advice::SequencerInUse);
        match action {
            ReplayAction::Revert => {
                error!("revert is already in progress");
                if advise {
                    advise!("try \"git revert (--continue | {}--abort | --quit)\"", skip);
                }
            }
            ReplayAction::Pick => {
                error!("cherry-pick is already in progress");
                if advise {
                    advise!("try \"git cherry-pick (--continue | {}--abort | --quit)\"", skip);
                }
            }
            ReplayAction::InteractiveRebase => BUG!("unexpected action in create_seq_dir"),
        }
        return -1;
    }
    let dir = git_path_seq_dir();
    if mkdir(&dir, 0o777) < 0 {
        return error_errno!("could not create sequencer directory '{}'", b(&dir));
    }
    0
}

fn rollback_is_safe() -> bool {
    let r = the_repository();
    let null = r.hash_algo().null_oid();
    let path = git_path_abort_safety_file();
    let mut sb = Vec::new();
    let expected_head = if read_file(&mut sb, &path) >= 0 {
        trim(&mut sb);
        get_oid_hex(&sb, r.hash_algo()).unwrap_or_else(|| die!("could not parse {}", b(&path)))
    } else if errno() == libc::ENOENT {
        null
    } else {
        die_errno!("could not read '{}'", b(&path))
    };
    repo_get_oid(r, b"HEAD").unwrap_or(null) == expected_head
}

fn reset_merge(oid: &ObjectId) -> i32 {
    let mut cmd = ChildProcess { git_cmd: true, ..ChildProcess::default() };
    cmd.args(["reset", "--merge"]);
    if !oid.is_null() {
        cmd.arg(oid.to_string());
    }
    run_command(&mut cmd)
}

/// What HEAD resolves to; null for an unborn branch, `None` on error.
fn resolve_head() -> Option<ObjectId> {
    get_main_ref_store(the_repository()).resolve_ref_unsafe(b"HEAD", 0).ok().map(|head| head.oid)
}

fn pick_or_revert_in_progress(r: &'static Repository) -> bool {
    let refs = get_main_ref_store(r);
    refs.ref_exists(b"CHERRY_PICK_HEAD") || refs.ref_exists(b"REVERT_HEAD")
}

fn rollback_single_pick(r: &'static Repository) -> i32 {
    if !pick_or_revert_in_progress(r) {
        return error!("no cherry-pick or revert in progress");
    }
    let Some(head_oid) = resolve_head() else { return error!("cannot resolve HEAD") };
    if head_oid.is_null() {
        return error!("cannot abort from a branch yet to be born");
    }
    reset_merge(&head_oid)
}

fn skip_single_pick() -> i32 {
    match resolve_head() {
        Some(head) => reset_merge(&head),
        None => error!("cannot resolve HEAD"),
    }
}

/// Undoes a sequence of picks or reverts that has stopped.
pub fn sequencer_rollback(r: &'static Repository, opts: &ReplayOpts) -> i32 {
    let path = git_path_head_file();
    let Some(mut f) = crate::wrapper::fopen_read(&path) else {
        if errno() == libc::ENOENT {
            // There is no multiple-cherry-pick in progress.
            // If CHERRY_PICK_HEAD or REVERT_HEAD indicates
            // a single-cherry-pick in progress, abort that.
            return rollback_single_pick(r);
        }
        return error_errno!("cannot open '{}'", b(&path));
    };
    let mut buf = Vec::new();
    if !getdelim(&mut buf, &mut f, b'\n') {
        let reason = if f.error() { Translated(strerror(errno()).into()) } else { tr!("unexpected end of file") };
        error!("cannot read '{}': {}", b(&path), reason);
        return -1;
    }
    let oid = match parse_oid_hex(until_nul(&buf), r.hash_algo()) {
        Some((oid, [])) => oid,
        _ => {
            error!("stored pre-cherry-pick HEAD file '{}' is corrupt", b(&path));
            return -1;
        }
    };
    if oid.is_null() {
        error!("cannot abort from a branch yet to be born");
        return -1;
    }

    if !rollback_is_safe() {
        // Do not error, just do not rollback
        warning!("You seem to have moved HEAD. Not rewinding, check your HEAD!");
    } else if reset_merge(&oid) != 0 {
        return -1;
    }
    sequencer_remove_state(opts.action)
}

/// Goes on without the commit where a sequence of picks or reverts has stopped.
pub fn sequencer_skip(r: &'static Repository, opts: &mut ReplayOpts) -> i32 {
    let action = sequencer_get_last_command(r);

    // Check whether the subcommand requested to skip the commit is actually
    // in progress and that it's safe to skip the commit.
    //
    // opts->action tells us which subcommand requested to skip the commit.
    // If the corresponding .git/<ACTION>_HEAD exists, we know that the
    // action is in progress and we can skip the commit.
    //
    // Otherwise we check that the last instruction was related to the
    // particular subcommand we're trying to execute and barf if that's not
    // the case.
    //
    // Finally we check that the rollback is "safe", i.e., has the HEAD
    // moved? In this case, it doesn't make sense to "reset the merge" and
    // "skip the commit" as the user already handled this by committing. But
    // we'd not want to barf here, instead give advice on how to proceed. We
    // only need to check that when .git/<ACTION>_HEAD doesn't exist because
    // it gets removed when the user commits, so if it still exists we're
    // sure the user can't have committed before.
    let head: &[u8] = match opts.action {
        ReplayAction::Revert => b"REVERT_HEAD",
        ReplayAction::Pick => b"CHERRY_PICK_HEAD",
        ReplayAction::InteractiveRebase => BUG!("unexpected action in sequencer_skip"),
    };
    if !get_main_ref_store(r).ref_exists(head) {
        let name = opts.action.name();
        if action != Some(opts.action) {
            return match opts.action {
                ReplayAction::Revert => error!("no revert in progress"),
                _ => error!("no cherry-pick in progress"),
            };
        }
        if !rollback_is_safe() {
            error!("there is nothing to skip");
            if advice_enabled(Advice::ResolveConflict) {
                advise!("have you committed already?\ntry \"git {} --continue\"", name);
            }
            return -1;
        }
    }

    if skip_single_pick() != 0 {
        return error!("failed to skip the commit");
    }
    if !is_directory(&git_path_seq_dir()) {
        return 0;
    }
    sequencer_continue(r, opts)
}

fn make_patch(r: &'static Repository, commit: CommitRef, opts: &ReplayOpts) -> i32 {
    if !opts.is_rebase_i() {
        BUG!("make_patch should only be called when rebasing");
    }

    let hex = commit.object.oid.to_string();
    if write_message(hex.as_bytes(), &rebase_path_stopped_sha(), true) < 0 {
        return -1;
    }
    let mut res = write_rebase_head(&commit.object.oid);

    let mut rev = RevInfo::new(r, None);
    rev.abbrev = 0;
    rev.diff = true;
    rev.diffopt.output_format = DIFF_FORMAT_PATCH;
    rev.disable_stdin = true;
    rev.no_commit_id = true;
    rev.diffopt.use_color = GitColorbool::Never;
    let patch = rebase_path_patch();
    if let Some(file) = fopen_write(&patch, libc::O_TRUNC) {
        let file = Rc::new(RefCell::new(file));
        rev.diffopt.file = DiffFile::Stream(file.clone());
        res |= i32::from(rev.log_tree_commit(commit));
        rev.diffopt.file = DiffFile::Stdout;
        file.borrow_mut().close_shared();
    } else {
        res |= error_errno!("could not open '{}'", b(&patch));
    }

    let path = rebase_path_message();
    if !file_exists(&path) {
        let commit_buffer = commit_message_in_output_encoding(r, commit);
        res |= write_message(find_commit_subject(&commit_buffer).0, &path, true);
    }
    res
}

fn intend_to_amend() -> i32 {
    let Some(head) = repo_get_oid(the_repository(), b"HEAD") else { return error!("cannot read HEAD") };
    write_message(head.to_string().as_bytes(), &rebase_path_amend(), true)
}

fn error_with_patch(
    r: &'static Repository,
    commit: Option<CommitRef>,
    subject: &[u8],
    opts: &ReplayOpts,
    exit_code: i32,
    to_amend: bool,
) -> i32 {
    // Write the commit message to be used by "git rebase
    // --continue". If a "fixup" or "squash" command has conflicts
    // then we will have already written rebase_path_message() in
    // error_failed_squash(). If an "edit" command was
    // fast-forwarded then we don't have a message in ctx->message
    // and rely on make_patch() to write rebase_path_message()
    // instead.
    let path = rebase_path_message();
    if opts.ctx.have_message && !file_exists(&path) && write_message(&opts.ctx.message, &path, false) != 0 {
        return error!("could not write commit message file");
    }

    if commit.is_some_and(|commit| make_patch(r, commit, opts) != 0) {
        return -1;
    }

    if to_amend {
        if intend_to_amend() != 0 {
            return -1;
        }

        eprintf!(
            _("You can amend the commit now, with\n\
             \n  git commit --amend {}\n\n\
             Once you are satisfied with your changes, run\n\
             \n  git rebase --continue\n"),
            b(&opts.gpg_sign_opt_quoted())
        );
    } else if exit_code != 0 {
        match commit {
            Some(commit) => eprintf!("{}\n", tr!("Could not apply {}... {}", short_commit_name(r, commit), b(subject))),
            // We don't have the hash of the parent so
            // just print the line from the todo file.
            None => eprintf!("{}\n", tr!("Could not merge {}", b(subject))),
        }
    }

    exit_code
}

fn error_failed_squash(r: &'static Repository, commit: Option<CommitRef>, opts: &ReplayOpts, subject: &[u8]) -> i32 {
    let (message, squash_msg) = (rebase_path_message(), rebase_path_squash_msg());
    if !copy_file(r, &message, &squash_msg, 0o666) {
        return error!("could not copy '{}' to '{}'", b(&squash_msg), b(&message));
    }
    let merge_msg = git_path_merge_msg(r);
    unlink(merge_msg);
    if !copy_file(r, merge_msg, &message, 0o666) {
        return error!("could not copy '{}' to '{}'", b(&message), b(merge_msg));
    }
    error_with_patch(r, commit, subject, opts, 1, true)
}

fn do_exec(r: &'static Repository, command_line: &[u8], opts: &mut ReplayOpts) -> i32 {
    if !opts.quiet {
        eprintf!(_("Executing: {}\n"), b(command_line));
    }
    let mut cmd = ChildProcess { use_shell: true, ..ChildProcess::default() };
    cmd.arg(command_line);
    cmd.env("GIT_CHERRY_PICK_HELP");
    disable_auto_maintenance(opts, &mut cmd);
    let status = run_command(&mut cmd);

    // force re-reading of the cache
    r.index().discard();
    r.read_index();

    let dirty = require_clean_work_tree(r, tr!("rebase"), None, true, true);

    if status != 0 {
        warning!(
            "execution failed: {}\n{}You can fix the problem, and then run\n\n  git rebase --continue\n\n",
            b(command_line),
            if dirty { tr!("and made changes to the index and/or the working tree.\n") } else { tr!("") }
        );
        // command not found
        return if status == 127 { 1 } else { status };
    }
    if dirty {
        warning!(
            "execution succeeded: {}\nbut left changes to the index and/or the working tree.\n\
             Commit or stash your changes, and then run\n\n  git rebase --continue\n\n",
            b(command_line)
        );
        return 1;
    }
    0
}

fn safe_append(filename: &[u8], line: &[u8]) -> i32 {
    let mut lock = LockFile::new();
    let fd = lock.hold(the_repository(), filename, LOCK_REPORT_ON_ERROR);
    if fd < 0 {
        return -1;
    }

    let mut buf = Vec::new();
    if read_file(&mut buf, filename) < 0 && errno() != libc::ENOENT {
        error_errno!("could not read '{}'", b(filename));
        lock.rollback();
        return -1;
    }
    complete(&mut buf, b'\n');
    buf.extend_from_slice(line);

    if !write_in_full(fd, &buf) {
        error_errno!("could not write to '{}'", b(filename));
        lock.rollback();
        return -1;
    }
    if !lock.commit() {
        return error!("failed to finalize '{}'", b(filename));
    }
    0
}

fn do_label(r: &'static Repository, name: &[u8]) -> i32 {
    if name == b"#" {
        return error!("illegal label name: '{}'", b(name));
    }

    let ref_name = [b"refs/rewritten/", name].concat();
    let msg = [b"rebase (label) '", name, b"'"].concat();

    let mut err = Vec::new();
    let mut transaction = get_main_ref_store(r).transaction_begin(0);
    let Some(head_oid) = repo_get_oid(r, b"HEAD") else { return error!("could not read HEAD") };
    let updated = transaction
        .update(&ref_name, Some(RefValue::Oid(&head_oid)), None, 0, Some(&msg), &mut err)
        .and_then(|()| transaction.commit(&mut err));
    drop(transaction);
    if updated.is_err() {
        return error!("{}", b(&err));
    }

    safe_append(&rebase_path_refs_to_delete(), &[&ref_name[..], b"\n"].concat())
}

/// Also returns the name that was found.
fn lookup_label(r: &'static Repository, label: &[u8]) -> Option<(CommitRef, Vec<u8>)> {
    let refname = [b"refs/rewritten/", label].concat();
    if let Some(oid) = get_main_ref_store(the_repository()).read_ref(&refname) {
        let commit = lookup_commit_object(r, &oid);
        if commit.is_none() {
            error!("could not resolve '{}'", b(&refname));
        }
        return commit.map(|commit| (commit, refname));
    }
    // fall back to non-rewritten ref or commit
    let commit = lookup_commit_reference_by_name(label);
    if commit.is_none() {
        error!("could not resolve '{}'", b(label));
    }
    commit.map(|commit| (commit, label.to_vec()))
}

/// `rest` is the todo list from the argument on, which has `len` bytes.
fn do_reset(r: &'static Repository, rest: &[u8], len: usize, opts: &mut ReplayOpts) -> i32 {
    let mut lock = LockFile::new();
    let ret = do_reset_locked(r, rest, len, opts, &mut lock);
    // Dropping the lock would keep it until exit.
    lock.rollback();
    ret
}

fn do_reset_locked(r: &'static Repository, rest: &[u8], len: usize, opts: &mut ReplayOpts, lock: &mut LockFile) -> i32 {
    if r.hold_locked_index(lock, LOCK_REPORT_ON_ERROR) < 0 {
        return -1;
    }

    let mut name = &rest[..len];
    let oid = if name == b"[new root]" {
        match opts.squash_onto {
            Some(oid) => oid,
            None => {
                let Some(oid) = commit_tree(b"", r.hash_algo().empty_tree(), None, None, None) else {
                    return error!("writing fake root commit");
                };
                opts.squash_onto = Some(oid);
                if write_message(oid.to_string().as_bytes(), &rebase_path_squash_onto(), false) != 0 {
                    return error!("writing squash-onto");
                }
                oid
            }
        }
    } else {
        // Determine the length of the label
        name = name.split(|&c| isspace(c)).next().unwrap_or_default();
        let Some((commit, _)) = lookup_label(r, name) else { return -1 };
        commit.object.oid
    };

    let index = r.index();
    let mut unpack_tree_opts = UnpackTreesOptions::new(index.clone());
    setup_unpack_trees_porcelain(&mut unpack_tree_opts, "reset");
    unpack_tree_opts.head_idx = 1;
    unpack_tree_opts.dst_index = Some(index.clone());
    unpack_tree_opts.func = Some(Box::new(oneway_merge));
    unpack_tree_opts.merge = true;
    unpack_tree_opts.update = true;
    unpack_tree_opts.preserve_ignored = false; // FIXME: !overwrite_ignore
    unpack_tree_opts.skip_cache_tree_update = true;
    // Filters get to see the rest of the todo list as in C.
    unpack_tree_opts.meta = CheckoutMetadata::new(Some(rest), Some(&oid), None);

    let ret = reset_to_tree(r, &unpack_tree_opts, &oid, opts);
    clear_unpack_trees_porcelain(&mut unpack_tree_opts);
    if ret != 0 {
        return ret;
    }

    let Some(tree) = parse_tree_indirect(the_repository(), &oid) else {
        return error!("unable to read tree ({})", oid);
    };
    index.prime_cache_tree(r, tree);

    if !index.write_locked(lock, COMMIT_LOCK) {
        return error!("could not write index");
    }

    let msg = opts.reflog_message(Some("reset"), Some(&[b"'", name, b"'"].concat()));
    get_main_ref_store(the_repository()).update_ref(Some(&msg), b"HEAD", &oid, None, 0, ActionOnErr::Msg)
}

fn reset_to_tree(
    r: &'static Repository,
    unpack_tree_opts: &UnpackTreesOptions<'_>,
    oid: &ObjectId,
    opts: &ReplayOpts,
) -> i32 {
    if r.read_index_unmerged() != 0 {
        return error_resolve_conflict(opts.action.name());
    }
    let buffer = fill_tree_descriptor(r, Some(oid));
    let desc = TreeDesc::new(r.hash_algo(), &buffer);
    if unpack_trees(&[desc], unpack_tree_opts) != 0 { -1 } else { 0 }
}

/// The start of the next word, after blanks and newlines.
fn skip_space(s: &[u8]) -> usize {
    s.iter().take_while(|c| b" \t\n".contains(c)).count()
}

/// The heads to merge, the last name that was looked up, the length of the
/// argument up to the last head and where the oneline starts.
fn parse_merge_heads(
    r: &'static Repository,
    arg: &[u8],
    arg_len: usize,
) -> Option<(Vec<CommitRef>, Vec<u8>, usize, usize)> {
    // For octopus merges, the arg starts with the list of revisions to be
    // merged. The list is optionally followed by '#' and the oneline.
    let (mut merge_arg_len, mut oneline_offset) = (arg_len, arg_len);
    let mut to_merge = Vec::new();
    let mut ref_name = Vec::new();
    let mut p = 0;
    while p < arg_len {
        if arg[p] == b'#' && arg.get(p + 1).is_none_or(|&c| isspace(c)) {
            p += 1;
            oneline_offset = p + skip_space(&arg[p..]);
            break;
        }
        let k = arg[p..].iter().position(|c| b" \t\n".contains(c)).unwrap_or(arg.len() - p);
        if k != 0 {
            let name = &arg[p..p + k];
            let Some((merge_commit, found)) = lookup_label(r, name) else {
                error!("unable to parse '{}'", b(name));
                return None;
            };
            to_merge.push(merge_commit);
            ref_name = found;
            p += k;
            merge_arg_len = p;
        }
        p += skip_space(&arg[p..]);
    }
    Some((to_merge, ref_name, merge_arg_len, oneline_offset))
}

/// `arg` goes on until the end of the todo list. Returns 0 if the merge is
/// done, a positive number if it stopped and a negative one if it is to be tried
/// again.
fn do_merge(
    r: &'static Repository,
    commit: Option<CommitRef>,
    arg: &[u8],
    arg_len: usize,
    flags: u32,
    check_todo: &mut bool,
    opts: &mut ReplayOpts,
) -> i32 {
    let mut lock = LockFile::new();
    let ret = do_merge_locked(r, commit, arg, arg_len, flags, check_todo, opts, &mut lock);
    // Dropping the lock would keep it until exit.
    lock.rollback();
    ret
}

fn do_merge_locked(
    r: &'static Repository,
    commit: Option<CommitRef>,
    arg: &[u8],
    arg_len: usize,
    flags: u32,
    check_todo: &mut bool,
    opts: &mut ReplayOpts,
    lock: &mut LockFile,
) -> i32 {
    let edit = flags & TODO_EDIT_MERGE_MSG != 0;
    let builtin_strategy = matches!(opts.strategy.as_deref(), None | Some(b"recursive" | b"ort"));
    let strategy = if opts.xopts.is_empty() && builtin_strategy { None } else { opts.strategy.clone() };
    let reflog_action = opts.reflog_message(Some("merge"), None);
    let mut edit_message = |opts: &mut ReplayOpts| {
        *check_todo = true;
        i32::from(run_git_commit(None, &reflog_action, opts, AMEND_MSG | EDIT_MSG | VERIFY_MSG) != 0)
    };

    if r.hold_locked_index(lock, LOCK_REPORT_ON_ERROR) < 0 {
        return -1;
    }

    let Some(head_commit) = lookup_commit_reference_by_name(b"HEAD") else {
        return error!("cannot merge without a current revision");
    };
    let head_oid = head_commit.object.oid;

    let Some((to_merge, ref_name, merge_arg_len, oneline_offset)) = parse_merge_heads(r, arg, arg_len) else {
        return -1;
    };
    let Some(&merge_commit) = to_merge.first() else {
        return error!("nothing to merge: '{}'", b(&arg[..arg_len]));
    };
    let octopus = to_merge.len() > 1;

    if opts.squash_onto == Some(head_oid) {
        // When the user tells us to "merge" something into a
        // "[new root]", let's simply fast-forward to the merge head.
        lock.rollback();
        if octopus {
            return error!("octopus merge cannot be executed on top of a [new root]");
        }
        return fast_forward_to(r, &merge_commit.object.oid, &head_oid, false, opts);
    }

    // If HEAD is not identical to the first parent of the original merge
    // commit, or if any merge head is different from the original one, or if
    // the number of merge heads differs from the original merge commit, we
    // cannot fast-forward.
    if let Some(commit) = commit.filter(|_| opts.allow_ff)
        && commit.parents().is_some()
        && list_iter(commit.parents()).eq(std::iter::once(head_commit).chain(to_merge.iter().copied()))
    {
        lock.rollback();
        let ret = fast_forward_to(r, &commit.object.oid, &head_oid, false, opts);
        return if edit { edit_message(opts) } else { ret };
    }

    if let Some(commit) = commit {
        let message = commit_message_in_output_encoding(r, commit);
        write_author_script(&message);
        opts.ctx.message.extend_from_slice(find_commit_subject(&message).0);
    } else {
        write_author_script(&[b"author ", &git_author_info(0)[..]].concat());

        let message = &mut opts.ctx.message;
        if oneline_offset < arg_len {
            message.extend_from_slice(&arg[oneline_offset..arg_len]);
        } else {
            let what = if octopus { "branches" } else { "branch" };
            addf!(*message, "Merge {} '{}'", what, b(&arg[..merge_arg_len]));
        }
    }
    opts.ctx.have_message = true;
    let merge_msg = git_path_merge_msg(r);
    if write_message(&opts.ctx.message, merge_msg, false) != 0 {
        return error_errno!("could not write '{}'", b(merge_msg));
    }

    if strategy.is_some() || octopus {
        // Octopus merge
        let mut cmd = ChildProcess { git_cmd: true, ..ChildProcess::default() };
        let Some(author_date) = read_env_script(&mut cmd.env) else { return error_staged_changes(opts) };
        push_date_env(&mut cmd.env, opts, Some(&author_date));
        disable_auto_maintenance(opts, &mut cmd);

        cmd.args(["merge", "-s"]);
        if let Some(strategy) = strategy {
            cmd.arg(strategy);
            for xopt in &opts.xopts {
                cmd.arg([b"-X", &xopt[..]].concat());
            }
        } else {
            cmd.arg("octopus");
        }
        cmd.arg(if edit { "--edit" } else { "--no-edit" });
        cmd.args(["--no-ff", "--no-log", "--no-stat", "-F"]);
        cmd.arg(merge_msg);
        match &opts.gpg_sign {
            Some(key) => cmd.arg([b"-S", &key[..]].concat()),
            None => cmd.arg("--no-gpg-sign"),
        };

        // Add the tips to be merged
        cmd.args(to_merge.iter().map(|commit| commit.object.oid.to_string()));

        remove_pseudoref(r, b"CHERRY_PICK_HEAD");
        lock.rollback();

        let ret = run_command(&mut cmd);

        // force re-reading of the cache
        if ret == 0 {
            r.index().discard();
            r.read_index();
        }
        return ret;
    }

    let Some(mut bases) = repo_get_merge_bases(r, head_commit, merge_commit) else { return -1 };

    if bases.first().is_some_and(|base| base.object.oid == merge_commit.object.oid) {
        // skip merging an ancestor of HEAD
        return 0;
    }

    write_message(merge_commit.object.oid.to_string().as_bytes(), git_path_merge_head(r), false);
    write_message(b"no-ff", git_path_merge_mode(r), false);

    bases.reverse();

    r.read_index();
    let mut o = MergeOptions::new_ui(r);
    o.branch1 = b"HEAD".to_vec();
    o.branch2 = ref_name;

    // TODO: Should use merge_incore_recursive() and
    // merge_switch_to_result(), skipping the call to
    // merge_switch_to_result() when we don't actually need to
    // update the index and working copy immediately.
    let clean = merge_ort_recursive(&mut o, head_commit, merge_commit, &bases);
    if clean < 0 {
        error!("could not even attempt to merge '{}'", b(&arg[..merge_arg_len]));
        unlink(merge_msg);
        return clean;
    }

    // From here on, 0 is success and
    // 1 is a failed merge (keeping the return value -1 for the cases where
    // we will want to reschedule the `merge` command).
    let index = r.index();
    if index.cache_changed.get() != 0 && !index.write_locked(lock, COMMIT_LOCK) {
        return error!("merge: Unable to write new index file");
    }

    lock.rollback();
    if clean == 0 {
        repo_rerere(r, opts.allow_rerere_auto);
        return 1;
    }
    // In case of problems, we now want to return a positive
    // value (a negative one would indicate that the `merge`
    // command needs to be rescheduled).
    if run_git_commit(Some(merge_msg), &reflog_action, opts, 0) != 0 {
        return 1;
    }
    if edit { edit_message(opts) } else { 0 }
}

fn do_update_ref(r: &'static Repository, refname: &[u8]) -> i32 {
    let Ok(mut list) = sequencer_get_update_refs_state(r.git_dir()) else { return -1 };
    if let Some(rec) = list.unsorted_lookup_mut(refname).and_then(|item| item.util.as_mut()) {
        let Some(head) = get_main_ref_store(the_repository()).read_ref(b"HEAD") else { return -1 };
        rec.after = head;
    }
    write_update_refs_state(&list);
    0
}

fn do_update_refs(r: &'static Repository, quiet: bool) -> i32 {
    let mut res = 0;
    let Ok(refs_to_oids) = sequencer_get_update_refs_state(r.git_dir()) else { return -1 };
    let refs = get_main_ref_store(r);
    let (mut update_msg, mut error_msg) = (Vec::new(), Vec::new());

    for item in refs_to_oids.iter() {
        let Some(rec) = &item.util else { continue };
        let msg = Some(&b"rewritten during rebase"[..]);
        let loop_res = refs.update_ref(msg, &item.string, &rec.after, Some(&rec.before), 0, ActionOnErr::Msg);
        res |= loop_res;
        addf!(*if loop_res != 0 { &mut error_msg } else { &mut update_msg }, "\t{}\n", b(&item.string));
    }

    if !quiet && !refs_to_oids.is_empty() {
        eprintf!(_("Updated the following refs with {}:\n{}"), "--update-refs", b(&update_msg));
        if res != 0 {
            eprintf!(_("Failed to update the following refs with {}:\n{}"), "--update-refs", b(&error_msg));
        }
    }
    res
}

fn create_autostash_internal(
    r: &'static Repository,
    path: Option<&[u8]>,
    refname: &[u8],
    message: Option<&[u8]>,
    silent: bool,
) {
    let mut lock_file = LockFile::new();
    let fd = r.hold_locked_index(&mut lock_file, 0);
    r.index().refresh(REFRESH_QUIET, None, None, None);
    if fd >= 0 {
        r.update_index_if_able(&mut lock_file);
    }
    lock_file.rollback();

    if !has_unstaged_changes(r, true) && !has_uncommitted_changes(r, true) {
        return;
    }

    let mut stash = ChildProcess { git_cmd: true, no_stdin: true, ..ChildProcess::default() };
    stash.args(["stash", "create"]).arg(message.unwrap_or(b"autostash"));
    let mut buf = Vec::new();
    if capture_command(&mut stash, &mut buf, 0) != 0 {
        die!("Cannot autostash");
    }
    trim_trailing_newline(&mut buf);
    let Some(oid) = repo_get_oid(r, &buf) else { die!("Unexpected stash response: '{}'", b(&buf)) };
    let abbrev = repo_find_unique_abbrev(r, &oid, DEFAULT_ABBREV.get());

    if let Some(path) = path {
        if safe_create_leading_directories(Some(the_repository()), path).is_err() {
            die!("Could not create directory for '{}'", b(path));
        }
        write_file(path, oid.to_string());
    } else {
        let null = r.hash_algo().null_oid();
        get_main_ref_store(r).update_ref(Some(b""), refname, &oid, Some(&null), 0, ActionOnErr::Die);
    }

    if !silent {
        printf!(_("Created autostash: {}\n"), abbrev);
    }
    let ropts = ResetWorkingTreeOptions {
        flags: RESET_WORKING_TREE_HARD | RESET_WORKING_TREE_UPDATE_HEAD,
        ..ResetWorkingTreeOptions::default()
    };
    if reset_working_tree(r, &ropts) < 0 {
        die!("could not reset --hard");
    }
    r.index().discard();
    r.read_index();
}

/// Stashes the changes and writes the name of the stash to a file.
pub fn create_autostash(r: &'static Repository, path: &[u8]) {
    create_autostash_internal(r, Some(path), b"", None, false);
}

pub fn create_autostash_ref(r: &'static Repository, refname: &[u8], message: Option<&[u8]>, silent: bool) {
    create_autostash_internal(r, None, refname, message, silent);
}

fn abandon_rebase(opts: &ReplayOpts) {
    apply_autostash(&rebase_path_autostash());
    sequencer_remove_state(opts.action);
}

fn checkout_onto(
    r: &'static Repository,
    opts: &mut ReplayOpts,
    onto_name: &[u8],
    onto: &ObjectId,
    orig_head: Option<&ObjectId>,
) -> i32 {
    let head_msg = opts.reflog_message(Some("start"), Some(&[b"checkout ", onto_name].concat()));
    let action = opts.sequencer_reflog_action();
    let ropts = ResetWorkingTreeOptions {
        oid: Some(onto),
        orig_head,
        flags: RESET_WORKING_TREE_DETACH
            | RESET_WORKING_TREE_UPDATE_HEAD
            | RESET_WORKING_TREE_UPDATE_ORIG_HEAD
            | RESET_WORKING_TREE_RUN_POST_CHECKOUT_HOOK,
        head_msg: Some(&head_msg),
        default_reflog_action: Some(&action),
        ..ResetWorkingTreeOptions::default()
    };
    if reset_working_tree(r, &ropts) != 0 {
        abandon_rebase(opts);
        return error!("could not detach HEAD");
    }
    0
}

fn stopped_at_head(r: &'static Repository) -> i32 {
    let commit = repo_get_oid(r, b"HEAD").and_then(|head| lookup_commit(r, &head));
    match commit.filter(|commit| commit.parse(r) == 0) {
        Some(commit) => eprintf!(_("Stopped at {}\n"), b(&get_message(commit).label)),
        None => eprintf!(_("Stopped at HEAD\n")),
    }
    0
}

/// Whether the todo list was read again; its first item is the next one then.
fn reread_todo_if_changed(r: &'static Repository, todo_list: &mut TodoList, opts: &ReplayOpts) -> Result<bool, ()> {
    let mut buf = Vec::new();
    if read_file_or_whine(&mut buf, &opts.todo_path()) < 0 {
        return Err(());
    }
    if buf == todo_list.buf[todo_list.line_offset(todo_list.current + 1)..] {
        return Ok(false);
    }
    // Reread the todo file if it has changed.
    todo_list.items.clear();
    if todo_list.read_populate(r, opts) != 0 {
        return Err(()); // message was printed
    }
    Ok(true)
}

fn pick_one_commit(
    r: &'static Repository,
    todo_list: &TodoList,
    opts: &mut ReplayOpts,
    check_todo: &mut bool,
    reschedule: &mut bool,
) -> i32 {
    let item = &todo_list.items[todo_list.current];
    let arg = todo_list.arg(item);

    let pick_res = do_pick_commit(r, item, opts, todo_list.is_final_fixup(), check_todo);
    if !opts.is_rebase_i() {
        return match pick_res {
            PickResult::Error => -1,
            PickResult::Conflicts => 1,
            PickResult::Ok | PickResult::Dropped => 0,
        };
    }

    let Some(commit) = item.commit else { BUG!("no commit to pick") };
    if pick_res == PickResult::Error {
        // Reschedule
        *reschedule = true;
        return -1;
    }
    if item.command == TodoCommand::Edit {
        let conflicts = pick_res == PickResult::Conflicts;

        // NEEDSWORK: Do not record the commit as rewritten when
        // continuing if it was dropped. Does it even make sense
        // to stop if the commit was dropped?
        if !conflicts {
            if !opts.verbose {
                term_clear_line();
            }
            eprintf!(_("Stopped at {}...  {}\n"), short_commit_name(r, commit), b(arg));
        }
        return error_with_patch(r, Some(commit), arg, opts, i32::from(conflicts), pick_res == PickResult::Ok);
    }
    match pick_res {
        PickResult::Ok => {
            record_in_rewritten(&commit.object.oid, todo_list.peek_command(1));
            0
        }
        PickResult::Dropped => {
            if todo_list.is_final_fixup() {
                flush_rewritten_pending();
            }
            0
        }
        _ if item.command.is_fixup() => error_failed_squash(r, Some(commit), opts, arg),
        _ => {
            // If we are rewording and have either
            // fast-forwarded already, or are about to
            // create a new root commit, we want to amend,
            // otherwise we do not.
            let to_amend = item.command == TodoCommand::Reword
                && repo_get_oid(r, b"HEAD")
                    .is_some_and(|oid| commit.object.oid == oid || opts.squash_onto == Some(oid));
            error_with_patch(r, Some(commit), arg, opts, 1, to_amend)
        }
    }
}

/// Carries out the current command. Returns the result, or the final result of
/// the sequence as an error.
fn run_command_of_todo(
    r: &'static Repository,
    todo_list: &TodoList,
    opts: &mut ReplayOpts,
    check_todo: &mut bool,
    reschedule: &mut bool,
) -> Result<i32, i32> {
    let item = &todo_list.items[todo_list.current];
    let arg = todo_list.arg(item);
    // Some functions of upstream look beyond the end of the argument.
    let rest = until_nul(&todo_list.buf[item.arg_offset..]);

    let res = match item.command {
        command if command <= TodoCommand::Squash => {
            let res = pick_one_commit(r, todo_list, opts, check_todo, reschedule);
            if res == 0 && item.command == TodoCommand::Edit {
                return Err(0);
            }
            return Ok(res);
        }
        TodoCommand::Exec => {
            if !opts.verbose {
                term_clear_line();
            }
            let res = do_exec(r, arg, opts);
            if res != 0 && opts.reschedule_failed_exec {
                *reschedule = true;
            }
            *check_todo = true;
            return Ok(res);
        }
        TodoCommand::Label => do_label(r, arg),
        TodoCommand::Reset => do_reset(r, rest, item.arg_len, opts),
        TodoCommand::Merge => {
            let res = do_merge(r, item.commit, rest, item.arg_len, item.flags, check_todo, opts);
            if res < 0 {
                *reschedule = true;
            } else if let Some(commit) = item.commit {
                record_in_rewritten(&commit.object.oid, todo_list.peek_command(1));
            }
            if res > 0 {
                // failed with merge conflicts
                return Err(error_with_patch(r, item.commit, arg, opts, res, false));
            }
            return Ok(res);
        }
        TodoCommand::UpdateRef => do_update_ref(r, arg),
        command if !command.is_noop() => return Err(error!("unknown command {}", command as i32)),
        _ => 0,
    };
    *reschedule |= res != 0;
    Ok(res)
}

/// Updates the branch that was rebased and shows what has happened.
fn finish_rebase(r: &'static Repository, opts: &mut ReplayOpts) -> i32 {
    let refs = get_main_ref_store(the_repository());
    let mut head_ref = Vec::new();

    if read_oneliner(&mut head_ref, &rebase_path_head_name(), 0) && head_ref.starts_with(b"refs/") {
        let Some(head) = repo_get_oid(r, b"HEAD") else { return error!("cannot read HEAD") };
        let mut buf = Vec::new();
        let orig = read_oneliner(&mut buf, &rebase_path_orig_head(), 0).then(|| get_oid_hex(&buf, r.hash_algo()));
        let Some(orig) = orig.flatten() else { return error!("could not read orig-head") };
        let mut onto = Vec::new();
        if !read_oneliner(&mut onto, &rebase_path_onto(), 0) {
            return error!("could not read 'onto'");
        }
        let msg = opts.reflog_message(Some("finish"), Some(&[&head_ref[..], b" onto ", &onto].concat()));
        if refs.update_ref(Some(&msg), &head_ref, &head, Some(&orig), REF_NO_DEREF, ActionOnErr::Msg) != 0 {
            return error!("could not update {}", b(&head_ref));
        }
        let msg = opts.reflog_message(Some("finish"), Some(&[b"returning to ", &head_ref[..]].concat()));
        if refs.update_symref(b"HEAD", &head_ref, Some(&msg)) != 0 {
            return error!("could not update HEAD to {}", b(&head_ref));
        }
    }

    if opts.verbose {
        let mut rev = RevInfo::new(r, None);
        rev.diff = true;
        rev.diffopt.output_format = DIFF_FORMAT_DIFFSTAT;
        rev.disable_stdin = true;

        let mut buf = Vec::new();
        if read_oneliner(&mut buf, &rebase_path_orig_head(), 0)
            && let Some(orig) = repo_get_oid(r, &buf)
            && let Some(head) = repo_get_oid(r, b"HEAD")
        {
            diff_tree_oid(Some(&orig), Some(&head), b"", &mut rev.diffopt);
            rev.log_tree_diff_flush();
        }
    }
    flush_rewritten_pending();
    let rewritten = rebase_path_rewritten_list();
    if stat(&rewritten).is_some_and(|st| st.st_size > 0) {
        let mut child =
            ChildProcess { in_: open(&rewritten, libc::O_RDONLY, 0), git_cmd: true, ..ChildProcess::default() };
        child.args(["notes", "copy", "--for-rewrite=rebase"]);
        // we don't care if this copying failed
        run_command(&mut child);

        let mut hook_opt = RunHooksOpt { path_to_stdin: Some(rewritten), ..RunHooksOpt::default() };
        hook_opt.args.push(b"rebase".to_vec());
        run_hooks_opt(Some(r), "post-rewrite", hook_opt);
    }
    apply_autostash(&rebase_path_autostash());

    if !opts.quiet {
        if !opts.verbose {
            term_clear_line();
        }
        eprintf!(_("Successfully rebased and updated {}.\n"), b(&head_ref));
    }

    if do_update_refs(r, opts.quiet) != 0 { -1 } else { 0 }
}

fn pick_commits(r: &'static Repository, todo_list: &mut TodoList, opts: &mut ReplayOpts) -> i32 {
    let mut reschedule = false;

    if opts.allow_ff
        && (opts.signoff
            || opts.no_commit
            || opts.record_origin
            || opts.should_edit()
            || opts.committer_date_is_author_date
            || opts.ignore_date)
    {
        BUG!("options that change commits do not allow a fast-forward");
    }
    if read_and_refresh_cache(r, opts) != 0 {
        return -1;
    }

    unlink(&rebase_path_message());
    unlink(&rebase_path_stopped_sha());
    unlink(&rebase_path_amend());
    unlink(&rebase_path_patch());
    unlink(git_path_merge_labels(r));
    remove_pseudoref(r, b"AUTO_MERGE");
    remove_pseudoref(r, b"REBASE_HEAD");

    while let Some(&item) = todo_list.items.get(todo_list.current) {
        let mut check_todo = false;

        if todo_list.save(opts, reschedule) != 0 {
            return -1;
        }
        if opts.is_rebase_i() {
            if item.command != TodoCommand::Comment {
                todo_list.done_nr += 1;
                if let Some(mut f) = fopen_write(&rebase_path_msgnum(), libc::O_TRUNC) {
                    f.printf(format_args!("{}\n", todo_list.done_nr));
                    f.close();
                }
                if !opts.quiet {
                    let end = if opts.verbose { "\n" } else { "\r" };
                    eprintf!(_("Rebasing ({}/{}){}"), todo_list.done_nr, todo_list.total_nr, end);
                }
            }
            unlink(&rebase_path_author_script());
            unlink(git_path_merge_head(r));

            if item.command == TodoCommand::Break {
                if !opts.verbose {
                    term_clear_line();
                }
                return stopped_at_head(r);
            }
        }
        opts.ctx.message.clear();
        opts.ctx.have_message = false;
        let res = match run_command_of_todo(r, todo_list, opts, &mut check_todo, &mut reschedule) {
            Ok(res) => res,
            Err(res) => return res,
        };

        if reschedule {
            advise!(
                "Could not execute the todo command\n\n    {}\n\
                 It has been rescheduled; To edit the command before continuing, please\n\
                 edit the todo list first:\n\n    git rebase --edit-todo\n    git rebase --continue\n",
                b(todo_list.line(todo_list.current))
            );
            if todo_list.save(opts, reschedule) != 0 {
                return -1;
            }
            if let Some(commit) = item.commit {
                write_rebase_head(&commit.object.oid);
            }
        } else if opts.is_rebase_i() && check_todo && res == 0 {
            match reread_todo_if_changed(r, todo_list, opts) {
                Ok(true) => continue,
                Ok(false) => {}
                Err(()) => return -1,
            }
        }

        if res != 0 {
            return res;
        }

        todo_list.current += 1;
    }

    if opts.is_rebase_i() {
        let res = finish_rebase(r, opts);
        if res != 0 {
            return res;
        }
    }

    // Sequence of picks finished successfully; cleanup by
    // removing the .git/sequencer directory
    sequencer_remove_state(opts.action)
}

fn continue_single_pick(r: &'static Repository, opts: &mut ReplayOpts) -> i32 {
    if !pick_or_revert_in_progress(r) {
        return error!("no cherry-pick or revert in progress");
    }

    let mut cmd = ChildProcess { git_cmd: true, ..ChildProcess::default() };
    disable_auto_maintenance(opts, &mut cmd);
    cmd.arg("commit");

    // continue_single_pick() handles the case of recovering from a
    // conflict.  should_edit() doesn't handle that case; for a conflict,
    // we want to edit if the user asked for it, or if they didn't specify
    // and stdin is a tty.
    if !opts.edit.unwrap_or_else(|| isatty(0)) {
        // Include --cleanup=strip as well because we don't want the
        // "# Conflicts:" messages.
        cmd.args(["--no-edit", "--cleanup=strip"]);
    }
    run_command(&mut cmd)
}

/// Whether the last command was a fixup whose message is to be cleaned up now.
/// May change `flags`.
fn skip_fixup(
    r: &'static Repository,
    opts: &mut ReplayOpts,
    todo_list: &TodoList,
    flags: &mut u32,
) -> Result<bool, i32> {
    let next_is_fixup = todo_list.peek_command(0).is_some_and(TodoCommand::is_fixup);
    let ctx = &mut opts.ctx;

    // we are in a fixup/squash chain
    ctx.current_fixup_count -= 1;
    if ctx.current_fixups.is_empty() {
        BUG!("Incorrect current_fixups:\n{}", b(&ctx.current_fixups));
    }
    // Also removes the trailing newline
    let len = ctx.current_fixups.iter().rposition(|&c| c == b'\n').unwrap_or(0);
    ctx.current_fixups.truncate(len);
    let path = rebase_path_current_fixups();
    if write_message(&ctx.current_fixups, &path, false) < 0 {
        return Err(error!("could not write file: '{}'", b(&path)));
    }

    // If a fixup/squash in a fixup/squash chain failed, the
    // commit message is already correct, no need to commit
    // it again.
    //
    // Only if it is the final command in the fixup/squash
    // chain, and only if the chain is longer than a single
    // fixup/squash command (which was just skipped), do we
    // actually need to re-commit with a cleaned up commit
    // message.
    if ctx.current_fixup_count > 0 && !next_is_fixup {
        // If there was not a single "squash" in the
        // chain, we only need to clean up the commit
        // message, no need to bother the user with
        // opening the commit message in the editor.
        if !seen_squash(ctx) && !seen_fixup_edit_msg(ctx) {
            *flags = (*flags & !EDIT_MSG) | CLEANUP_MSG;
        }
        return Ok(true);
    }
    if next_is_fixup {
        // We need to update the squash message to skip
        // the latest commit message.
        let Ok(Some(commit)) = parse_head(r) else { return Err(error!("could not parse HEAD")) };
        let message = commit_message_in_output_encoding(r, commit);
        let path = rebase_path_squash_msg();
        if write_message(find_commit_subject(&message).0, &path, false) != 0 {
            return Err(error!("could not write file: '{}'", b(&path)));
        }
    }
    Ok(false)
}

fn commit_staged_changes(r: &'static Repository, opts: &mut ReplayOpts, todo_list: &TodoList) -> i32 {
    let mut flags = ALLOW_EMPTY | EDIT_MSG;
    let mut final_fixup = false;
    let reflog_action = opts.reflog_message(Some("continue"), None);

    if has_unstaged_changes(r, true) {
        return error!("cannot rebase: You have unstaged changes.");
    }

    let is_clean = !has_uncommitted_changes(r, false);

    if !is_clean && !file_exists(&rebase_path_message()) {
        return error_staged_changes(opts);
    }

    let amend = rebase_path_amend();
    if file_exists(&amend) {
        let Some(head) = repo_get_oid(r, b"HEAD") else { return error!("cannot amend non-existing commit") };

        let mut rev = Vec::new();
        if !read_oneliner(&mut rev, &amend, 0) {
            return error!("invalid file: '{}'", b(&amend));
        }
        let Some(to_amend) = get_oid_hex(&rev, r.hash_algo()) else {
            return error!("invalid contents: '{}'", b(&amend));
        };
        if !is_clean && head != to_amend {
            return error!(
                "\nYou have uncommitted changes in your working tree. Please, commit them\n\
                 first and then run 'git rebase --continue' again."
            );
        }
        // When skipping a failed fixup/squash, we need to edit the
        // commit message, the current fixup list and count, and if it
        // was the last fixup/squash in the chain, we need to clean up
        // the commit message and if there was a squash, let the user
        // edit it.
        if !is_clean || opts.ctx.current_fixup_count == 0 {
            // this is not the final fixup
        } else if head != to_amend || !file_exists(&rebase_path_stopped_sha()) {
            // was a final fixup or squash done manually?
            if !todo_list.peek_command(0).is_some_and(TodoCommand::is_fixup) {
                unlink(&rebase_path_fixup_msg());
                unlink(&rebase_path_squash_msg());
                forget_fixups(opts);
            }
        } else {
            final_fixup = match skip_fixup(r, opts, todo_list, &mut flags) {
                Ok(final_fixup) => final_fixup,
                Err(ret) => return ret,
            };
        }

        flags |= AMEND_MSG;
    }

    if is_clean {
        let refs = get_main_ref_store(r);
        if refs.ref_exists(b"CHERRY_PICK_HEAD") && remove_pseudoref(r, b"CHERRY_PICK_HEAD") != 0 {
            return error!("could not remove CHERRY_PICK_HEAD");
        }

        let merge_msg = git_path_merge_msg(r);
        if unlink(merge_msg) != 0 && errno() != libc::ENOENT {
            return error_errno!("could not remove '{}'", b(merge_msg));
        }

        if !final_fixup {
            return 0;
        }
    }

    let message = rebase_path_message();
    if run_git_commit((!final_fixup).then_some(&message[..]), &reflog_action, opts, flags) != 0 {
        return error!("could not commit staged changes.");
    }

    unlink(&amend);
    unlink(git_path_merge_head(r));
    remove_pseudoref(r, b"AUTO_MERGE");
    if final_fixup {
        unlink(&rebase_path_fixup_msg());
        unlink(&rebase_path_squash_msg());
    }
    if opts.ctx.current_fixup_count > 0 {
        // Whether final fixup or not, we just cleaned up the commit
        // message...
        forget_fixups(opts);
    }
    0
}

/// Goes on with a sequence that has stopped.
pub fn sequencer_continue(r: &'static Repository, opts: &mut ReplayOpts) -> i32 {
    let mut todo_list = TodoList::default();

    if read_and_refresh_cache(r, opts) != 0 || opts.read_populate() != 0 {
        return -1;
    }
    if !opts.is_rebase_i() && !file_exists(&opts.todo_path()) {
        return continue_single_pick(r, opts);
    }
    let res = todo_list.read_populate(r, opts);
    if res != 0 {
        return res;
    }

    if opts.is_rebase_i() {
        let dropped = rebase_path_dropped();
        if file_exists(&dropped) {
            let res = todo_list_check_against_backup(r, opts, &todo_list);
            if res != 0 {
                return res;
            }
            unlink(&dropped);
        }

        if commit_staged_changes(r, opts, &todo_list) != 0 {
            return -1;
        }

        let stopped_sha = rebase_path_stopped_sha();
        if file_exists(&stopped_sha) {
            let mut buf = Vec::new();
            if read_oneliner(&mut buf, &stopped_sha, READ_ONELINER_SKIP_IF_EMPTY)
                && let Some(oid) = get_oid_hex(&buf, r.hash_algo())
            {
                record_in_rewritten(&oid, todo_list.peek_command(0));
            }
        }
    } else {
        // Verify that the conflict has been resolved
        if pick_or_revert_in_progress(r) {
            let res = continue_single_pick(r, opts);
            if res != 0 {
                return res;
            }
        }
        if index_differs_from(r, b"HEAD", None, false) {
            return error_dirty_index(r, opts);
        }
        todo_list.current += 1;
    }

    pick_commits(r, &mut todo_list, opts)
}

fn single_pick(r: &'static Repository, commit: CommitRef, opts: &mut ReplayOpts) -> i32 {
    let command = if opts.action == ReplayAction::Pick { TodoCommand::Pick } else { TodoCommand::Revert };
    let mut item = TodoItem::new(command);
    item.commit = Some(commit);
    match do_pick_commit(r, &item, opts, false, &mut false) {
        PickResult::Error => -1,
        PickResult::Conflicts => 1,
        PickResult::Ok | PickResult::Dropped => 0,
    }
}

/// Picks or reverts the commits of `opts.revs`.
pub fn sequencer_pick_revisions(r: &'static Repository, opts: &mut ReplayOpts) -> i32 {
    if read_and_refresh_cache(r, opts) != 0 {
        return -1;
    }

    let Some(revs) = &mut opts.revs else { BUG!("no revisions to pick") };
    for entry in &revs.pending {
        // This happens when using --stdin.
        let Some(name) = entry.name.as_deref().filter(|name| !name.is_empty()) else { continue };

        let Some(oid) = repo_get_oid(r, name) else { return error!("{}: bad revision", b(name)) };
        if lookup_commit_reference_gently(r, &oid, true).is_none() {
            let ty = r.objects().object_type(&oid).map_or("", |ty| ty.name());
            return error!("{}: can't cherry-pick a {}", b(name), ty);
        }
    }

    // If we were called as "git cherry-pick <commit>", just
    // cherry-pick/revert it, set CHERRY_PICK_HEAD /
    // REVERT_HEAD, and don't touch the sequencer state.
    // This means it is possible to cherry-pick in the middle
    // of a cherry-pick sequence.
    if let [rev] = &revs.cmdline[..]
        && rev.whence == RevCmd::Rev
        && revs.no_walk
        && rev.flags == 0
    {
        if !revs.prepare_walk() {
            return error!("revision walk setup failed");
        }
        let Some(commit) = revs.get_revision() else { return error!("empty commit set passed") };
        if revs.get_revision().is_some() {
            BUG!("unexpected extra commit from walk");
        }
        return single_pick(r, commit, opts);
    }

    // Start a new cherry-pick/ revert sequence; but
    // first, make sure that an existing one isn't in
    // progress
    let mut todo_list = TodoList::default();
    if walk_revs_populate_todo(&mut todo_list, opts) != 0 || create_seq_dir(r) < 0 {
        return -1;
    }

    let head = repo_get_oid(r, b"HEAD");
    if head.is_none() && opts.action == ReplayAction::Revert {
        return error!("can't revert as initial commit");
    }
    let head = head.unwrap_or_else(|| r.hash_algo().null_oid());
    if write_message(head.to_string().as_bytes(), &git_path_head_file(), true) != 0 || opts.save() != 0 {
        return -1;
    }

    update_abort_safety_file();
    pick_commits(r, &mut todo_list, opts)
}

/// What `complete_action()` needs to know about the base of a rebase.
pub struct RebaseOnto<'a> {
    pub shortrevisions: &'a [u8],
    pub onto_name: &'a [u8],
    pub onto: CommitRef,
    pub orig_head: Option<&'a ObjectId>,
}

/// Lets the user edit the todo list, and carries it out.
pub fn complete_action(
    r: &'static Repository,
    opts: &mut ReplayOpts,
    flags: u32,
    onto: &RebaseOnto<'_>,
    commands: &[Vec<u8>],
    autosquash: bool,
    update_refs: bool,
    todo_list: &mut TodoList,
) -> i32 {
    let todo_file = rebase_path_todo();
    let mut oid = onto.onto.object.oid;
    let shortonto = repo_find_unique_abbrev(r, &oid, DEFAULT_ABBREV.get());

    if todo_list.buf.is_empty() {
        todo_list.items.push(TodoItem::new(TodoCommand::Noop));
    }

    if update_refs && todo_list.add_update_ref_commands() != 0 {
        return -1;
    }

    if autosquash && todo_list.rearrange_squash() != 0 {
        return -1;
    }

    if !commands.is_empty() {
        todo_list.add_exec_commands(commands);
    }

    if todo_list.count_commands() == 0 {
        abandon_rebase(opts);
        return error!("nothing to do");
    }

    let mut new_todo = TodoList::default();
    let names = Some((onto.shortrevisions, shortonto.as_bytes()));
    match edit_todo_list(r, opts, todo_list, &mut new_todo, names, flags) {
        -1 => return -1,
        -2 => {
            abandon_rebase(opts);
            return -1;
        }
        -3 => {
            abandon_rebase(opts);
            return error!("nothing to do");
        }
        -4 => {
            checkout_onto(r, opts, onto.onto_name, &oid, onto.orig_head);
            return -1;
        }
        _ => {}
    }

    // Expand the commit IDs
    new_todo.buf = new_todo.to_buf(r, None, 0);
    // Nothing is done yet, and we're reparsing, so let's reset the count
    new_todo.total_nr = 0;
    if new_todo.parse_insn_buffer(r, opts) < 0 {
        BUG!("invalid todo list after expanding IDs:\n{}", b(&new_todo.buf));
    }

    if opts.allow_ff && new_todo.skip_unnecessary_picks(r, &mut oid) != 0 {
        return error!("could not skip unnecessary pick commands");
    }

    if new_todo.write_to_file(r, &todo_file, None, None, None, flags & !TODO_LIST_SHORTEN_IDS) != 0 {
        return error_errno!("could not write '{}'", b(&todo_file));
    }

    if checkout_onto(r, opts, onto.onto_name, &oid, onto.orig_head) != 0 {
        return -1;
    }

    if require_clean_work_tree(r, tr!("rebase"), None, true, true) {
        return -1;
    }

    new_todo.write_total_nr();
    pick_commits(r, &mut new_todo, opts)
}
