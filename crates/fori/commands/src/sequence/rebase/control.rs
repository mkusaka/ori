use super::{Action, Journal, Options, Ready, Replay, Request, prepare, update};
use crate::{
    Context, ExitStatus,
    effects::{refs, sequence as state},
    merge, revision,
    sequence::resume::read,
    stage, switch,
};
use fori_core::{Error, HashKind, Id, Result};
use fori_refs::{Change, Expected, RefName};
use std::fs;

// Unlike a conflict, a stop on a newly empty patch retains CHERRY_PICK_HEAD.
// Delete it before the reset cleanup, even when the next command is another pick.
pub(super) fn clear_pick<H: HashKind>(ctx: &Context<'_>, refs: &dyn fori_refs::RefStore<H>) -> Result<()> {
    if refs.resolve(RefName::new(b"CHERRY_PICK_HEAD")?)?.id.is_some() {
        state::operation_head(ctx, refs, b"CHERRY_PICK_HEAD", None)?;
    }
    switch::clear_state(ctx, refs, &ctx.repo.config.committer()?)
}

pub(super) struct Resume<H: HashKind> {
    pub onto: Id<H>,
    pub completed: usize,
    pub skip: bool,
    pub rewritten: Vec<u8>,
    pub resolved: Option<Id<H>>,
}

