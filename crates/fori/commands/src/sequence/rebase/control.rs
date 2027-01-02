use super::{Action, Journal, Options, Ready, Replay, Request, prepare};
use crate::{
    Context, ExitStatus,
    effects::{refs, sequence as state},
    merge, revision,
    sequence::resume::read,
    stage, switch,
};
use fori_core::{Error, HashKind, Id, Result};
use fori_refs::RefName;

// Unlike a conflict, a stop on a newly empty patch retains CHERRY_PICK_HEAD.
// Delete it before the reset cleanup, even when the next command is another pick.
pub(super) fn clear_pick<H: HashKind>(ctx: &Context<'_>, refs: &dyn fori_refs::RefStore<H>) -> Result<()> {
    if refs.resolve(RefName::new(b"CHERRY_PICK_HEAD")?)?.id.is_some() {
        state::operation_head(ctx, refs, b"CHERRY_PICK_HEAD", None)?;
    }
    switch::clear_state(ctx, refs, &ctx.repo.config.reflog_ident()?)
}

pub(super) struct Resume<H: HashKind> {
    pub onto: Id<H>,
    pub completed: usize,
    pub skip: bool,
    pub rewritten: Vec<u8>,
    pub folding: Vec<Id<H>>,
    pub resolved: Option<Id<H>>,
    pub rescheduled: Option<Attempt<H>>,
    pub retry: Option<super::fold::Messages>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Attempt<H: HashKind> {
    pub active: Id<H>,
    pub auto: Option<Id<H>>,
}

// save_todo appends the attempted command to done before running it. A failed
// pick goes back on todo without removing that row, even on repeated failures.
fn rescheduled<H: HashKind>(
    ctx: &Context<'_>,
    machine: &Replay<'_, H>,
    journal: &Journal,
    rewritten: &[u8],
    (original, onto, tip): (Id<H>, Id<H>, Id<H>),
    branch: &[u8],
) -> Result<Option<Attempt<H>>> {
    let completed = journal.completed;
    let dir = ctx.repo.layout.git_dir.join("rebase-merge");
    let source = |line: &[u8]| line.strip_prefix(b"pick ")?.split(|&b| b == b' ').next().and_then(Id::<H>::from_hex);
    let Some(active) = source(journal.line(completed)?) else { return Ok(None) };
    let git = &ctx.repo.layout.git_dir;
    // A successful pick immediately before the obstruction can leave its tree.
    let auto = match machine.refs.read(RefName::new(b"AUTO_MERGE")?)? {
        None => None,
        Some(fori_refs::Target::Direct(id, _))
            if tip != onto && id == revision::tree(machine.objects, tip, &mut Vec::new())? =>
        {
            Some(id)
        }
        _ => return Ok(None),
    };
    for key in [b"CHERRY_PICK_HEAD".as_slice(), b"REVERT_HEAD", b"MERGE_HEAD"] {
        if machine.refs.read(RefName::new(key)?)?.is_some() {
            return Ok(None);
        }
    }
    for name in ["MERGE_MSG", "MERGE_MODE", "MERGE_LABELS", "MERGE_RR", "SQUASH_MSG"] {
        if read(git, name)?.is_some() {
            return Ok(None);
        }
    }
    if let Some(author) = read(&dir, "author-script")? {
        let mut body = Vec::new();
        machine.objects.read(&active, &mut body)?;
        if author != super::Pause::author(&body) {
            return Ok(None);
        }
    }
    let direct = |key, id| -> Result<bool> {
        Ok(matches!(machine.refs.read(RefName::new(key)?)?, Some(fori_refs::Target::Direct(value, _)) if value == id))
    };
    if !direct(b"REBASE_HEAD", active)?
        || !direct(b"HEAD", tip)?
        || !direct(b"ORIG_HEAD", original)?
        || !branch.starts_with(b"refs/heads/")
        || !direct(branch, original)?
        || read(&dir, "orig-head")?.as_deref() != Some(format!("{original}\n").as_bytes())
        || read(&dir, "onto")?.as_deref() != Some(format!("{onto}\n").as_bytes())
        || read(&dir, "head-name")?.as_deref() != Some([branch, b"\n"].concat().as_slice())
        || read(&dir, "msgnum")?.as_deref() != Some(format!("{completed}\n").as_bytes())
        || read(&dir, "end")?.as_deref() != Some(format!("{}\n", journal.count() - 1).as_bytes())
    {
        return Ok(None);
    }
    let (done, todo) = journal.split(completed)?;
    if read(&dir, "done")?.as_deref() != Some(done)
        || read(&dir, "git-rebase-todo")?.as_deref() != Some(todo)
        || read(&dir, "rewritten-list")?.as_deref().unwrap_or_default() != rewritten
    {
        return Ok(None);
    }
    let Some(backup) = read(&dir, "git-rebase-todo.backup")? else { return Ok(None) };
    let mut planned = backup.split(|&b| b == b'\n').filter(|line| !line.is_empty() && !line.starts_with(b"#"));
    // Count only distinct attempts before the todo boundary. Never collapse
    // adjacent commands in the remaining program or edit the journal itself.
    for i in 0..journal.count() {
        let line = journal.line(i)?;
        if i < completed && line == journal.line(i + 1)? {
            continue;
        }
        if source(line).is_none() || planned.next() != Some(line) {
            return Ok(None);
        }
    }
    if planned.next().is_some() {
        return Ok(None);
    }
    let mut cursor = tip;
    let mut raw = Vec::new();
    let mut mappings = rewritten.split_inclusive(|&b| b == b'\n').rev();
    for i in (0..completed).rev() {
        let line = journal.line(i)?;
        if line == journal.line(i + 1)? {
            continue;
        }
        let Some(id) = source(line) else { return Ok(None) };
        if cursor == onto || id == active || mappings.next() != Some(format!("{id} {cursor}\n").as_bytes()) {
            return Ok(None);
        }
        machine.objects.read(&cursor, &mut raw)?;
        let commit = fori_history::Commit::<H>::parse(&raw)?;
        let Some(parent) = crate::sequence::plan::parent(None, &commit)? else { return Ok(None) };
        cursor = parent;
    }
    if cursor != onto || mappings.next().is_some() {
        return Ok(None);
    }
    super::check_observers(ctx)?;
    Ok(Some(Attempt { active, auto }))
}

pub(super) fn saved_signing(dir: &std::path::Path) -> Result<Option<Vec<u8>>> {
    read(dir, "gpg_sign_opt")?
        .map(|raw| {
            let key = raw.strip_suffix(b"\n").unwrap_or(&raw).strip_prefix(b"-S");
            key.map(<[u8]>::to_vec).ok_or_else(|| Error::invalid("invalid saved rebase signing option"))
        })
        .transpose()
}

// Git refreshes before reading the basic state. An incomplete header is not
// authority to reset tracked files: refresh only a still-clean attached start.
fn refresh_start<H: HashKind>(ctx: &Context<'_>, refs: &dyn fori_refs::RefStore<H>, branch: &[u8]) -> Result<()> {
    let dir = ctx.repo.layout.git_dir.join("rebase-merge");
    for entry in std::fs::read_dir(&dir).map_err(|e| Error::io("read", &dir, e))? {
        let name = entry.map_err(|e| Error::io("read", &dir, e))?.file_name();
        if name != "head-name" && name != "orig-head" {
            return Ok(());
        }
    }
    let head = refs.resolve(RefName::new(b"HEAD")?)?;
    let Some(tip) = head.id else { return Ok(()) };
    if head.name != branch || read(&dir, "orig-head")?.is_some_and(|line| line != format!("{tip}\n").as_bytes()) {
        return Ok(());
    }
    refresh_clean(ctx, refs, branch, tip, &ctx.objects::<H>()?, stage::Snapshot::read(&ctx.repo.layout.index_file)?)
        .map(drop)
}

pub(super) fn refresh_clean<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn fori_refs::RefStore<H>,
    branch: &[u8],
    tip: Id<H>,
    objects: &fori_odb::ObjectStore<H>,
    snapshot: stage::Snapshot<H>,
) -> Result<bool> {
    if super::has_hook(ctx, "post-index-change")?
        || ctx.repo.config.entries().any(|(_, key, _)| key.starts_with(b"filter."))
        || snapshot.index.conflicts().next().is_some()
        || crate::sequence::plan::preview_index(ctx, objects, &snapshot.index)?.0
            != revision::tree(objects, tip, &mut Vec::new())?
        || super::edit::unstaged(ctx, objects, &snapshot)?
    {
        return Ok(false);
    }
    super::check_checkout(refs, branch, tip)?;
    let refresh = state::refresh_snapshot(ctx, objects, snapshot)?;
    Ok(refresh.clean && refresh.blocked.is_none())
}

