use super::{Action, Progress, Ready, Replay, message};
use crate::{
    Context,
    commit::Cleanup,
    config::editor,
    effects::{
        hooks::{Hook, Outcome},
        refs, sequence as state,
    },
    prune_packed::Stamp,
    revision,
};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_refs::{Change, Edit, Expected, Follow, RefName, Target};

fn prepare(ctx: &Context<'_>, text: Vec<u8>, edit: bool, prior: Option<Stamp>) -> Result<Option<Vec<u8>>> {
    // Recheck after checkout. A newly installed hook has no lease on an existing draft.
    if !edit && !super::rebase::has_hook(ctx, "prepare-commit-msg")? {
        return Ok(Some(text));
    }
    let draft = crate::effects::message::Message::replay_checked(ctx, &text, prior)?;
    let outcome = if edit { draft.prepare_merge(ctx, true)? } else { draft.prepare(ctx)? };
    if outcome == Outcome::Veto {
        if !edit {
            eprintln!("error: 'prepare-commit-msg' hook failed");
        }
        return Ok(None);
    }
    let mut prepared = draft.read()?;
    if edit {
        prepared = match draft.edit(ctx, &prepared) {
            Err(err) if matches!(err.reason(), fori_core::Reason::Invalid(_)) => {
                eprintln!("error: {err}");
                return Ok(None);
            }
            result => result?,
        };
    }
    Ok(Some(prepared))
}

pub(super) const PICK_ADVICE: &[u8] = b"#\n# It looks like you may be committing a cherry-pick.\n# If this is not correct, please run\n#\tgit update-ref -d CHERRY_PICK_HEAD\n# and try again.\n\n";

fn template<H: HashKind>(
    ctx: &Context<'_>,
    machine: &Replay<'_, H>,
    tip: Id<H>,
    source: Id<H>,
    author: &[u8],
    text: &mut Vec<u8>,
) -> Result<()> {
    if !ctx.repo.config.boolean("commit.status", true)? {
        return Ok(());
    }
    let pick = machine.action == Action::Pick;
    // Git builtin/commit.c and wt-status.c: editor instructions for a clean pick.
    let cleanup = super::edited_cleanup(ctx)?;
    if !text.is_empty() && !text.ends_with(b"\n") {
        text.push(b'\n');
    }
    if pick {
        if cleanup == Cleanup::Scissors {
            crate::commit::append_cut(text, b"#");
        }
        text.extend_from_slice(PICK_ADVICE);
    }
    message::instructions(text, cleanup);
    if !pick && cleanup == Cleanup::Scissors {
        crate::commit::append_cut(text, b"#");
    }
    text.extend_from_slice(b"#\n");
    if pick && let Some(end) = author.iter().rposition(|b| *b == b'>') {
        let (who, date) = author.split_at(end.saturating_add(1));
        if !ctx.repo.config.committer()?.starts_with(who) {
            text.extend_from_slice(b"# Author:    ");
            text.extend_from_slice(who);
            text.push(b'\n');
        }
        text.extend_from_slice(b"# Date:      ");
        crate::for_each_ref::object::date_value(date.trim_ascii(), b"default", text)?;
        text.extend_from_slice(b"\n#\n");
    }
    let head = machine.refs.resolve(RefName::new(b"HEAD")?)?;
    if let Some(branch) = head.name.strip_prefix(b"refs/heads/") {
        super::resolution::branch_heading(ctx, machine.objects, tip, branch, text)?;
    } else {
        text.extend_from_slice(b"# HEAD detached at ");
        text.extend_from_slice(revision::abbreviated(machine.objects, tip, &tip.hex(), machine.minimum)?);
    }
    text.push(b'\n');
    if pick {
        text.extend_from_slice(b"# You are currently cherry-picking commit ");
        text.extend_from_slice(revision::abbreviated(machine.objects, source, &source.hex(), machine.minimum)?);
        text.extend_from_slice(b".\n#\n");
    } else if ctx.repo.layout.git_dir.join("sequencer/todo").exists() {
        text.extend_from_slice(b"# Revert currently in progress.\n#\n");
    }
    super::resolution::changes(ctx, machine.objects, (!tip.is_null()).then_some(tip), text)
}