pub(super) fn autostash<H: HashKind>(ctx: &Context<'_>) -> Result<Option<Id<H>>> {
    read(&ctx.repo.layout.git_dir.join("rebase-merge"), "autostash")?.map(|v| Id::parse(v.trim_ascii_end())).transpose()
}
pub(super) fn run<H: HashKind>(ctx: &mut Context<'_>, command: &[u8]) -> Result<ExitStatus> {
    let mut dir = ctx.repo.layout.git_dir.join("rebase-merge");
    let apply = !dir.symlink_metadata().is_ok_and(|m| m.is_dir());
    if apply {
        dir = ctx.repo.layout.git_dir.join("rebase-apply");
        if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) || read(&dir, "rebasing")?.is_none() {
            return Err(Error::invalid("no rebase in progress"));
        }
        // Abort and quit use only the backend-independent basic state.
        // Never treat an ordinary am session as a rebase.
        if !matches!(command, b"--abort" | b"--quit" | b"--skip" | b"--continue") {
            return Err(Error::unsupported("apply backend rebase recovery"));
        }
    }
    let required = |name| read(&dir, name)?.ok_or_else(|| Error::corrupt(format!("missing rebase {name}")));
    if command == b"--edit-todo" {
        return super::edit::ongoing::<H>(ctx, &required("git-rebase-todo")?);
    }
    if command == b"--show-current-patch" {
        return crate::log::show(ctx, &["REBASE_HEAD".into()]);
    }
    let saved = read(&dir, "autostash")?.map(|v| Id::<H>::parse(v.trim_ascii_end())).transpose()?;
    if saved.is_some() {
        crate::pull::autostash::check(ctx)?;
    }
    let refs = refs::store::<H>(ctx)?;
    let labels = if apply {
        super::topology::Labels::new()
    } else {
        super::topology::Labels::load(&*refs, read(&dir, "refs-to-delete")?.unwrap_or_default())?
    };
    let remove = || fs::remove_dir_all(&dir).map_err(|e| Error::io("remove", &dir, e));
    if command == b"--quit" {
        if let Some(id) = saved {
            crate::pull::autostash::Saved::resume(ctx, id)?;
            crate::stash::save(ctx, &*refs::store::<H>(ctx)?, id, b"autostash")?;
            eprintln!(
                "Autostash exists; creating a new stash entry.\nYour changes are safe in the stash.\nYou can run \"git stash pop\" or \"git stash drop\" at any time."
            );
        }
        labels.finish(ctx, &*refs)?;
        remove()?;
        return Ok(ExitStatus::Success);
    }
    let name = required("head-name")?;
    let branch = name.trim_ascii_end();
    let target = if branch == b"detached HEAD" {
        None
    } else if branch.starts_with(b"refs/heads/") {
        Some(RefName::new(branch)?)
    } else {
        return Err(Error::invalid("invalid rebase head-name"));
    };
    let original = Id::<H>::parse(required("orig-head")?.trim_ascii_end())?;
    let onto = Id::<H>::parse(required("onto")?.trim_ascii_end())?;
    let objects = ctx.objects::<H>()?;
    let head = refs.resolve(RefName::new(b"HEAD")?)?;
    // A user can check out a temporary branch while stopped (for
    // example, during bisect). Abort reattaches the original branch;
    // it must not move the temporary branch or discard a moved tip.
    let reattach = command == b"--abort" && target.is_some() && head.name.starts_with(b"refs/heads/");
    if (head.name != b"HEAD" && !reattach)
        || (if let Some(target) = target { refs.resolve(target)?.id != Some(original) } else { false })
    {
        return Err(Error::invalid("branch changed during rebase"));
    }
    let tip = head.id.ok_or_else(|| Error::invalid("missing HEAD"))?;
    let tree = revision::tree(&objects, tip, &mut Vec::new())?;
    let snapshot = stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    merge::preflight::index(ctx, &snapshot.index)?;
    if command == b"--abort" {
        let old = revision::tree(&objects, original, &mut Vec::new())?;
        merge::preflight::target(ctx, &objects, tree, old, None)?;
        let restore = saved.map(|id| merge::restore::Restore::plan(ctx, &objects, id, old)).transpose()?;
        if !switch::transition(
            ctx,
            &objects,
            Some(tree),
            old,
            (switch::Operation::Discard, switch::Ignored::Overwrite),
            true,
        )? {
            return Ok(ExitStatus::Failure);
        }
        let hex = original.hex();
        let dest = if target.is_some() { branch } else { hex.as_bytes() };
        let log = [b"rebase (abort): returning to ".as_slice(), dest].concat();
        if let Some(target) = target {
            update(ctx, &*refs, branch, Expected::Id(original), Change::Set(original), &log)?;
            update(ctx, &*refs, b"HEAD", Expected::Any, Change::Symbolic(target), &log)?;
        } else {
            update(ctx, &*refs, b"HEAD", Expected::Id(tip), Change::Set(original), &log)?;
        }
        clear_pick(ctx, &*refs)?;
        state::operation_head(ctx, &*refs, b"REBASE_HEAD", None)?;
        state::finish_merge(ctx, &*refs)?;
        if let Some(restore) = restore {
            restore.apply(ctx, &objects, &*refs)?;
        }
        labels.finish(ctx, &*refs)?;
        remove()?;
        return Ok(ExitStatus::Success);
    }
    if apply {
        let session = super::apply::Session { dir: &dir, branch, original, onto, before: Ready { tip, tree } };
        return session.resume(ctx, &objects, &*refs, &snapshot.index, command == b"--skip");
    }
    let amend = read(&dir, "amend")?.map(|v| Id::<H>::parse(v.trim_ascii_end())).transpose()?;
    for name in [
        "message-squash",
        "message-fixup",
        "strategy",
        "strategy_opts",
        "gpg_sign_opt",
        "signoff",
        "cdate_is_adate",
        "ignore_date",
        "allow_rerere_autoupdate",
    ] {
        if read(&dir, name)?.is_some() {
            return Err(Error::unsupported("saved rebase option"));
        }
    }
    let (journal, ids, completed) = Journal::resume::<H>(required("done")?, &required("git-rebase-todo")?)?;
    let updates = super::updates::Updates::prepare(ctx, &*refs, &journal, read(&dir, "update-refs")?.as_deref())?;
    let request = Request {
        action: b"rebase",
        commit_hook: super::has_hook(ctx, "post-commit")?,
        quiet: read(&dir, "quiet")?.is_some(),
        reapply: true,
        redundant: if read(&dir, "keep_redundant_commits")?.is_some() {
            super::Redundant::Keep
        } else if read(&dir, "drop_redundant_commits")?.is_some() {
            super::Redundant::Drop
        } else {
            super::Redundant::Stop
        },
        force: true,
        ..Default::default()
    };
    let machine = Replay {
        objects: &objects,
        refs: &*refs,
        action: Action::Pick,
        opts: Options::default(),
        minimum: revision::minimum(&ctx.repo.config, &objects)?,
        strategy: merge::settings(&ctx.repo.config)?,
        rerere: crate::rerere::enabled(ctx)?,
    };
    let skip = command == b"--skip";
    let rewritten = read(&dir, "rewritten-list")?.unwrap_or_default();
    let resolved =
        if skip { None } else { read(&dir, "stopped-sha")?.map(|s| Id::<H>::parse(s.trim_ascii_end())).transpose()? };
    let (base, pending) = if skip {
        (tree, Default::default())
    } else {
        crate::sequence::plan::preview_index(ctx, &objects, &snapshot.index)?
    };
    if !skip
        && tree != base
        && ids.first().is_some_and(|s| !matches!(s.mode, super::fold::Mode::Pick | super::fold::Mode::Merge))
    {
        return Err(Error::unsupported("fixup of unresolved commit"));
    }
    if !skip && tree != base && amend.is_some() {
        return Err(Error::unsupported("staged amendment"));
    }
    // The real HEAD can also name the fork point. Keep the pending
    // resolution distinct so that reparenting doesn't rewrite that label.
    let placeholder =
        if !skip && tree != base && ids.iter().any(|s| s.mode == super::fold::Mode::Merge) { Id::null() } else { tip };
    let mut chain =
        prepare(ctx, &machine, &request, Ready { tip: placeholder, tree: base }, pending, (&ids, &journal), base)?;
    merge::preflight::target(ctx, &objects, base, chain.end.tree, Some(&chain.pending))?;
    if !skip && tree != base {
        let resolution = super::continue_pick::Resolution::prepare(
            ctx,
            &machine,
            Ready { tip, tree: base },
            branch,
            onto,
            &journal,
            completed,
        )?;
        let Some(new_tip) = resolution.commit(ctx, &machine, Ready { tip, tree })? else {
            return Ok(ExitStatus::Failure);
        };
        chain.reparent(new_tip)?;
    }
    chain.publish(
        ctx,
        &machine,
        &request,
        super::Original { original, checkout: Ready { tip, tree: base }, branch, updates, labels },
        journal,
        Some(Resume { onto, completed, skip, rewritten, resolved }),
    )
}