pub(super) fn run<H: HashKind>(ctx: &mut Context<'_>, command: &[u8], am_only: bool) -> Result<ExitStatus> {
    let mut dir = ctx.repo.layout.git_dir.join("rebase-merge");
    let apply = !dir.symlink_metadata().is_ok_and(|m| m.is_dir());
    if am_only && !apply {
        return Err(Error::invalid("ambiguous rebase state"));
    }
    if apply {
        dir = ctx.repo.layout.git_dir.join("rebase-apply");
        if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) || read(&dir, "applying")?.is_some() {
            return Err(Error::invalid("no rebase in progress"));
        }
        if read(&dir, "rebasing")?.is_none()
            && (am_only
                || read(&dir, "head-name")?.is_none()
                    && std::fs::read_dir(&dir).map_err(|e| Error::io("inspect rebase", &dir, e))?.next().is_some())
        {
            return Err(Error::invalid("unrecognized apply journal"));
        }
        // Abort and quit use only the backend-independent basic state.
        if command == b"--edit-todo" {
            return Err(Error::invalid("The --edit-todo action can only be used during interactive rebase."));
        }
        // Never treat an ordinary am session as a rebase.
        if !matches!(command, b"--abort" | b"--quit" | b"--skip" | b"--continue" | b"--show-current-patch") {
            return Err(Error::unsupported("apply backend rebase recovery"));
        }
    }
    if command != b"--show-current-patch" {
        let skip = (!apply && command == b"--skip").then_some("git-rebase-todo.lock");
        state::check_journal(&dir, skip)?;
    }
    let required = |name| read(&dir, name)?.ok_or_else(|| Error::corrupt(format!("missing rebase {name}")));
    if command == b"--edit-todo" {
        let Some(todo) = read(&dir, "git-rebase-todo")? else {
            eprintln!("error: missing git-rebase-todo; save local edits and run 'git rebase --abort' to restart");
            return Ok(ExitStatus::Failure);
        };
        if read(&dir, "stopped-sha")?.is_none()
            && super::missing::interrupted::<H>(&dir, &read(&dir, "done")?.unwrap_or_default(), &todo, command)?
        {
            return Ok(ExitStatus::Failure);
        }
        return super::edit::ongoing::<H>(ctx, &todo);
    }
    if command == b"--show-current-patch" {
        let source = if apply {
            Id::<H>::parse(required("original-commit")?.trim_ascii_end())?.to_string()
        } else {
            "REBASE_HEAD".to_owned()
        };
        let args = [source.into(), "--".into()];
        fori_core::trace::builtin("show", &args);
        return crate::log::show(ctx, &args);
    }
    let mail = apply.then(|| super::apply::Journal::read(&dir)).transpose()?;
    let saved = super::Receipt::<H>::read(&dir)?;
    if saved.is_some() {
        crate::pull::autostash::check(ctx)?;
    }
    let refs = refs::store::<H>(ctx)?;
    let labels = if apply { super::topology::Labels::new() } else { super::topology::Labels::load(ctx, &*refs)? };
    if matches!(command, b"--abort" | b"--quit") {
        labels.check_removal(ctx)?;
    }
    let verify = |ctx: &Context<'_>| {
        super::check_saved(ctx, apply, saved)?;
        match &mail {
            Some(journal) => journal.verify(),
            None => labels.check_cleanup(ctx, "rebase cleanup"),
        }
    };
    let remove = |ctx: &Context<'_>, checkout: Option<(&[u8], Id<H>)>| {
        let published = || {
            if command == b"--quit"
                && let Some(super::Receipt { id, .. }) = saved
            {
                // A label transaction can displace stash@{0} while leaving the direct tip intact.
                let current = refs::store::<H>(ctx)?;
                let name = RefName::new(b"refs/stash")?;
                if !matches!(current.read(name)?, Some(fori_refs::Target::Direct(tip, _)) if tip == id)
                    || !current
                        .reflog_for_edit(name)?
                        .checked_entries()
                        .next_back()
                        .transpose()?
                        .is_some_and(|entry| entry.new == id)
                {
                    return Err(Error::invalid(format!(
                        "refs/stash or its reflog changed after saving autostash {id}; inspect the stash and rebase journal before recovery"
                    )));
                }
            }
            if let Some((name, tip)) = checkout {
                super::check_checkout(&*refs, name, tip)?;
            }
            Ok(())
        };
        published()?;
        if !apply {
            labels.check_cleanup(ctx, "rebase cleanup")?;
            labels.check_removal(ctx)?;
        }
        labels.finish(ctx, &*refs)?;
        super::check_saved(ctx, apply, saved)?;
        state::retire_rebase_with(&dir, saved.map(|s| s.id), || {
            verify(ctx)?;
            published()
        })
    };
    if command == b"--quit" {
        if let Some(super::Receipt { id, .. }) = saved {
            let head = refs.resolve(RefName::new(b"HEAD")?)?;
            crate::pull::autostash::Saved::resume(ctx, id)?;
            verify(ctx)?;
            crate::stash::save(ctx, &*refs, id, b"autostash")?;
            remove(ctx, head.id.map(|tip| (head.name.as_slice(), tip)))?;
            eprintln!(
                "Autostash exists; creating a new stash entry.\nYour changes are safe in the stash.\nYou can run \"git stash pop\" or \"git stash drop\" at any time."
            );
        } else {
            remove(ctx, None)?;
        }
        return Ok(ExitStatus::Success);
    }
    let action = super::reflog_action();
    let name = read(&dir, "head-name")?.unwrap_or_default();
    let branch = name.trim_ascii_end();
    let partial = || -> Result<()> {
        if command == b"--skip"
            && !am_only
            && saved.is_none()
            && let Some(journal) = &mail
        {
            super::apply::skip_partial(ctx, &*refs, &dir, journal, &name)?;
        }
        Ok(())
    };
    let target = if branch == b"detached HEAD" {
        None
    } else if branch.starts_with(b"refs/heads/") {
        Some(RefName::new(branch)?)
    } else {
        if name.is_empty() {
            partial()?;
        }
        eprintln!("error: invalid rebase head-name");
        return Ok(ExitStatus::Failure);
    };
    let saved_id =
        |key| -> Result<_> { Ok(Id::<H>::parse(read(&dir, key)?.unwrap_or_default().trim_ascii_end()).ok()) };
    let (Some(original), Some(onto)) = (saved_id("orig-head")?, saved_id("onto")?) else {
        if !apply && target.is_some() && matches!(command, b"--continue" | b"--skip") && saved.is_none() {
            refresh_start(ctx, &*refs, branch)?;
        }
        partial()?;
        eprintln!("error: incomplete rebase state");
        return Ok(ExitStatus::Failure);
    };
    let objects = ctx.objects::<H>()?;
    let head = refs.resolve(RefName::new(b"HEAD")?)?;
    let reset = crate::sequence::check_reset_locks(ctx, branch);
    if command != b"--continue"
        && let Err(error) = reset
    {
        return Err(error);
    }
    let locks = reset
        .and_then(|()| crate::sequence::check_replay_locks(ctx))
        .and_then(|()| crate::sequence::check_locks([ctx.repo.layout.git_dir.join("REBASE_HEAD.lock")]));
    if let Err(error) = locks {
        if command == b"--abort" || !matches!(error.reason(), fori_core::Reason::Locked(_)) {
            return Err(error);
        }
        eprintln!("error: {error}");
        let action = if command == b"--skip" { "--skip" } else { "--continue" };
        crate::sequence::recovery(&error, "rebase", &[action.into()]);
        return Ok(ExitStatus::Failure);
    }
    // A user can check out a temporary branch while stopped (for
    // example, during bisect). Abort reattaches the original branch;
    // it must not move the temporary branch or discard a moved tip.
    let reattach = command == b"--abort" && target.is_some() && head.name.starts_with(b"refs/heads/");
    let attached = head.name != b"HEAD" && !reattach;
    // Before detach the initial short todo can be visible without any progress.
    // Only the single pick already at HEAD is safe to replay while attached.
    let initial = if attached
        && !apply
        && matches!(command, b"--continue" | b"--skip")
        && head.name == branch
        && head.id == Some(original)
        && read(&dir, "done")?.is_none()
        && read(&dir, "msgnum")?.is_none()
        && (read(&dir, "end")?.is_none() || command == b"--skip" && read(&dir, "end")?.as_deref() == Some(b"1\n"))
        && read(&dir, "message")?.is_none()
        && read(&dir, "stopped-sha")?.is_none()
        && read(&dir, "drop_redundant_commits")?.is_some()
        && let Some(todo) = read(&dir, "git-rebase-todo")?
    {
        let minimum = revision::minimum(&ctx.repo.config, &objects)?;
        let step = super::fold::Step { id: original, mode: super::fold::Mode::Pick };
        let lines = super::journal::Instructions::new(ctx, &objects, false)?;
        let plan = Journal::plan(&lines, &[step], (Some(onto), original), onto, minimum, &[], &Default::default())?;
        let expected = plan.backup(ctx)?;
        let full = plan.split(0)?.1;
        let short = super::edit::render(ctx, &objects, full, Some(minimum))?;
        let backup = read(&dir, "git-rebase-todo.backup")?;
        let snapshot = stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        let (index, _) = crate::sequence::plan::preview_index(ctx, &objects, &snapshot.index)?;
        if backup.as_deref().is_some_and(|b| b != expected) || !state::refresh_snapshot(ctx, &objects, snapshot)?.clean
        {
            None
        } else if todo == full && backup.is_some() && index == revision::tree(&objects, onto, &mut Vec::new())? {
            // Checkout landed before the ref update. Count the pending pick, not a resolution.
            if command == b"--skip" {
                Some(todo)
            } else {
                plan.begin(ctx)?;
                None
            }
        } else {
            (index == revision::tree(&objects, original, &mut Vec::new())?
                && todo.strip_prefix(short.as_slice()) == expected.strip_prefix(full))
            .then_some(todo)
        }
    } else {
        None
    };
    let destination = target.map(|name| refs.resolve(name)).transpose()?;
    let moved = destination.as_ref().is_some_and(|dest| dest.name != branch || dest.id != Some(original));
    let abort = command == b"--abort";
    if moved
        && (abort || command == b"--skip" || !apply && command == b"--continue")
        && saved.is_none()
        && head.name == b"HEAD"
        && let Some(tip) = head.id
        && destination.as_ref().is_some_and(|dest| dest.name == branch && dest.id == Some(tip))
        && super::rollback::published(ctx, &objects, &*refs, &dir, branch, (original, onto, tip), abort)?
    {
        return Ok(ExitStatus::Success);
    }
    if (attached && initial.is_none()) || moved {
        eprintln!("error: branch changed during rebase");
        if moved && head.id.is_some() && destination.is_some_and(|dest| dest.id == head.id) {
            eprintln!(
                "hint: The branch already points at HEAD. Verify the result before using 'git rebase --quit' to keep this checkout. Do not replay the commits."
            );
        } else {
            eprintln!(
                "hint: Save local edits and check 'git status'. If detach failed, run 'git rebase --abort' and retry. Use 'git rebase --quit' to keep the current checkout instead."
            );
        }
        return Ok(ExitStatus::Failure);
    }
    let tip = head.id.ok_or_else(|| Error::invalid("missing HEAD"))?;
    let tree = revision::tree(&objects, tip, &mut Vec::new())?;
    let snapshot = stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    merge::preflight::index(ctx, &snapshot.index)?;
    if command == b"--abort" {
        let old = revision::tree(&objects, original, &mut Vec::new())?;
        merge::preflight::target(ctx, &objects, tree, old, None)?;
        let restore = saved.map(|s| merge::restore::Restore::plan(ctx, &objects, s.id, old)).transpose()?;
        // A held MERGE_RR lock must leave the conflict and journal intact.
        crate::rerere::run(ctx, &["clear".into()])?;
        if !switch::transition(
            ctx,
            &objects,
            Some(tree),
            old,
            (switch::Operation::DiscardTracked, switch::Ignored::Overwrite),
            true,
        )? {
            return Err(Error::invalid(format!("could not move back to {original}")));
        }
        let hex = original.hex();
        let dest = if target.is_some() { branch } else { hex.as_bytes() };
        let log = [action.as_ref(), b" (abort): returning to ", dest].concat();
        super::check_checkout(&*refs, &head.name, tip)?;
        if target.is_some() {
            super::update_direct(ctx, &*refs, (&head.name, tip), branch, Some(original), original, &log)?;
        }
        super::move_checkout(ctx, &*refs, (&head.name, tip), target, original, &log)?;
        clear_pick(ctx, &*refs)?;
        super::check_checkout(&*refs, branch, original)?;
        state::operation_head(ctx, &*refs, b"REBASE_HEAD", None)?;
        super::check_checkout(&*refs, branch, original)?;
        state::finish_merge(ctx, &*refs)?;
        if let Some(restore) = restore {
            verify(ctx)?;
            super::check_restore(ctx, &*refs, branch, original)?;
            restore.apply(ctx, &objects, &*refs)?;
        }
        remove(ctx, Some((branch, original)))?;
        return Ok(ExitStatus::Success);
    }
    if command == b"--continue"
        && (snapshot.index.conflicts().next().is_some() || super::edit::unstaged(ctx, &objects, &snapshot)?)
    {
        ctx.line(b"You must edit all merge conflicts and then\nmark them as resolved using git add")?;
        return Ok(ExitStatus::Failure);
    }
    if let Some(journal) = mail {
        let session =
            super::apply::Session { dir: &dir, branch, original, onto, before: Ready { tip, tree }, saved, am_only };
        return match session.resume(ctx, &objects, &*refs, snapshot, journal, command == b"--skip") {
            Err(e)
                if command == b"--continue"
                    && matches!(e.reason(), fori_core::Reason::Corrupt(_) | fori_core::Reason::Invalid(_)) =>
            {
                eprintln!("error: {e}");
                Ok(ExitStatus::Failure)
            }
            result => result,
        };
    }
    let amend = read(&dir, "amend")?.map(|v| Id::<H>::parse(v.trim_ascii_end())).transpose()?;
    let mut folding = Vec::new();
    if let Some(pending) = read(&dir, "rewritten-pending")? {
        for line in pending.split(|b| *b == b'\n').filter(|s| !s.is_empty()) {
            folding.push(Id::<H>::parse(line)?);
        }
    }
    // The message files survive a resolved squash when a later pick
    // conflicts. Only current-fixups denotes an active amendment.
    let fixups = read(&dir, "current-fixups")?;
    if fixups.is_some() && (folding.is_empty() || read(&dir, "message-squash")?.is_none()) {
        return Err(Error::unsupported("incomplete fixup metadata"));
    }
    let rerere_auto = match read(&dir, "allow_rerere_autoupdate")?.as_deref().map(<[u8]>::trim_ascii) {
        Some(b"--rerere-autoupdate") => {
            crate::working::check_write_config(ctx)?;
            Some(true)
        }
        Some(b"--no-rerere-autoupdate") => Some(false),
        None | Some(b"") => None,
        _ => return Err(Error::invalid("invalid saved rerere option")),
    };
    // Only the option saved at the start selects signing, not the current configuration.
    let signing = saved_signing(&dir)?;
    let ignore_date = read(&dir, "ignore_date")?.is_some();
    let done = read(&dir, "done")?;
    labels.check_history(ctx, done.as_deref().unwrap_or_default(), true)?;
    let mut todo = match initial {
        Some(todo) => todo,
        None => required("git-rebase-todo")?,
    };
    // A fast-forward publishes the empty todo, then its sole noop in done,
    // then msgnum. Only the first gap needs the noop put back on the todo.
    let mut recorded_noop = None;
    if done.is_none() && todo.trim_ascii().is_empty()
        || done.as_deref() == Some(b"noop\n") && todo.is_empty() && read(&dir, "msgnum")?.is_none()
    {
        let minimum = revision::minimum(&ctx.repo.config, &objects)?;
        let lines = super::journal::Instructions::plain(&objects);
        let plan = Journal::plan(&lines, &[], (Some(onto), original), onto, minimum, &[], &Default::default())?;
        let expected = plan.backup(ctx)?;
        if command != b"--continue"
            || tip != onto
            || !todo.is_empty()
            || read(&dir, "end")?.as_deref() != Some(b"1\n")
            || read(&dir, "msgnum")?.is_some()
            || read(&dir, "stopped-sha")?.is_some()
            || read(&dir, "drop_redundant_commits")?.is_none()
            || read(&dir, "git-rebase-todo.backup")?.as_deref() != Some(expected.as_ref())
            || !crate::ranges::history(ctx, &objects)?.is_ancestor(original, onto)?
            || crate::sequence::plan::preview_index(ctx, &objects, &snapshot.index)?.0 != tree
        {
            eprintln!("error: no commits parsed.");
            return Ok(ExitStatus::Failure);
        }
        if done.is_none() {
            todo = b"noop\n".to_vec();
        } else {
            super::check_observers(ctx)?;
            if target.is_none()
                || !matches!(refs.read(RefName::new(b"ORIG_HEAD")?)?, Some(fori_refs::Target::Direct(id, _)) if id == original)
            {
                return Err(Error::invalid("unexpected fast-forward rebase origin"));
            }
            for key in [b"REBASE_HEAD".as_slice(), b"AUTO_MERGE", b"CHERRY_PICK_HEAD", b"REVERT_HEAD", b"MERGE_HEAD"] {
                if refs.read(RefName::new(key)?)?.is_some() {
                    return Err(Error::invalid("unexpected operation during fast-forward rebase"));
                }
            }
            for key in ["MERGE_MSG", "MERGE_MODE", "MERGE_LABELS", "MERGE_RR", "SQUASH_MSG"] {
                if read(&ctx.repo.layout.git_dir, key)?.is_some() {
                    return Err(Error::invalid("unexpected merge state during fast-forward rebase"));
                }
            }
            recorded_noop = Some(super::journal::Opening::capture(
                ctx,
                &[
                    ("head-name", &[branch, b"\n"].concat()),
                    ("orig-head", format!("{original}\n").as_bytes()),
                    ("onto", format!("{onto}\n").as_bytes()),
                    ("interactive", b""),
                    ("no-reschedule-failed-exec", b""),
                    ("drop_redundant_commits", b""),
                    ("git-rebase-todo.backup", &expected),
                    ("git-rebase-todo", b""),
                    ("done", b"noop\n"),
                    ("end", b"1\n"),
                ],
            )?);
        }
    }
    let dropped = read(&dir, "dropped")?.is_some();
    if dropped || done.is_none() {
        // A rejected first edit stops after detaching, before writing done.
        // The editor's short object names have not yet been expanded.
        if super::validate::invalid(ctx, &objects, &todo)? {
            eprintln!("{}", super::missing::ADVICE);
            return Ok(ExitStatus::Failure);
        }
    }
    // The command boundary can exclude a trailing blank after update-ref.
    let done_len = done.as_ref().map_or(0, Vec::len);
    let (journal, ids, completed) = Journal::parse(done.unwrap_or_default(), &todo, |name| {
        Id::parse(name).or_else(|_| crate::ranges::commit(ctx, &objects, name))
    })?;
    let updates = super::updates::Updates::resume(ctx, &journal, &objects, &labels, onto)?;
    if dropped {
        journal.begin(ctx)?;
        let expanded = super::edit::render(ctx, &objects, &todo, None)?;
        if super::missing::rejected(ctx, &objects, &required("git-rebase-todo.backup")?, &expanded)? {
            return Ok(ExitStatus::Failure);
        }
        state::discard(ctx, "rebase-merge/dropped")?;
    }
    let checkpoint = super::Receipt::<H>::load(&dir, "squash-onto")?;
    let sentinel = checkpoint.map(|r| r.id);
    // Never drop a real parent on the authority of a displaced root marker.
    if let Some(id) = sentinel {
        let mut raw = Vec::new();
        objects.read(&id, &mut raw)?;
        let root = fori_history::Commit::<H>::parse(&raw)?;
        if id != onto
            || root.parents().next().is_some()
            || !root.message().is_empty()
            || !super::equivalent::empty(None, root.tree)?
        {
            return Err(Error::invalid("invalid rebase root checkpoint"));
        }
    } else {
        for i in 0..journal.count() {
            let (op, args) = super::edit::word(journal.line(i)?);
            if matches!(op, b"reset" | b"t") && args == super::topology::NEW_ROOT {
                return Err(Error::invalid("missing rebase root checkpoint"));
            }
        }
    }
    let signoff = read(&dir, "signoff")?.is_some();
    // The stopped message already has trailers. The remaining picks need
    // the arguments persisted by the process that started the rebase.
    let mut trailers = Vec::new();
    if let Some(raw) = read(&dir, "trailer")? {
        crate::mail::check_commit_trailers(&ctx.repo.config)?;
        for line in raw.split_inclusive(|&c| c == b'\n') {
            let arg = line.strip_suffix(b"\n").unwrap_or(line);
            if arg.is_empty() || arg.contains(&0) {
                return Err(Error::invalid("invalid rebase trailer"));
            }
            trailers.push(arg.to_vec());
        }
    }
    let author_date = read(&dir, "cdate_is_adate")?.is_some();
    let mut request = Request {
        action: &action,
        reschedule: read(&dir, "reschedule-failed-exec")?.is_some(),
        signoff,
        trailers,
        author_date,
        ignore_date,
        force: signoff || author_date || ignore_date,
        root: sentinel == Some(tip),
        strategy: crate::sequence::strategy::Strategy::load(&dir)?,
        commit_hook: signing.is_some()
            || super::has_hook(ctx, "post-commit")?
            || super::has_hook(ctx, "prepare-commit-msg")?,
        quiet: read(&dir, "quiet")?.is_some(),
        verbose: read(&dir, "verbose")?
            .map(|_| crate::diff_tree::LogDiff::parse(ctx, &["--stat".into()]))
            .transpose()?,
        reapply: true,
        redundant: if read(&dir, "keep_redundant_commits")?.is_some() {
            super::Redundant::Keep
        } else if read(&dir, "drop_redundant_commits")?.is_some() {
            super::Redundant::Drop
        } else {
            super::Redundant::Stop
        },
        ..Default::default()
    };
    let notes = crate::notes::rewrite::Rewrite::prepare(ctx, &*refs, &objects, "notes.rewrite.rebase")?;
    let machine = Replay {
        objects: &objects,
        refs: &*refs,
        action: Action::Pick,
        opts: Options {
            signoff,
            signing,
            author_date,
            ignore_date,
            rerere_auto,
            cleanup: super::super::configured_cleanup(ctx),
            ..Default::default()
        },
        minimum: revision::minimum(&ctx.repo.config, &objects)?,
        strategy: request.strategy.configure(merge::settings(&ctx.repo.config)?),
        rerere: crate::rerere::enabled(ctx)?,
    };
    let skip = command == b"--skip";
    let rewritten = read(&dir, "rewritten-list")?.unwrap_or_default();
    // Skipping still maps the stopped commit to the unchanged HEAD.
    let resolved = read(&dir, "stopped-sha")?.map(|s| Id::<H>::parse(s.trim_ascii_end())).transpose()?;
    let (base, pending) = if skip {
        (tree, Default::default())
    } else {
        crate::sequence::plan::preview_index(ctx, &objects, &snapshot.index)?
    };
    if !skip && tree != base && !ids.is_empty() && base == revision::tree(&objects, original, &mut Vec::new())? {
        return Err(Error::invalid("index matches the original branch; check for an interrupted 'git rebase --abort'"));
    }
    let starting = !skip
        && completed == 0
        && tip == onto
        && resolved.is_none()
        && !dropped
        && request.redundant == super::Redundant::Drop
        && read(&dir, "msgnum")?.is_none();
    // A failed first done write leaves the first pick in neither list. Even if
    // the user restores the staged tree, do not silently start at pick two.
    if starting
        && tree == base
        && let Some(end) = read(&dir, "end")?
        && end.trim_ascii() != journal.count().to_string().as_bytes()
    {
        eprintln!("error: incomplete rebase todo; check 'git rebase --edit-todo' or run 'git rebase --abort'");
        return Ok(ExitStatus::Failure);
    }
    let history = journal.text.get(..done_len).ok_or_else(|| Error::corrupt("missing rebase history"))?;
    // Empty-commit policy does not tell us whether a pick reached done.
    if !dropped
        && resolved.is_none()
        && (tree == base || read(&dir, "message")?.is_some())
        && super::missing::interrupted::<H>(&dir, history, &todo, command)?
    {
        return Ok(ExitStatus::Failure);
    }
    // An editor can add commands absent from the backup (including exec).
    // Check the independent counters before begin() recounts the shorter list.
    if !dropped && resolved.is_none() {
        let edited = request.redundant != super::Redundant::Drop || journal.observed() || !folding.is_empty();
        // In a plain pick sequence --skip explicitly consumes the current
        // pick. In an edited sequence the missing row need not be a pick.
        let lost = (edited || !skip && completed > 0)
            && read(&dir, "end")?
                .is_some_and(|end| revision::number(end.trim_ascii()).is_ok_and(|n| n > journal.count()));
        // done is published before msgnum, and neither implies execution.
        let pending = completed > 0
            && recorded_noop.is_none()
            && (edited || !journal.line(completed - 1)?.starts_with(b"pick "))
            && read(&dir, "msgnum")?.as_deref() != Some(format!("{completed}\n").as_bytes());
        if lost || pending {
            eprintln!("error: incomplete rebase todo; inspect done and git-rebase-todo before restarting");
            return Ok(ExitStatus::Failure);
        }
    }
    let mut attempted = None;
    let mut receipt = None;
    // A linear replay advances todo, then done, then HEAD. Do not finish
    // across a gap if a writer stopped between those publications.
    if !skip
        && resolved.is_none()
        && completed > 0
        && request.redundant == super::Redundant::Drop
        && (0..completed).all(|i| journal.line(i).is_ok_and(|line| line.starts_with(b"pick ")))
    {
        if completed < journal.count() && journal.line(completed - 1)? == journal.line(completed)? {
            receipt = super::rollback::retry_receipt(&dir)?;
            if tree == base && receipt.is_some() {
                attempted = rescheduled(ctx, &machine, &journal, &rewritten, (original, onto, tip), branch)?;
            }
            if attempted.is_none() {
                eprintln!("error: unfinished pick in rebase journal; verify the rescheduled command");
                return Ok(ExitStatus::Failure);
            }
        } else {
            let mut cursor = tip;
            let mut raw = Vec::new();
            // A skip can publish its mapping before the next todo lock fails.
            let last = journal.line(completed - 1)?.split(|b| *b == b' ').nth(1).and_then(Id::<H>::from_hex);
            let skipped =
                tree == base && last.is_some_and(|id| rewritten.ends_with(format!("{id} {tip}\n").as_bytes()));
            for _ in usize::from(skipped)..completed {
                if cursor == onto {
                    eprintln!(
                        "error: unfinished pick in rebase journal; save edits and run 'git rebase --abort' to restart"
                    );
                    return Ok(ExitStatus::Failure);
                }
                objects.read(&cursor, &mut raw)?;
                let Some(parent) = fori_history::Commit::<H>::parse(&raw)?.parents().next() else { break };
                cursor = parent;
            }
            if let Some(end) = read(&dir, "end")?
                && end.trim_ascii() != journal.count().to_string().as_bytes()
            {
                eprintln!("error: incomplete rebase todo; check 'git rebase --edit-todo' or run 'git rebase --abort'");
                return Ok(ExitStatus::Failure);
            }
        }
    }
    if tree != base && read(&dir, "message")?.is_none() {
        // Git refreshes clean entries before staged_changes_advice, even on refusal.
        if starting {
            super::check_observers(ctx)?;
            let refresh = state::refresh_snapshot(ctx, &objects, snapshot)?;
            if let Some(path) = refresh.blocked {
                return Err(fori_core::Reason::Locked(path).into());
            }
            // Do not shorten an existing total: it can be the only evidence of a lost todo row.
            if refresh.clean
                && let Some(backup) = read(&dir, "git-rebase-todo.backup")?
                && let Some(tail) = backup.strip_prefix(todo.as_slice())
                && tail.split(|&b| b == b'\n').all(|line| line.is_empty() || line.starts_with(b"#"))
                && read(&dir, "end")?.is_none()
                && read(&dir, "done")?.is_none()
                && branch.starts_with(b"refs/heads/")
                && ids.len() == journal.count()
                && (0..journal.count()).all(|i| journal.line(i).is_ok_and(|line| line.starts_with(b"pick ")))
            {
                // Only recreate a missing initial total. Recheck the plain journal
                // under end.lock; a peer can still create end, so never replace it.
                state::fresh_rebase_total(ctx, format!("{}\n", journal.count()).as_bytes(), || {
                    machine.check_head(b"HEAD", tip)?;
                    let orig_line = format!("{original}\n");
                    let onto_line = format!("{onto}\n");
                    let expected: &[(&str, &[u8])] = &[
                        ("git-rebase-todo", &todo),
                        ("git-rebase-todo.backup", &backup),
                        ("head-name", &name),
                        ("orig-head", orig_line.as_bytes()),
                        ("onto", onto_line.as_bytes()),
                        ("interactive", b""),
                        ("drop_redundant_commits", b""),
                        ("no-reschedule-failed-exec", b""),
                    ];
                    for &(key, value) in expected {
                        if read(&dir, key)?.as_deref() != Some(value) {
                            return Err(Error::invalid("initial rebase state changed"));
                        }
                    }
                    for entry in std::fs::read_dir(&dir).map_err(|e| Error::io("read", &dir, e))? {
                        let file = entry.map_err(|e| Error::io("read", &dir, e))?.file_name();
                        if file != "end.lock" && !expected.iter().any(|&(key, _)| file == key) {
                            return Err(Error::invalid("unexpected initial rebase state"));
                        }
                    }
                    if crate::sequence::plan::preview(ctx, &objects)?.0 != base
                        || !matches!(refs.read(RefName::new(branch)?)?, Some(fori_refs::Target::Direct(id, _)) if id == original)
                    {
                        return Err(Error::invalid("initial rebase state changed"));
                    }
                    Ok(())
                })?;
            }
        }
        eprintln!(
            "error: you have staged changes in your working tree\nIf these changes are meant to be squashed into the previous commit, run:\n\n  git commit --amend \n\nIf they are meant to go into a new commit, run:\n\n  git commit \n\nIn both cases, once you're done, continue with:\n\n  git rebase --continue\n"
        );
        return Ok(ExitStatus::Failure);
    }
    // A clean stop permits fast-forwarding only when no saved option rewrites the commit.
    request.force |= tree != base || !request.trailers.is_empty();
    let final_fixup = matches!(ids.as_slice(), [step] if step.mode == super::fold::Mode::Fixup);
    let edit_resolution =
        ids.first().is_some_and(|s| s.mode.edits_fold()) && !ids.iter().any(|s| s.mode == super::fold::Mode::Merge);
    if !skip
        && tree != base
        && !edit_resolution
        && !final_fixup
        && ids.first().is_some_and(|s| !matches!(s.mode, super::fold::Mode::Pick | super::fold::Mode::Merge))
    {
        return Err(Error::unsupported("fixup of unresolved commit"));
    }
    if !skip && tree != base && amend.is_some_and(|id| id != tip) {
        return Err(Error::unsupported("staged amendment after HEAD changed"));
    }
    // The real HEAD can also name the fork point. Keep the pending
    // resolution distinct so that reparenting doesn't rewrite that label.
    let placeholder = if !skip && tree != base && journal.has_labels() { Id::null() } else { tip };
    // An amendment replaces HEAD rather than descending from it. Use the same
    // parent as Resolution::prepare when finding bases for subsequent joins.
    let ancestor = if placeholder.is_null() && amend.is_some() {
        let mut raw = Vec::new();
        objects.read(&tip, &mut raw)?;
        fori_history::Commit::<H>::parse(&raw)?.parents().next().unwrap_or_else(Id::null)
    } else {
        tip
    };
    let mut chain = prepare(
        ctx,
        &machine,
        &request,
        Ready { tip: placeholder, tree: base },
        pending,
        (&ids, &journal, sentinel),
        Ready { tip: ancestor, tree: base },
    )?;
    if super::Receipt::root(ctx, sentinel)? != checkpoint {
        return Err(Error::invalid("squash-onto changed during rebase continuation"));
    }
    if fixups.is_none()
        && ids.first().is_some_and(|s| s.mode.edits_fold())
        && ids.get(1).is_some_and(|s| {
            matches!(
                s.mode,
                super::fold::Mode::Squash
                    | super::fold::Mode::Fixup
                    | super::fold::Mode::Replace
                    | super::fold::Mode::EditFixup
            )
        })
    {
        let sign = super::fold::signature(&machine, ctx)?;
        super::fold::resume(&objects, tip, b"", &mut chain.picks, crate::config::editor::comment(ctx)?, &sign)?;
    }
    let mut retry = None;
    if amend.is_none()
        && let Some(fixups) = fixups.as_deref()
        && let Some(pick) = chain.picks.first_mut()
        && pick.mode == super::fold::Mode::Squash
    {
        // A checkout obstruction reschedules the command after it has
        // already joined the current combination message.
        let messages =
            super::fold::retry_squash(&objects, tip, fixups, pick.source, &super::fold::signature(&machine, ctx)?)?;
        pick.plan.text = messages.render(crate::config::editor::comment(ctx)?);
        retry = Some(messages);
        pick.mode = super::fold::Mode::CombinedSquash;
    }
    merge::preflight::target(ctx, &objects, base, chain.end.tree, Some(&chain.pending))?;
    let prior = fixups.as_deref().and_then(|rows| rows.iter().rposition(|&b| b == b'\n').and_then(|n| rows.get(..n)));
    let dropped_fold = tree == base && amend == Some(tip) && resolved.is_some() && prior.is_some();
    let finish_fold = dropped_fold && !super::starts_fold(&journal, completed)?;
    if dropped_fold
        && !finish_fold
        && let (Some(&first), Some(rows)) = (folding.first(), prior)
    {
        let sign = super::fold::signature(&machine, ctx)?;
        super::fold::resume(&objects, first, rows, &mut chain.picks, crate::config::editor::comment(ctx)?, &sign)?;
    }
    if skip {
        crate::rerere::run(ctx, &["clear".into()])?;
        if finish_fold
            && !switch::transition(
                ctx,
                &objects,
                Some(tree),
                tree,
                (switch::Operation::DiscardTracked, switch::Ignored::Overwrite),
                true,
            )?
        {
            return Err(Error::invalid("could not discard worktree changes"));
        }
        if finish_fold {
            state::finish_merge(ctx, &*refs)?;
        }
    }
    if tree != base || finish_fold {
        let Some(resolution) =
            super::continue_pick::Resolution::prepare(ctx, &machine, Ready { tip, tree: base }, amend)?
        else {
            return Ok(ExitStatus::Failure);
        };
        let position = super::continue_pick::Position { branch, onto, journal: &journal, completed };
        let Some(new_tip) = resolution.commit(ctx, &machine, Ready { tip, tree }, position, None)? else {
            eprintln!("error: could not commit staged changes.");
            return Ok(ExitStatus::Failure);
        };
        if amend.is_some() {
            notes.amended(ctx, &*refs, &objects, format!("{tip} {new_tip}\n").as_bytes());
        }
        if final_fixup
            && let [pick] = chain.picks.as_mut_slice()
            && matches!(pick.commit, super::Outcome::Commit(..))
        {
            // The conflict editor may have changed the message or author.
            // Rebuild this amendment using the published resolution as base.
            let body = super::fold::amend(
                ctx,
                &machine,
                None,
                Ready { tip: new_tip, tree: pick.plan.merged.root },
                pick.mode,
                &mut pick.plan.text,
                &ctx.repo.config.committer()?,
            )?;
            let id = fori_core::hash_object(fori_core::ObjectKind::Commit, &body)?;
            pick.commit = super::Outcome::Commit(id, body);
            chain.start.tip = new_tip;
            chain.end.tip = id;
        } else if edit_resolution && chain.picks.first().is_some_and(|p| matches!(p.commit, super::Outcome::Commit(..)))
        {
            // The next editor will amend this resolution, not create a
            // descendant. Its actual result relinks the remaining picks.
            chain.start.tip = new_tip;
        } else {
            chain.reparent(new_tip)?;
        }
    }
    if let Some(opening) = recorded_noop {
        opening.check(ctx)?;
    }
    if attempted.is_some() {
        let refresh = state::refresh_snapshot(ctx, &objects, snapshot)?;
        if let Some(path) = refresh.blocked {
            return Err(fori_core::Reason::Locked(path).into());
        }
        if !refresh.clean
            || rescheduled(ctx, &machine, &journal, &rewritten, (original, onto, tip), branch)? != attempted
            || super::rollback::retry_receipt(&dir)? != receipt
        {
            return Err(Error::invalid("rescheduled rebase pick changed"));
        }
    }
    let draft = chain.capture_draft(ctx, &request)?;
    chain.publish(
        ctx,
        &machine,
        &request,
        super::Original {
            original,
            previous_orig: None,
            draft,
            checkout: Ready { tip, tree: base },
            checkout_name: &head.name,
            saved,
            branch,
            updates,
            labels,
            notes,
        },
        journal,
        Some(Resume {
            onto,
            completed,
            skip: skip && !finish_fold,
            rewritten,
            folding,
            resolved,
            retry,
            rescheduled: attempted,
        }),
    )
}