pub(super) struct Pending<'a, H: HashKind> {
    pub checkout: &'a [u8],
    pub source: Id<H>,
    pub tree: Id<H>,
    pub stamp: Stamp,
    pub draft: Option<Stamp>,
    pub markers: Vec<(&'static str, Option<Stamp>)>,
    pub text: Vec<u8>,
}

impl<H: HashKind> Pending<'_, H> {
    // Edited commits and dropped picks retire more than MERGE_MSG. Snapshot before checkout hooks.
    pub(super) fn markers(ctx: &Context<'_>, edited: bool, drop: bool) -> Result<Vec<(&'static str, Option<Stamp>)>> {
        if !edited && !drop {
            return Ok(Vec::new());
        }
        ["MERGE_HEAD", "MERGE_LABELS", "MERGE_MODE"]
            .into_iter()
            .chain(drop.then_some("MERGE_RR"))
            .map(|name| Ok((name, Stamp::get(&ctx.repo.layout.git_dir.join(name))?)))
            .collect()
    }

    pub(super) fn drop_redundant(&self, ctx: &Context<'_>, machine: &Replay<'_, H>, tip: Id<H>) -> Result<()> {
        self.clear(ctx, machine, tip)?;
        state::finish_merge_checked(
            ctx,
            machine.refs,
            || self.check(ctx, machine, tip, false),
            || self.check_heads(machine, tip, false),
        )
    }

    fn clear(&self, ctx: &Context<'_>, machine: &Replay<'_, H>, tip: Id<H>) -> Result<()> {
        state::clear_pick_head(ctx, machine.refs, true, || self.check(ctx, machine, tip, true))
    }

    fn check_heads(&self, machine: &Replay<'_, H>, tip: Id<H>, active: bool) -> Result<()> {
        machine.check_head(self.checkout, tip)?;
        // Clean reverts never set REVERT_HEAD, but the fast path still deletes CHERRY_PICK_HEAD.
        let expected = (active && machine.action == Action::Pick).then_some(self.source);
        let actual = match machine.refs.read(RefName::new(b"CHERRY_PICK_HEAD")?)? {
            Some(Target::Direct(id, _)) => Some(id),
            Some(Target::Symbolic(_)) => return Err(Error::invalid("symbolic CHERRY_PICK_HEAD during replay")),
            None => None,
        };
        if actual != expected
            || machine.refs.read(RefName::new(b"REVERT_HEAD")?)?.is_some()
            || !matches!(machine.refs.read(RefName::new(b"AUTO_MERGE")?)?, Some(Target::Direct(id, _)) if id == self.tree)
        {
            return Err(Error::invalid("operation head changed during replay"));
        }
        Ok(())
    }

    fn check(&self, ctx: &Context<'_>, machine: &Replay<'_, H>, tip: Id<H>, active: bool) -> Result<()> {
        self.check_heads(machine, tip, active)?;
        for &(name, stamp) in &self.markers {
            if Stamp::get(&ctx.repo.layout.git_dir.join(name))? != stamp {
                return Err(Error::invalid(format!("{name} changed during replay")));
            }
        }
        let path = ctx.repo.layout.git_dir.join("MERGE_MSG");
        let (file, meta) = fori_core::open_regular(&path).map_err(|e| Error::io("open", &path, e))?;
        if Stamp::from_metadata(&meta) != self.stamp
            || !fori_core::matches_bytes(&file, &self.text).map_err(|e| Error::io("read", &path, e))?
            || Stamp::get(&path)? != Some(self.stamp)
        {
            return Err(Error::invalid("MERGE_MSG changed during replay"));
        }
        Ok(())
    }
}

