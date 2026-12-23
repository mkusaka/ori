//! Applies a single commit.

use super::*;
use crate::commit::find_commit_subject;
use crate::merge::{checkout_fast_forward, try_merge_command};
use crate::merge_ort::{MergeOptions, MergeResult, merge_incore_nonrecursive, merge_switch_to_result};
use crate::trailer::amend_strbuf_with_trailers;

const CHERRY_PICKED_PREFIX: &[u8] = b"(cherry picked from commit ";

/// `enum pick_result`
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum PickResult {
    Error,
    Ok,
    Conflicts,
    Dropped,
}

pub const REBASE_RESOLVEMSG: &str = "Resolve all conflicts manually, mark them as resolved with\n\
    \"git add/rm <conflicted_files>\", then run \"git rebase --continue\".\n\
    You can instead skip this commit: run \"git rebase --skip\".\n\
    To abort and get back to the state before \"git rebase\", run \"git rebase --abort\".";

fn print_advice(r: &'static Repository, show_hint: bool, opts: &ReplayOpts) {
    let msg =
        if opts.is_rebase_i() { Some(REBASE_RESOLVEMSG.as_bytes().to_vec()) } else { getenv("GIT_CHERRY_PICK_HELP") };

    if let Some(msg) = msg {
        advise_if_enabled!(Advice::MergeConflict, "{}", b(&msg));
        // A conflict has occurred but the porcelain
        // (typically rebase --interactive) wants to take care
        // of the commit itself so remove CHERRY_PICK_HEAD
        remove_pseudoref(r, b"CHERRY_PICK_HEAD");
    } else if show_hint {
        if opts.no_commit {
            advise_if_enabled!(
                Advice::MergeConflict,
                "after resolving the conflicts, mark the corrected paths\nwith 'git add <paths>' or 'git rm <paths>'"
            );
        } else {
            if opts.action == ReplayAction::Pick {
                advise_if_enabled!(
                    Advice::MergeConflict,
                    "After resolving the conflicts, mark them with\n\
                     \"git add/rm <pathspec>\", then run\n\
                     \"git cherry-pick --continue\".\n\
                     You can instead skip this commit with \"git cherry-pick --skip\".\n\
                     To abort and get back to the state before \"git cherry-pick\",\n\
                     run \"git cherry-pick --abort\"."
                );
            } else if opts.action == ReplayAction::Revert {
                advise_if_enabled!(
                    Advice::MergeConflict,
                    "After resolving the conflicts, mark them with\n\
                     \"git add/rm <pathspec>\", then run\n\
                     \"git revert --continue\".\n\
                     You can instead skip this commit with \"git revert --skip\".\n\
                     To abort and get back to the state before \"git revert\",\n\
                     run \"git revert --abort\"."
                );
            } else {
                BUG!("unexpected pick action in print_advice()");
            }
        }
    }
}

pub(super) fn error_dirty_index(r: &'static Repository, opts: &ReplayOpts) -> i32 {
    if r.read_index_unmerged() != 0 {
        return error_resolve_conflict(opts.action.name());
    }

    error!("your local changes would be overwritten by {}.", opts.action.name());

    if advice_enabled(Advice::CommitBeforeMerge) {
        advise!("commit your changes or stash them to proceed.");
    }
    -1
}

pub(super) fn update_abort_safety_file() {
    // Do nothing on a single-pick
    if !file_exists(&git_path_seq_dir()) {
        return;
    }
    let r = the_repository();
    let head = repo_get_oid(r, b"HEAD").unwrap_or_else(|| r.hash_algo().null_oid());
    write_file(&git_path_abort_safety_file(), head.to_string());
}

pub(super) fn fast_forward_to(
    r: &'static Repository,
    to: &ObjectId,
    from: &ObjectId,
    unborn: bool,
    opts: &ReplayOpts,
) -> i32 {
    r.read_index();
    if checkout_fast_forward(r, from, to, true) != 0 {
        return -1; // the callee should have complained already
    }

    let sb = format!("{}: fast-forward", opts.action.name());
    let null = r.hash_algo().null_oid();
    let old = if unborn && !opts.is_rebase_i() { &null } else { from };

    let mut err = Vec::new();
    let mut transaction = get_main_ref_store(the_repository()).transaction_begin(0);
    let updated = transaction
        .update(b"HEAD", Some(RefValue::Oid(to)), Some(RefValue::Oid(old)), 0, Some(sb.as_bytes()), &mut err)
        .and_then(|()| transaction.commit(&mut err));
    drop(transaction);
    if updated.is_err() {
        error!("{}", b(&err));
        return -1;
    }

    update_abort_safety_file();
    0
}

