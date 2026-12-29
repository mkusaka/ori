//! Recover the final am resolution and an independently applicable tail.
//! Rebase mail identifies the original commit in its envelope, unlike am.
use super::{Action, Hook, Options, Ready, Replay, message, plan, rewrite, update};
use crate::{Context, ExitStatus, effects::sequence as state, merge, revision, sequence::resume::read, switch};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_history::Commit;
use fori_odb::ObjectStore;
use fori_refs::{Change, Expected, RefName, RefStore};
use std::path::Path;

mod conflict;
mod start;
pub(super) use start::Series;

pub(super) struct Session<'a, H: HashKind> {
    pub dir: &'a Path,
    pub branch: &'a [u8],
    pub original: Id<H>,
    pub onto: Id<H>,
    pub before: Ready<H>,
}
impl<H: HashKind> Session<'_, H> {
    pub(super) fn resume(
        self,
        ctx: &mut Context<'_>,
        objects: &ObjectStore<H>,
        refs: &dyn RefStore<H>,
        index: &fori_index::Image<H>,
        skip: bool,
    ) -> Result<ExitStatus> {
        let Self { dir, branch, original, onto, before } = self;
        let required = |key: &str| read(dir, key)?.ok_or_else(|| Error::corrupt(format!("missing apply state {key}")));
        let next = revision::number(required("next")?.trim_ascii())?;
        let last = revision::number(required("last")?.trim_ascii())?;
        if next == 0 || next > last || last > 9999 {
            return Err(Error::unsupported("apply mail numbering"));
        }
        let saved = saved::<H>(ctx, dir)?;
        let patch = crate::am::decode_options(&required("apply-opt")?)?;
        crate::apply::validate_mail_options(ctx, &patch)?;
        if ctx.repo.config.boolean("commit.gpgsign", false)? {
            return Err(Error::unsupported("apply rebase options"));
        }
        let hooks = fori_repo::Hooks::new(&ctx.repo)?;
        for hook in ["applypatch-msg", "pre-applypatch", "post-applypatch"] {
            if hooks.find(hook).is_some() || hooks.configured(hook)?.next().is_some() {
                return Err(Error::unsupported("apply rebase hooks"));
            }
        }
        let source = Id::<H>::parse(required("original-commit")?.trim_ascii())?;
        if refs.resolve(RefName::new(b"REBASE_HEAD")?)?.id != Some(source)
            || Id::<H>::parse(required("abort-safety")?.trim_ascii())? != before.tip
        {
            return Err(Error::invalid("apply rebase head changed"));
        }
        let quiet = required("quiet")?.trim_ascii() == b"t";
        let rerere_auto = read(dir, "rerere-autoupdate")?.map(|v| v.trim_ascii() == b"t");
        if rerere_auto == Some(true) {
            crate::working::check_write_config(ctx)?;
        }
        let mut rewritten = read(dir, "rewritten")?.unwrap_or_default();
        let minimum = revision::minimum(&ctx.repo.config, objects)?;
        let action = super::reflog_action();
        let mut raw = Vec::new();
        objects.read(&source, &mut raw)?;
        let commit = Commit::<H>::parse(&raw)?;
        let author =
            commit.headers().find_map(|h| h.value(b"author")).ok_or_else(|| Error::corrupt("missing rebase author"))?;
        let text = required("final-commit")?;
        let (base, mut pending) =
            if skip { (before.tree, Default::default()) } else { plan::preview_index(ctx, objects, index)? };
        if !skip && base == before.tree {
            return Err(Error::invalid("No changes - did you forget to use 'git add'?"));
        }
        let machine = Replay {
            objects,
            refs,
            action: Action::Pick,
            opts: Options {
                mail: true,
                patch,
                rerere_auto,
                signoff: read(dir, "sign")?.as_deref() == Some(b"t\n"),
                ..Default::default()
            },
            minimum,
            strategy: merge::settings(&ctx.repo.config)?,
            rerere: crate::rerere::enabled(ctx)?,
        };
        let attrs = fori_index::Image::empty();
        let mut integrate = merge::replay_trees(&ctx.repo, objects, &attrs, base)?;
        let mut tail = Vec::new();
        let mut tree = base;
        for number in next.saturating_add(1)..=last {
            let mail = required(&format!("{number:04}"))?;
            let name = mail
                .strip_prefix(b"From ")
                .and_then(|s| s.split(|b| *b == b' ').next())
                .ok_or_else(|| Error::corrupt("invalid rebase envelope"))?;
            let id = Id::<H>::parse(name)?;
            let step = plan::prepare(ctx, &machine, tree, id, &mut pending, &mut integrate)?;
            if !step.merged.plan.clean() {
                let active = start::Mail::prepare(ctx, &machine, (id, mail), &step, quiet, &mut Vec::new())?;
                tail.push((number, id, step, Some(active)));
                break;
            }
            if step.merged.root == tree {
                return Err(Error::unsupported("apply tail requires three-way resolution"));
            }
            tree = step.merged.root;
            tail.push((number, id, step, None));
        }
        drop(integrate);
        let mut tip = before.tip;
        if skip {
            crate::rerere::run(ctx, &["clear".into()])?;
            if !switch::transition(
                ctx,
                objects,
                None,
                before.tree,
                (switch::Operation::DiscardTracked, switch::Ignored::Overwrite),
                true,
            )? {
                return Err(Error::invalid("could not discard worktree changes"));
            }
            // The outer reset and the am child each clear branch state.
            for _ in 0..2 {
                switch::clear_state(ctx, refs, &ctx.repo.config.reflog_ident()?)?;
            }
        } else {
            if !quiet {
                ctx.line(&[b"Applying: ".as_slice(), message::subject(&text)].concat())?;
            }
            let candidate = crate::commit::prepare(ctx, objects, false)?;
            if candidate.tree != base {
                return Err(Error::invalid("index changed during rebase"));
            }
            if machine.rerere {
                crate::rerere::record::<H>(ctx)?;
            }
            tip = publish(ctx, &machine, &action, tip, base, author, &text)?;
        }
        rewrite(&mut rewritten, source, tip);
        state::operation_head(ctx, refs, b"REBASE_HEAD", None)?;
        let mut visible = base;
        for (number, id, step, active) in tail {
            let mut bytes = Vec::new();
            if objects.read(&id, &mut bytes)? != ObjectKind::Commit {
                return Err(Error::corrupt("invalid rebase source"));
            }
            let original = Commit::<H>::parse(&bytes)?;
            let author = original
                .headers()
                .find_map(|h| h.value(b"author"))
                .ok_or_else(|| Error::corrupt("missing mail author"))?;
            for (file, value) in [("next", number.to_string()), ("abort-safety", tip.to_string())] {
                state::state(ctx, &format!("rebase-apply/{file}"), format!("{value}\n").as_bytes())?;
            }
            state::state(ctx, "rebase-apply/rewritten", &rewritten)?;
            if let Some(active) = &active {
                active.stage(ctx, &machine, id, &step.text)?;
            } else {
                state::Apply::save(ctx, "original-commit", format!("{id}\n").as_bytes())?;
                state::operation_head(ctx, refs, b"REBASE_HEAD", Some(id))?;
            }
            if !quiet {
                ctx.line(&[b"Applying: ".as_slice(), message::subject(original.message())].concat())?;
            }
            step.install(objects, &pending)?;
            if active.is_some() {
                return conflict::stop(ctx, &machine, visible, &step, number);
            }
            if !switch::transition(
                ctx,
                objects,
                Some(visible),
                step.merged.root,
                (switch::Operation::ApplyPatch, switch::Ignored::Preserve),
                true,
            )? {
                return Ok(ExitStatus::Failure);
            }
            conflict::clean(ctx, &machine, &step, quiet)?;
            visible = step.merged.root;
            tip = publish(ctx, &machine, &action, tip, visible, author, &step.text)?;
            rewrite(&mut rewritten, id, tip);
            state::operation_head(ctx, refs, b"REBASE_HEAD", None)?;
        }
        state::state(ctx, "rebase-apply/rewritten", &rewritten)?;
        let _ = ctx.hook(Hook::Rebased(&rewritten));
        super::finish_branch(ctx, refs, &action, branch, original, onto, tip)?;
        state::operation_head(ctx, refs, b"REBASE_HEAD", None)?;
        // finish_rebase deletes the ref, not am's MERGE_LABELS file.
        state::operation_head(ctx, refs, b"AUTO_MERGE", None)?;
        if let Some(saved) = saved {
            saved.apply_detached(ctx)?;
        }
        state::retire_rebase(dir)?;
        Ok(ExitStatus::Success)
    }
}
fn saved<H: HashKind>(ctx: &Context<'_>, dir: &Path) -> Result<Option<crate::pull::autostash::Saved<H>>> {
    read(dir, "autostash")?
        .map(|raw| crate::pull::autostash::Saved::resume(ctx, Id::parse(raw.trim_ascii_end())?))
        .transpose()
}

pub(super) fn finish<H: HashKind>(ctx: &Context<'_>, dir: &Path) -> Result<()> {
    if let Some(saved) = saved::<H>(ctx, dir)? {
        saved.apply_detached(ctx)?;
    }
    state::retire_rebase(dir)
}

fn publish<H: HashKind>(
    ctx: &Context<'_>,
    machine: &Replay<'_, H>,
    action: &[u8],
    parent: Id<H>,
    tree: Id<H>,
    author: &[u8],
    text: &[u8],
) -> Result<Id<H>> {
    let id = super::write_commit(ctx, machine, tree, &[parent], author, text)?;
    let log = [action, b" (pick): ", message::subject(text)].concat();
    update(ctx, machine.refs, b"HEAD", Expected::Id(parent), Change::Set(id), &log)?;
    Ok(id)
}