pub(super) fn commit<H: HashKind>(
    ctx: &mut Context<'_>,
    machine: &Replay<'_, H>,
    ready: Ready<H>,
    pending: Pending<'_, H>,
    source_author: Vec<u8>,
) -> Result<Progress<H>> {
    let author = match machine.action {
        Action::Pick => source_author,
        Action::Revert => ctx.repo.config.author()?,
    };
    let edited = machine.opts.edit == Some(true);
    let tree = pending.tree;
    let cleanup = if edited { super::edited_cleanup(ctx)? } else { machine.opts.direct_cleanup() };
    let mut text =
        if edited && cleanup != Cleanup::Verbatim { message::draft(&pending.text) } else { pending.text.clone() };
    let selected;
    let prefix = if edited {
        selected = match crate::commit::draft_prefix(ctx, &text) {
            Ok(prefix) => prefix,
            Err(error) => {
                pending.check(ctx, machine, ready.tip, true)?;
                crate::effects::message::Message::replay_checked(ctx, &text, pending.draft)?;
                eprintln!("fatal: {error}");
                return Ok(Progress::Stopped);
            }
        };
        let start = text.len();
        template(ctx, machine, ready.tip, pending.source, &author, &mut text)?;
        message::comment_instructions(&mut text, start, &selected);
        selected.as_slice()
    } else {
        editor::comment(ctx)?
    };
    let Some(mut text) = prepare(ctx, text, edited, pending.draft)? else { return Ok(Progress::Stopped) };
    message::clean(&mut text, cleanup, prefix, edited);
    if edited && message::empty(&text, cleanup) {
        eprintln!("Aborting commit due to empty commit message.");
        return Ok(Progress::Stopped);
    }
    let committer = ctx.repo.config.committer()?;
    // An unborn branch gets a commit without a parent.
    let born = (!ready.tip.is_null()).then_some(ready.tip);
    let mut body = encode(tree, born.as_slice(), &author, &committer, &text);
    if let Some(key) = machine.opts.signing.as_deref()
        && !signed::<H>(ctx, &mut body, key, edited)?
    {
        return Ok(Progress::Stopped);
    }
    let id = machine.objects.write(ObjectKind::Commit, &body)?;
    let title = message::reflog_title(&text);
    let log = [machine.action.command().as_bytes(), b": ", title].concat();
    let head = RefName::new(b"HEAD")?;
    let edit = Edit {
        name: head,
        expected: born.map_or(Expected::Missing, Expected::Id),
        change: Change::Set(id),
        follow: Follow::Dereference,
        message: &log,
    };
    let verify = || pending.check(ctx, machine, ready.tip, true);
    verify()?;
    refs::publish_as_in(ctx, machine.objects, machine.refs, &[edit], &committer, verify)?;
    let warn = |_: &Error| eprintln!("warning: HEAD was updated to {id} (previously {}); do not retry", ready.tip);
    let checkout = pending.checkout;
    pending.check(ctx, machine, id, true).inspect_err(warn)?;
    // Edited picks go through the ordinary commit path in Git. Its
    // post-commit runs after cleanup, unlike the sequencer's fast path.
    if edited {
        if machine.action == Action::Pick {
            pending.clear(ctx, machine, id).inspect_err(warn)?;
        }
        state::finish_resolution_checked(
            ctx,
            machine.refs,
            || pending.check(ctx, machine, id, false),
            || pending.check_heads(machine, id, false),
        )
        .inspect_err(warn)?;
        if machine.rerere {
            crate::rerere::record::<H>(ctx)?;
        }
    }
    ctx.hook(Hook::PostCommit)?;
    machine.check_head(checkout, id).inspect_err(warn)?;
    let show_author = if edited && machine.action == Action::Revert { b"".as_slice() } else { &author };
    let mut subject = Vec::new();
    crate::pretty::commit_subject(&text, &mut subject);
    Summary { old: born.map(|_| ready.tree), tree, id, author: show_author, title: &subject }.show(
        ctx,
        machine.objects,
        checkout,
        &committer,
        machine.minimum,
    )?;
    if !edited {
        pending.clear(ctx, machine, id).inspect_err(warn)?;
        state::remove_merge_message(ctx, || pending.check(ctx, machine, id, false)).inspect_err(warn)?;
    }
    Ok(Progress::Advanced(Ready { tip: id, tree }))
}