/// The tree of a commit, or the empty tree without a commit.
fn tree_or_empty(r: &'static Repository, commit: Option<CommitRef>) -> Option<TreeRef> {
    match commit {
        Some(commit) => commit.tree(r),
        None => lookup_tree(r, r.hash_algo().empty_tree()),
    }
}

/// Returns 0 for a clean merge, 1 for conflicts and a negative number for
/// errors. Adds the conflicts to the message.
fn do_recursive_merge(
    r: &'static Repository,
    base: Option<CommitRef>,
    next: Option<CommitRef>,
    base_label: &[u8],
    next_label: &[u8],
    head: &ObjectId,
    opts: &mut ReplayOpts,
) -> i32 {
    let mut index_lock = LockFile::new();
    if r.hold_locked_index(&mut index_lock, LOCK_REPORT_ON_ERROR) < 0 {
        return -1;
    }

    r.read_index();

    let mut o = MergeOptions::new_ui(r);
    let label = |commit: Option<CommitRef>, label: &[u8]| {
        if commit.is_some() { label.to_vec() } else { b"(empty tree)".to_vec() }
    };
    o.ancestor = Some(label(base, base_label));
    o.branch1 = b"HEAD".to_vec();
    o.branch2 = label(next, next_label);
    o.show_rename_progress = true;

    let Some(head_tree) = parse_tree_indirect(the_repository(), head) else {
        return error!("unable to read tree ({})", head);
    };
    let (Some(next_tree), Some(base_tree)) = (tree_or_empty(r, next), tree_or_empty(r, base)) else {
        return error!("unable to read tree ({})", next.or(base).map_or(*head, |commit| commit.object.oid));
    };

    for xopt in &opts.xopts {
        o.parse(xopt);
    }

    let mut result = MergeResult::default();
    merge_incore_nonrecursive(&mut o, base_tree, head_tree, next_tree, &mut result);
    let show_output = !opts.is_rebase_i() || result.clean == 0;
    // TODO: merge_switch_to_result will update index/working tree;
    // we only really want to do that if !result.clean || this is
    // the final patch to be picked.  But determining this is the
    // final patch would take some work, and "head_tree" would need
    // to be replace with the tree the index matched before we
    // started doing any picks.
    merge_switch_to_result(&o, head_tree, &mut result, true, show_output);
    let clean = result.clean;
    if clean < 0 {
        index_lock.rollback();
        return clean;
    }

    if !r.index().write_locked(&mut index_lock, COMMIT_LOCK | SKIP_IF_UNCHANGED) {
        return error!("{}: Unable to write new index file", opts.action.name());
    }

    if clean == 0 {
        append_conflicts_hint(&r.index(), &mut opts.ctx.message, opts.default_msg_cleanup);
    }

    i32::from(clean == 0)
}

fn get_cache_tree_oid(istate: &IndexState) -> Option<ObjectId> {
    if !istate.cache_tree_fully_valid() && !istate.cache_tree_update(0) {
        error!("unable to update cache tree");
        return None;
    }
    istate.cache_tree.borrow().as_ref().map(|it| it.oid)
}

/// Whether the index has the tree of HEAD; -1 on error.
fn is_index_unchanged(r: &'static Repository) -> i32 {
    let refs = get_main_ref_store(the_repository());
    let head_tree_oid = match refs.resolve_ref_unsafe(b"HEAD", RESOLVE_REF_READING) {
        Err(_) => {
            // Check to see if this is an unborn branch
            let unborn = refs
                .resolve_ref_unsafe(b"HEAD", RESOLVE_REF_READING | RESOLVE_REF_NO_RECURSE)
                .is_ok_and(|head| head.name.starts_with(b"refs/heads/") && head.oid.is_null());
            if !unborn {
                return error!("could not resolve HEAD commit");
            }
            Some(*r.hash_algo().empty_tree())
        }
        Ok(head) => {
            // If there is no head_commit, check_commit, called from
            // lookup_commit, would have indicated that head_commit is not
            // a commit object already. Otherwise, if
            // the commit is invalid, parse() will complain.  So
            // there is nothing for us to say here.  Just return failure.
            let Some(head_commit) = lookup_commit(r, &head.oid).filter(|commit| commit.parse(r) == 0) else {
                return -1;
            };
            head_commit.tree_oid(r)
        }
    };

    match get_cache_tree_oid(&r.index()) {
        Some(oid) => i32::from(head_tree_oid == Some(oid)),
        None => -1,
    }
}

