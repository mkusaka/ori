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

pub(super) struct Resume<H: HashKind> {
    pub onto: Id<H>,
    pub completed: usize,
    pub skip: bool,
    pub rewritten: Vec<u8>,
    pub resolved: Option<Id<H>>,
}

pub(super) fn run<H: HashKind>(ctx: &mut Context<'_>, command: &[u8]) -> Result<ExitStatus> {
    let dir = ctx.repo.layout.git_dir.join("rebase-merge");
    if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Err(Error::invalid("no rebase in progress"));
    }
    let required = |name| read(&dir, name)?.ok_or_else(|| Error::corrupt(format!("missing rebase {name}")));
    if command == b"--show-current-patch" {
        return crate::log::show(ctx, &["REBASE_HEAD".into()]);
    }
    for name in ["autostash", "refs-to-delete", "update-refs"] {
        if read(&dir, name)?.is_some() {
            return Err(Error::unsupported("rebase auxiliary state"));
        }
    }
    let remove = || fs::remove_dir_all(&dir).map_err(|e| Error::io("remove", &dir, e));
    if command == b"--quit" {
        remove()?;
        return Ok(ExitStatus::Success);
    }
    let name = required("head-name")?;
    let branch = name.trim_ascii_end();
    if !branch.starts_with(b"refs/heads/") {
        return Err(Error::unsupported("detached rebase"));
    }
    let target = RefName::new(branch)?;
    let original = Id::<H>::parse(required("orig-head")?.trim_ascii_end())?;
    let onto = Id::<H>::parse(required("onto")?.trim_ascii_end())?;
    let refs = refs::store::<H>(ctx)?;
    let objects = ctx.objects::<H>()?;
    let head = refs.resolve(RefName::new(b"HEAD")?)?;
    if head.name != b"HEAD" || refs.resolve(target)?.id != Some(original) {
        return Err(Error::invalid("branch changed during rebase"));
    }
    let tip = head.id.ok_or_else(|| Error::invalid("missing HEAD"))?;
    let tree = revision::tree(&objects, tip, &mut Vec::new())?;
    let snapshot = stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    merge::preflight::index(ctx, &snapshot.index)?;
    if command == b"--abort" {
        let old = revision::tree(&objects, original, &mut Vec::new())?;
        merge::preflight::target(ctx, &objects, tree, old, None)?;
        if !switch::transition(ctx, &objects, Some(tree), old, switch::Operation::Discard, true)? {
            return Ok(ExitStatus::Failure);
        }
        let log = [b"rebase (abort): returning to ".as_slice(), branch].concat();
        update(ctx, &*refs, branch, Expected::Any, Change::Set(original), &log)?;
        update(ctx, &*refs, b"HEAD", Expected::Any, Change::Symbolic(target), &log)?;
        switch::clear_state(ctx, &*refs, &ctx.repo.config.committer()?)?;
        state::operation_head(ctx, &*refs, b"REBASE_HEAD", None)?;
        state::finish_merge(ctx, &*refs)?;
        remove()?;
        return Ok(ExitStatus::Success);
    }
    for name in [
        "amend",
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
    let request = Request {
        action: b"rebase",
        quiet: read(&dir, "quiet")?.is_some(),
        reapply: true,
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
    let mut chain = prepare(ctx, &machine, &request, Ready { tip, tree: base }, pending, &ids, &snapshot.index)?;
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
        super::Original { before: Ready { tip: original, tree: base }, branch },
        journal,
        Some(Resume { onto, completed, skip, rewritten, resolved }),
    )
}