pub(super) fn empty<H: HashKind>(
    ctx: &mut Context<'_>,
    machine: &Replay<'_, H>,
    pending: &Pending<'_, H>,
) -> Result<()> {
    let _candidate = crate::commit::prepare(ctx, machine.objects, false)?;
    crate::effects::message::Message::replay_checked(ctx, &pending.text, pending.draft)?;
    let branch = machine.refs.resolve(RefName::new(b"HEAD")?)?.name;
    // A clean, redundant revert has no REVERT_HEAD, unlike a resolved conflict.
    let active = (machine.action == Action::Pick).then_some(machine.action);
    empty_status(ctx, machine.objects, &branch, active, pending.source, machine.minimum)
}

pub(super) fn empty_status<H: HashKind>(
    ctx: &mut Context<'_>,
    objects: &fori_odb::ObjectStore<H>,
    branch: &[u8],
    active: Option<Action>,
    id: Id<H>,
    minimum: usize,
) -> Result<()> {
    if let Some(name) = branch.strip_prefix(b"refs/heads/") {
        ctx.line(&[b"On branch ".as_slice(), name].concat())?;
    } else {
        ctx.line(b"HEAD detached")?;
    }
    if let Some(action) = active {
        let hex = id.hex();
        let short = revision::abbreviated(objects, id, &hex, minimum)?;
        let verb = if action == Action::Pick { "cherry-picking" } else { "reverting" };
        let cmd = action.command();
        ctx.line(&[format!("You are currently {verb} commit ").as_bytes(), short, b"."].concat())?;
        ctx.line(format!("  (all conflicts fixed: run \"git {cmd} --continue\")\n  (use \"git {cmd} --skip\" to skip this patch)\n  (use \"git {cmd} --abort\" to cancel the {cmd} operation)\n").as_bytes())?;
    }
    if active == Some(Action::Pick) {
        eprintln!(
            "The previous cherry-pick is now empty, possibly due to conflict resolution.\nIf you wish to commit it anyway, use:\n\n    git commit --allow-empty\n\nOtherwise, please use 'git cherry-pick --skip'"
        );
    }
    let base = crate::stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let scan = fori_work::scan(&ctx.repo, &base.index, fori_work::Untracked::Normal)?;
    let mut changed = Vec::new();
    crate::status::refresh_after(
        ctx,
        &base,
        objects,
        &scan,
        None,
        |slot, status, _, _| changed.push((slot, status)),
        || Ok(()),
    )?;
    let dirty = !changed.is_empty();
    let untracked = scan.untracked.iter().next().is_some();
    let mut line = Vec::new();
    if dirty {
        ctx.line(b"Changes not staged for commit:\n  (use \"git add <file>...\" to update what will be committed)\n  (use \"git restore <file>...\" to discard changes in working directory)")?;
        for (slot, status) in changed {
            line.clear();
            line.extend_from_slice(if status == b'D' { b"\tdeleted:    " } else { b"\tmodified:   " });
            fori_diff::quote_path(&mut line, base.index.entry(slot)?.path, true);
            ctx.line(&line)?;
        }
        ctx.line(b"")?;
    }
    if untracked {
        ctx.line(b"Untracked files:\n  (use \"git add <file>...\" to include in what will be committed)")?;
        for name in scan.untracked.iter() {
            line.clear();
            line.push(b'\t');
            fori_diff::quote_path(&mut line, name, true);
            ctx.line(&line)?;
        }
        ctx.line(b"")?;
    }
    ctx.line(if dirty {
        b"no changes added to commit (use \"git add\" and/or \"git commit -a\")"
    } else if untracked {
        b"nothing added to commit but untracked files present (use \"git add\" to track)"
    } else {
        b"nothing to commit, working tree clean"
    })
}