/// Should empty commits be allowed?  Return status:
///    <0: Error in is_index_unchanged(r) or is_original_commit_empty(commit)
///     0: Halt on empty commit
///     1: Allow empty commit
///     2: Drop empty commit
fn allow_empty(r: &'static Repository, opts: &ReplayOpts, commit: CommitRef) -> i32 {
    // For a commit that is initially empty, allow_empty determines if it
    // should be kept or not
    //
    // For a commit that becomes empty, keep_redundant_commits and
    // drop_redundant_commits determine whether the commit should be kept or
    // dropped. If neither is specified, halt.
    let index_unchanged = is_index_unchanged(r);
    if index_unchanged <= 0 {
        return index_unchanged; // we do not have to say --allow-empty
    }

    let originally_empty = is_original_commit_empty(commit);
    if originally_empty < 0 {
        originally_empty
    } else if originally_empty != 0 {
        i32::from(opts.allow_empty)
    } else if opts.keep_redundant_commits {
        1
    } else if opts.drop_redundant_commits {
        2
    } else {
        0
    }
}

pub(super) fn flush_rewritten_pending() {
    let pending = rebase_path_rewritten_pending();
    let mut buf = Vec::new();
    if read_file(&mut buf, &pending) > 0
        && let Some(newoid) = repo_get_oid(the_repository(), b"HEAD")
        && let Some(mut out) = fopen_write_or_warn(&rebase_path_rewritten_list(), true)
    {
        let lines = until_nul(&buf);
        let lines = lines.strip_suffix(b"\n").unwrap_or(lines);
        for line in lines.split(|&c| c == b'\n') {
            out.printf(format_args!("{} {}\n", b(line), newoid));
        }
        out.close();
        unlink(&pending);
    }
}

pub(super) fn record_in_rewritten(oid: &ObjectId, next_command: Option<TodoCommand>) {
    let Some(mut out) = fopen_write_or_warn(&rebase_path_rewritten_pending(), true) else { return };
    out.printf(format_args!("{oid}\n"));
    out.close();

    if !next_command.is_some_and(TodoCommand::is_fixup) {
        flush_rewritten_pending();
    }
}

/// The parent that the changes of the commit are relative to; `None` for a root
/// commit.
fn mainline_parent(commit: CommitRef, mainline: i32) -> Result<Option<CommitRef>, ()> {
    let oid = commit.object.oid;
    let missing = || {
        error!("commit {} does not have parent {}", oid, mainline);
        Err(())
    };
    let mut parents = list_iter(commit.parents());
    match list_count(commit.parents()) {
        0 => Ok(None),
        1 => {
            // Non-first parent explicitly specified as mainline for
            // non-merge commit
            if mainline > 1 { missing() } else { Ok(parents.next()) }
        }
        _ => {
            // Reverting or cherry-picking a merge commit
            if mainline == 0 {
                error!("commit {} is a merge but no -m option was given.", oid);
                return Err(());
            }
            let index = usize::try_from(mainline - 1).unwrap_or(usize::MAX);
            parents.nth(index).map_or_else(missing, |parent| Ok(Some(parent)))
        }
    }
}

pub(super) fn do_pick_commit(
    r: &'static Repository,
    item: &TodoItem,
    opts: &mut ReplayOpts,
    final_fixup: bool,
    check_todo: &mut bool,
) -> PickResult {
    let Some(commit) = item.commit else { BUG!("no commit to pick") };
    let picked = pick_commit(r, item.command, item.flags, commit, opts, final_fixup, check_todo);
    let Ok((res, dropped)) = picked else { return PickResult::Error };
    update_abort_safety_file();
    match res {
        ..0 => PickResult::Error,
        0 if dropped => PickResult::Dropped,
        0 => PickResult::Ok,
        1.. => PickResult::Conflicts,
    }
}