/// Invalid signature settings are fatal, but a failed signer only stops at this pick.
/// Git commits edited picks and merges in a child process, so there either one stops.
pub(super) fn signed<H: HashKind>(ctx: &Context<'_>, body: &mut Vec<u8>, key: &[u8], child: bool) -> Result<bool> {
    if !child {
        crate::signature::check_verification(ctx)?;
    }
    if let Err(error) = sign::<H>(ctx, body, key) {
        eprintln!("error: {error}\nerror: failed to write commit object");
        return Ok(false);
    }
    Ok(true)
}

pub(crate) fn sign<H: HashKind>(ctx: &Context<'_>, body: &mut Vec<u8>, key: &[u8]) -> Result<()> {
    crate::signature::check_verification(ctx)?;
    let signature = crate::signature::sign(ctx, body, Some(key))?;
    crate::commit::insert_signature(body, &signature, H::FORMAT)
}

pub(super) fn write<H: HashKind>(
    ctx: &Context<'_>,
    objects: &fori_odb::ObjectStore<H>,
    tree: Id<H>,
    parents: &[Id<H>],
    author: &[u8],
    text: &[u8],
    signing: Option<&[u8]>,
) -> Result<Id<H>> {
    let committer = ctx.repo.config.committer()?;
    let mut body = encode(tree, parents, author, &committer, text);
    if let Some(key) = signing {
        sign::<H>(ctx, &mut body, key)?;
    }
    objects.write(ObjectKind::Commit, &body)
}

pub(super) use fori_history::encode_commit as encode;

pub(super) fn summary_options(ctx: &Context<'_>) -> Result<(bool, usize)> {
    let config = &ctx.repo.config;
    Ok((
        config.boolean("core.quotepath", true)?,
        usize::try_from(config.integer("diff.renamelimit", 1000)?).unwrap_or(1000),
    ))
}

pub(super) fn summary<H: HashKind>(
    ctx: &mut Context<'_>,
    objects: &fori_odb::ObjectStore<H>,
    old: Option<Id<H>>,
    tree: Id<H>,
    id: Id<H>,
    author: &[u8],
    title: &[u8],
) -> Result<()> {
    let committer = ctx.repo.config.committer()?;
    let branch = revision::head::<H>(&ctx.repo.layout)?.name;
    let minimum = revision::minimum(&ctx.repo.config, objects)?;
    Summary { old, tree, id, author, title }.show(ctx, objects, &branch, &committer, minimum)
}

struct Summary<'a, H: HashKind> {
    old: Option<Id<H>>,
    tree: Id<H>,
    id: Id<H>,
    author: &'a [u8],
    title: &'a [u8],
}

impl<H: HashKind> Summary<'_, H> {
    fn show(
        self,
        ctx: &mut Context<'_>,
        objects: &fori_odb::ObjectStore<H>,
        branch: &[u8],
        committer: &[u8],
        minimum: usize,
    ) -> Result<()> {
        let Self { old, tree, id, author, title } = self;
        let hex = id.hex();
        let short = revision::abbreviated(objects, id, &hex, minimum)?;
        let mut summary = Vec::new();
        if let Some(end) = author.iter().rposition(|b| *b == b'>') {
            let (who, date) = author.split_at(end.saturating_add(1));
            if !committer.starts_with(who) {
                summary.extend_from_slice(b"\n Author: ");
                summary.extend_from_slice(who);
            }
            if !date.is_empty() {
                summary.extend_from_slice(b"\n Date: ");
                crate::for_each_ref::object::date_value(date.trim_ascii(), b"default", &mut summary)?;
            }
        }
        let title = [title, summary.as_slice()].concat();
        let (quote, limit) = summary_options(ctx)?;
        crate::commit::summary::print_configured(
            ctx.out,
            (objects, &mut Default::default()),
            (branch, false, quote, limit),
            short,
            &title,
            old,
            tree,
        )
    }
}