/// `do_pick_commit()` up to the label "leave". Returns the result, and whether
/// the commit was dropped; an error means that nothing has started.
fn pick_commit(
    r: &'static Repository,
    command: TodoCommand,
    item_flags: u32,
    commit: CommitRef,
    opts: &mut ReplayOpts,
    final_fixup: bool,
    check_todo: &mut bool,
) -> Result<(i32, bool), ()> {
    let edit = opts.should_edit();
    let mut flags = if edit { EDIT_MSG } else { 0 };
    let mut msg_file = (!edit).then(|| git_path_merge_msg(r).to_vec());
    let mut unborn = false;
    let mut author = None;
    let mut drop_commit = false;
    let commit_oid = commit.object.oid;
    let algo = r.hash_algo();

    let reflog_action = if opts.is_rebase_i() {
        opts.reflog_message(Some(&b(&command.to_bytes()).to_string()), None)
    } else {
        opts.sequencer_reflog_action()
    };

    let head = if opts.no_commit {
        // We do not intend to commit immediately.  We just want to
        // merge the differences in, so let's compute the tree
        // that represents the "current" state for the merge machinery
        // to work on.
        r.index().write_as_tree(r.index_file(), 0, None).map_err(|_| {
            error!("your index file is unmerged.");
        })?
    } else {
        let mut head = repo_get_oid(r, b"HEAD");
        // Do we want to generate a root commit?
        if command.is_pick_or_similar() && head.is_some() && head == opts.squash_onto {
            if command.is_fixup() {
                error!("cannot fixup root commit");
                return Err(());
            }
            flags |= CREATE_ROOT_COMMIT;
            unborn = true;
        } else if head.is_none() {
            unborn = true;
            head = Some(*algo.empty_tree());
        }
        let def = if unborn { algo.empty_tree().to_string().into_bytes() } else { b"HEAD".to_vec() };
        if index_differs_from(r, &def, None, false) {
            error_dirty_index(r, opts);
            return Err(());
        }
        head.unwrap_or(*algo.empty_tree())
    };
    r.index().discard();

    let parent = mainline_parent(commit, opts.mainline)?;
    let msg = get_message(commit);

    let fast_forward = opts.allow_ff
        && !command.is_fixup()
        && match parent {
            Some(parent) => parent.object.oid == head,
            None => unborn,
        };
    // To reword we amend the commit we just
    // picked or fast-forwarded. As the commit has
    // already been picked we want to use the same
    // set of commit flags regardless of how we
    // got here.
    let mut reword = |opts: &mut ReplayOpts| {
        *check_todo = true;
        run_git_commit(None, &reflog_action, opts, EDIT_MSG | VERIFY_MSG | AMEND_MSG | ALLOW_EMPTY)
    };

    let mut res;
    if fast_forward {
        if opts.is_rebase_i() {
            write_author_script(&msg.message);
        }
        res = fast_forward_to(r, &commit_oid, &head, unborn, opts);
        if res != 0 || command != TodoCommand::Reword {
            return Ok((res, false));
        }
        res = i32::from(reword(opts) != 0);
    } else {
        if let Some(parent) = parent
            && parent.parse(r) < 0
        {
            error!("{}: cannot parse parent commit {}", b(&command.to_bytes()), parent.object.oid);
            return Err(());
        }

        // "commit" is an existing commit.  We would want to apply
        // the difference it introduces since its first parent "prev"
        // on top of the current HEAD if we are cherry-pick.  Or the
        // reverse of it if we are revert.
        let (base, base_label, next, next_label) = if command == TodoCommand::Revert {
            sequencer_format_revert_message(
                r,
                &msg.subject,
                commit,
                parent,
                opts.commit_use_reference,
                &mut opts.ctx.message,
            );
            (Some(commit), &msg.label, parent, &msg.parent_label)
        } else {
            // Append the commit log message to ctx->message.
            let (body, subject_len) = find_commit_subject(&msg.message);
            let message = &mut opts.ctx.message;
            if subject_len != 0 {
                message.extend_from_slice(body);
            }

            if opts.record_origin {
                complete_line(message);
                if has_conforming_footer(message, None) == Footer::None {
                    message.push(b'\n');
                }
                message.extend_from_slice(CHERRY_PICKED_PREFIX);
                addf!(*message, "{})\n", commit_oid);
            }
            if !command.is_fixup() {
                author = get_author(&msg.message);
            }
            (parent, &msg.parent_label, Some(commit), &msg.label)
        };
        opts.ctx.have_message = true;

        if command.is_fixup() {
            if update_squash_messages(r, command, commit, opts, item_flags) != 0 {
                return Ok((-1, false));
            }
            flags |= AMEND_MSG;
            let squash_msg = rebase_path_squash_msg();
            let fixup_msg = rebase_path_fixup_msg();
            if !final_fixup {
                msg_file = Some(squash_msg);
            } else if file_exists(&fixup_msg) {
                msg_file = Some(fixup_msg);
            } else {
                let dest = git_path_squash_msg(r);
                unlink(dest);
                if !copy_file(r, dest, &squash_msg, 0o666) {
                    return Ok((error!("could not copy '{}' to '{}'", b(&squash_msg), b(dest)), false));
                }
                unlink(git_path_merge_msg(r));
                msg_file = Some(dest.to_vec());
                flags |= EDIT_MSG;
            }
        }

        if opts.signoff && !command.is_fixup() {
            append_signoff(&mut opts.ctx.message, 0, 0);
        }

        if !opts.trailer_args.is_empty() && !command.is_fixup() {
            amend_strbuf_with_trailers(&mut opts.ctx.message, &opts.trailer_args);
        }

        let builtin_strategy = matches!(opts.strategy.as_deref(), None | Some(b"recursive" | b"ort"));
        if opts.is_rebase_i() && write_author_script(&msg.message) < 0 {
            res = -1;
        } else if builtin_strategy || command == TodoCommand::Revert {
            res = do_recursive_merge(r, base, next, base_label, next_label, &head, opts);
            if res < 0 {
                return Ok((res, false));
            }

            res |= write_message(&opts.ctx.message, git_path_merge_msg(r), false);
        } else {
            if write_message(&opts.ctx.message, git_path_merge_msg(r), false) != 0 {
                return Ok((-1, false));
            }

            let strategy = opts.strategy.as_deref().unwrap_or_default();
            res = try_merge_command(r, strategy, &opts.xopts, &[base], head.to_string().as_bytes(), &[next]);
            // If there were conflicts, try_merge_command() returns 1,
            // any other no-zero return code means that either the merge
            // command could not be run, or it failed to merge.
            if res != 0 && res != 1 {
                res = -1;
            }
        }

        // If the merge was clean or if it failed due to conflict, we write
        // CHERRY_PICK_HEAD for the subsequent invocation of commit to use.
        // However, if the merge did not even start, then we don't want to
        // write it at all.
        let write_head = |name: &[u8]| {
            get_main_ref_store(the_repository()).update_ref(
                None,
                name,
                &commit_oid,
                None,
                REF_NO_DEREF,
                ActionOnErr::Msg,
            )
        };
        if matches!(command, TodoCommand::Pick | TodoCommand::Reword | TodoCommand::Edit)
            && !opts.no_commit
            && matches!(res, 0 | 1)
            && write_head(b"CHERRY_PICK_HEAD") != 0
        {
            res = -1;
        }
        if command == TodoCommand::Revert
            && ((opts.no_commit && res == 0) || res == 1)
            && write_head(b"REVERT_HEAD") != 0
        {
            res = -1;
        }

        if res != 0 {
            let (name, subject) = (short_commit_name(r, commit), b(&msg.subject));
            if command == TodoCommand::Revert {
                error!("could not revert {}... {}", name, subject);
            } else {
                error!("could not apply {}... {}", name, subject);
            }
            print_advice(r, res == 1, opts);
            repo_rerere(r, opts.allow_rerere_auto);
            return Ok((res, false));
        }

        match allow_empty(r, opts, commit) {
            1 => flags |= ALLOW_EMPTY,
            2 => {
                drop_commit = true;
                remove_pseudoref(r, b"CHERRY_PICK_HEAD");
                unlink(git_path_merge_msg(r));
                remove_pseudoref(r, b"AUTO_MERGE");
                eprintf!(_("dropping {} {} -- patch contents already upstream\n"), commit_oid, b(&msg.subject));
            }
            allow if allow < 0 => return Ok((allow, false)),
            _ => {} // there's nothing special to do
        }
        if !opts.no_commit && !drop_commit {
            res = if author.is_some() || command == TodoCommand::Revert || flags & AMEND_MSG != 0 {
                do_commit(r, msg_file.as_deref(), author.as_deref(), &reflog_action, opts, flags, &commit_oid)
            } else {
                error!("unable to parse commit author")
            };
            if res == 0 && command == TodoCommand::Reword {
                res = reword(opts);
            } else {
                *check_todo = flags & EDIT_MSG != 0;
            }
            // If "git commit" failed to run then res == -1, but we don't
            // want reschedule the last command because the picking the
            // commit was successful.
            res = i32::from(res != 0);
        }
    }

    if res == 0 && final_fixup {
        unlink(&rebase_path_fixup_msg());
        unlink(&rebase_path_squash_msg());
        forget_fixups(opts);
    }
    Ok((res, drop_commit))
}

/// The chain of fixups has ended.
pub(super) fn forget_fixups(opts: &mut ReplayOpts) {
    unlink(&rebase_path_current_fixups());
    opts.ctx.current_fixups.clear();
    opts.ctx.current_fixup_count = 0;
}
