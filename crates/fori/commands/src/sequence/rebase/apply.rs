//! Recover the current am resolution and preflight the remaining mail.
//! Rebase mail identifies the original commit in its envelope, unlike am.
use super::{Action, Hook, Options, Ready, Replay, message, plan, rewrite, update};
use crate::{Context, ExitStatus, effects::sequence as state, merge, revision, sequence::resume::read, switch};
use fori_core::{Error, HashKind, Id, Result};
use fori_history::Commit;
use fori_odb::ObjectStore;
use fori_refs::{Change, Expected, RefName, RefStore};
use state::Apply;
use std::path::Path;

mod conflict;
mod interrupted;
mod journal;
mod partial;
mod start;
pub(super) use journal::Journal;
pub(super) use partial::skip_partial;
pub(super) use start::Series;

pub(super) struct Session<'a, H: HashKind> {
    pub dir: &'a Path,
    pub branch: &'a [u8],
    pub original: Id<H>,
    pub onto: Id<H>,
    pub before: Ready<H>,
    pub saved: Option<super::Receipt<H>>,
    pub am_only: bool,
}

pub(super) fn envelope<H: HashKind>(mail: &[u8]) -> Result<Id<H>> {
    let name = mail
        .strip_prefix(b"From ")
        .and_then(|s| s.split(|b| *b == b' ').next())
        .ok_or_else(|| Error::corrupt("invalid rebase envelope"))?;
    Id::parse(name)
}

// Git hands only a positive option to am, which otherwise falls back to the configuration.
pub(super) fn signing(ctx: &Context<'_>, option: Option<Vec<u8>>) -> Result<Option<Vec<u8>>> {
    Ok(match option {
        None => ctx.repo.config.boolean("commit.gpgsign", false)?.then(Vec::new),
        key => key,
    })
}

pub(super) fn active_mail<H: HashKind>(refs: &dyn RefStore<H>) -> Result<Option<Id<H>>> {
    match refs.read(RefName::new(b"REBASE_HEAD")?)? {
        Some(fori_refs::Target::Direct(id, _)) => Ok(Some(id)),
        None => Ok(None),
        _ => Err(Error::invalid("apply rebase head changed")),
    }
}

// Like am_next, retire the old draft and publish the safety tip before advancing the counter.
fn advance<H: HashKind>(
    journal: &mut Journal<'_>,
    ctx: &Context<'_>,
    machine: &Replay<'_, H>,
    number: usize,
    tip: Id<H>,
    active: Option<Id<H>>,
    mapping: Option<(Id<H>, &mut Vec<u8>)>,
) -> Result<()> {
    super::check_checkout(machine.refs, b"HEAD", tip)?;
    journal.current(number)?;
    if active_mail(machine.refs)? != active {
        return Err(Error::invalid("apply rebase head changed"));
    }
    if let Some((source, rewritten)) = mapping {
        rewrite(rewritten, source, tip);
        journal.save(ctx, "rewritten", rewritten)?;
    }
    for name in ["author-script", "final-commit", "original-commit"] {
        journal.discard(ctx, name)?;
    }
    let expected = active.map_or(Expected::Missing, Expected::Direct);
    update(ctx, machine.refs, b"REBASE_HEAD", expected, Change::Delete, b"")?;
    super::check_checkout(machine.refs, b"HEAD", tip)?;
    journal.current(number)?;
    if active_mail(machine.refs)?.is_some() {
        return Err(Error::invalid("REBASE_HEAD appeared during rebase"));
    }
    journal.save(ctx, "abort-safety", format!("{tip}\n").as_bytes())?;
    journal.save(ctx, "next", format!("{}\n", number.saturating_add(1)).as_bytes())
}

fn unmapped<H: HashKind>(rewritten: &[u8], source: Id<H>) -> bool {
    rewritten.split_inclusive(|&b| b == b'\n').all(|row| {
        let Some(line) = row.strip_suffix(b"\n") else { return false };
        let mut ids = line.splitn(2, |&b| b == b' ');
        ids.next().and_then(Id::<H>::from_hex).is_some_and(|old| old != source)
            && ids.next().and_then(Id::<H>::from_hex).is_some()
    })
}

fn pick_log(action: &[u8], text: &[u8]) -> Vec<u8> {
    [action, b" (pick): ", message::subject(text)].concat()
}

impl<H: HashKind> Session<'_, H> {
    // HEAD can land before the rewritten mapping. Only an explicit skip may
    // finish that pick, and only with both the draft and the actual transition.
    fn published(
        &self,
        objects: &ObjectStore<H>,
        refs: &dyn RefStore<H>,
        parent: Id<H>,
        author: &[u8],
        text: &[u8],
        action: &[u8],
    ) -> Result<bool> {
        let log = refs.reflog(RefName::new(b"HEAD")?)?;
        let Some(entry) = log.checked_entries().next_back().transpose()? else {
            return Ok(false);
        };
        let Ready { tip, tree } = self.before;
        if entry.old != parent || entry.new != tip || entry.message != pick_log(action, text) {
            return Ok(false);
        }
        let mut raw = Vec::new();
        objects.read(&tip, &mut raw)?;
        let commit = Commit::<H>::parse(&raw)?;
        let Some(committer) = commit.headers().find_map(|h| h.value(b"committer")) else {
            return Ok(false);
        };
        let mut unsigned = Vec::new();
        crate::verify_signature::split_commit(&commit, &raw, &mut unsigned, &mut Vec::new())?;
        Ok(super::identity(committer)?.0 == entry.committer
            && unsigned == super::record::encode(tree, &[parent], author, committer, text))
    }

    pub(super) fn resume(
        self,
        ctx: &mut Context<'_>,
        objects: &ObjectStore<H>,
        refs: &dyn RefStore<H>,
        snapshot: crate::stage::Snapshot<H>,
        mut journal: Journal<'_>,
        skip: bool,
    ) -> Result<ExitStatus> {
        let Self { dir, branch, original, onto, ref before, saved, am_only } = self;
        let required = |key: &str| read(dir, key)?.ok_or_else(|| Error::corrupt(format!("missing apply state {key}")));
        let (Some(next), Some(last)) = (read(dir, "next")?, read(dir, "last")?) else {
            eprintln!("error: incomplete rebase-apply counters; check 'git status' before restarting");
            return Ok(ExitStatus::Failure);
        };
        let initial_refs = || -> Result<bool> {
            Ok(matches!(refs.read(RefName::new(branch)?)?, Some(fori_refs::Target::Direct(id, _)) if id == original)
                && matches!(refs.read(RefName::new(b"ORIG_HEAD")?)?, Some(fori_refs::Target::Direct(id, _)) if id == original)
                && refs.read(RefName::new(b"REBASE_HEAD")?)?.is_none()
                && refs.read(RefName::new(b"AUTO_MERGE")?)?.is_none())
        };
        // Before the first mail there is nothing to discard. Match the clean index
        // refresh on refusal without treating a partial draft as a completed pick.
        if skip
            && !am_only
            && next == b"1\n"
            && before.tip == onto
            && saved.is_none()
            && journal.initial(&last)
            && branch.starts_with(b"refs/heads/")
            && initial_refs()?
            && required("apply-opt")?.is_empty()
            && required("abort-safety")? == format!("{onto}\n").as_bytes()
            && let Some(first) = read(dir, "0001")?
            && envelope::<H>(&first).is_ok()
        {
            journal.verify()?;
            if super::control::refresh_clean(ctx, refs, b"HEAD", onto, objects, snapshot)? {
                state::fresh_apply_mapping(ctx, || {
                    super::check_checkout(refs, b"HEAD", onto)?;
                    if !initial_refs()? {
                        return Err(Error::invalid("apply rebase state changed"));
                    }
                    journal.verify_mapping_lock()
                })?;
            }
            eprintln!("error: no current patch in rebase-apply; verify HEAD and the original branch");
            return Ok(ExitStatus::Failure);
        }
        let next = revision::number(next.trim_ascii()).unwrap_or_default();
        let last = revision::number(last.trim_ascii()).unwrap_or_default();
        let refuse = |snapshot| {
            if skip && !am_only && saved.is_none() && (1..=9999).contains(&last) {
                self.interrupted(ctx, objects, refs, snapshot, &journal, last)?;
            }
            Ok(ExitStatus::Failure)
        };
        if next == 0 || next > last || last > 9999 {
            eprintln!("error: no valid current patch in rebase-apply; verify HEAD and the original branch");
            return refuse(snapshot);
        }
        let restore = saved.map(|receipt| crate::pull::autostash::Saved::resume(ctx, receipt.id)).transpose()?;
        let patch = crate::am::decode_options(&required("apply-opt")?)?;
        crate::apply::validate_mail_options(ctx, &patch)?;
        // Git does not repeat the saved option when it skips.
        let option = if skip { None } else { super::control::saved_signing(dir)? };
        let signing = signing(ctx, option)?;
        let hooks = fori_repo::Hooks::new(&ctx.repo)?;
        for hook in ["applypatch-msg", "pre-applypatch", "post-applypatch"] {
            if hooks.find(hook).is_some() || hooks.configured(hook)?.next().is_some() {
                return Err(Error::unsupported("apply rebase hooks"));
            }
        }
        let Some(source) = read(dir, "original-commit")?.and_then(|s| Id::<H>::from_hex(s.trim_ascii())) else {
            eprintln!("error: cannot identify the current rebase-apply patch");
            return refuse(snapshot);
        };
        let active = active_mail(refs)?;
        let safety = Id::<H>::parse(required("abort-safety")?.trim_ascii())?;
        let moved = safety != before.tip;
        // am records original-commit before setting REBASE_HEAD. Only skip can use that partial draft.
        if active != Some(source) && (!skip || active.is_some())
            || moved && (!skip || active.is_none())
            || envelope(&required(&format!("{next:04}"))?)? != source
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
        let script = read(dir, "author-script")?;
        let parsed = script.as_deref().and_then(super::continue_pick::script_author);
        if parsed.is_none() && (!skip || script.is_some()) {
            eprintln!("error: missing or invalid rebase-apply author-script");
            return refuse(snapshot);
        }
        let author = parsed.as_deref().unwrap_or(author);
        let text = if skip && !moved { Vec::new() } else { required("final-commit")? };
        let index = &snapshot.index;
        if moved
            && (parsed.is_none()
                || !unmapped(&rewritten, source)
                || !self.published(objects, refs, safety, author, &text, &action)?
                || plan::preview_index(ctx, objects, index)?.0 != before.tree)
        {
            return Err(Error::invalid("apply rebase head changed"));
        }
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
                signing,
                ..Default::default()
            },
            minimum,
            strategy: merge::settings(&ctx.repo.config)?,
            rerere: crate::rerere::enabled(ctx)?,
        };
        let attrs = fori_index::Image::empty();
        let mut integrate = merge::replay_trees(&ctx.repo, objects, &attrs, base)?;
        let mut tail = Vec::new();
        let mut budget = crate::bounded::Budget::new(128 << 20);
        let mut buf = Vec::new();
        let mut tree = base;
        for number in next.saturating_add(1)..=last {
            let mail = required(&format!("{number:04}"))?;
            let id = envelope(&mail)?;
            let step = plan::prepare(ctx, &machine, tree, id, &mut pending, &mut integrate)?;
            // Even a clean tree merge can stop on a local checkout obstruction.
            let active = start::Mail::prepare(ctx, &machine, id, &step, quiet, &mut buf, &mut budget)?;
            let clean = step.merged.plan.clean();
            if clean && step.merged.root == tree {
                // An interrupted abort may have restored the entire original index, including later mail.
                if !skip && base == revision::tree(objects, original, &mut Vec::new())? {
                    return Err(Error::invalid("index matches the original branch; check for an interrupted abort"));
                }
                active.check_redundant(&machine, &step)?;
            }
            tree = step.merged.root;
            tail.push((number, id, step, active));
            if !clean {
                break;
            }
        }
        drop(integrate);
        let mut tip = before.tip;
        journal.current(next)?;
        if skip {
            let check_published = || {
                super::check_checkout(refs, b"HEAD", tip)?;
                journal.current(next)?;
                if active_mail(refs)? != Some(source) || envelope(&required(&format!("{next:04}"))?)? != source {
                    return Err(Error::invalid("apply rebase state changed"));
                }
                Ok(())
            };
            if moved {
                // Refresh the published tree and clear resolve-undo without resetting over late edits.
                let scan = fori_work::scan(&ctx.repo, index, fori_work::Untracked::No)?;
                let mut dirty = false;
                let ((), mut updates) = crate::status::refresh_after(
                    ctx,
                    &snapshot,
                    objects,
                    &scan,
                    None,
                    |_, _, _, _| dirty = true,
                    || Ok(()),
                )?;
                if dirty {
                    return Err(Error::invalid("apply rebase head changed"));
                }
                check_published()?;
                updates.discard_undo = index.extension(b"REUC").is_some();
                let lock = crate::working::LockedIndex::after_preflight(ctx, snapshot)?;
                let mut checked = lock.check(ctx, updates)?;
                if checked.tree(ctx, objects)? != before.tree {
                    return Err(Error::invalid("index changed during rebase"));
                }
                checked.publish(ctx)?;
            } else {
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
            }
            // The outer reset and the am child each clear branch state.
            for _ in 0..if am_only { 1 } else { 2 } {
                switch::clear_state(ctx, refs, &ctx.repo.config.reflog_ident()?)?;
            }
            // AUTO_MERGE cleanup can run reference hooks before we retire the draft.
            if moved {
                check_published()?;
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
            journal.current(next)?;
            let Some(id) = publish(ctx, &machine, &pick_log(&action, &text), tip, base, author, &text)? else {
                return Ok(ExitStatus::Failure);
            };
            tip = id;
        }
        advance(&mut journal, ctx, &machine, next, tip, active, Some((source, &mut rewritten)))?;
        let mut visible = base;
        for (number, id, step, active) in tail {
            active.stage(&mut journal, ctx, &machine, id, &step.text, number)?;
            if !quiet {
                ctx.line(&[b"Applying: ".as_slice(), message::subject(&step.text)].concat())?;
            }
            step.install(objects, &pending)?;
            if !step.merged.plan.clean() {
                return conflict::stop(&mut journal, ctx, &machine, visible, &step, id, number);
            }
            if step.merged.root == visible {
                conflict::already_applied(&mut journal, ctx, &machine, &step, id, quiet)?;
                advance(&mut journal, ctx, &machine, number, tip, Some(id), None)?;
                continue;
            }
            if !switch::transition(
                ctx,
                objects,
                Some(visible),
                step.merged.root,
                (switch::Operation::ApplyPatch, switch::Ignored::Preserve),
                true,
            )? {
                return conflict::obstructed(&mut journal, ctx, &machine, &step, id, number, quiet);
            }
            conflict::clean(ctx, &machine, &step, quiet)?;
            visible = step.merged.root;
            journal.current(number)?;
            let log = if am_only {
                use std::os::unix::ffi::OsStrExt;
                let env = std::env::var_os("GIT_REFLOG_ACTION");
                let action = env.as_deref().map_or(b"am".as_slice(), std::ffi::OsStr::as_bytes);
                [action, b": ", message::subject(&step.text)].concat()
            } else {
                pick_log(&action, &step.text)
            };
            let Some(next) = publish(ctx, &machine, &log, tip, visible, &active.author, &step.text)? else {
                return Ok(ExitStatus::Failure);
            };
            tip = next;
            advance(&mut journal, ctx, &machine, number, tip, Some(id), Some((id, &mut rewritten)))?;
        }
        journal.verify()?;
        self.post_rewrite(ctx, &rewritten, &journal)?;
        if am_only {
            // The am child leaves the detached HEAD and the journal for its caller.
            return Ok(ExitStatus::Success);
        }
        super::finish_branch(ctx, refs, &action, branch, original, onto, tip)?;
        update(ctx, refs, b"REBASE_HEAD", Expected::Missing, Change::Delete, b"")?;
        // finish_rebase deletes the ref, not am's MERGE_LABELS file.
        state::operation_head(ctx, refs, b"AUTO_MERGE", None)?;
        self.finish(ctx, refs, tip, restore, journal)
    }

    fn post_rewrite(&self, ctx: &mut Context<'_>, rewritten: &[u8], journal: &Journal<'_>) -> Result<()> {
        let _ = ctx.hook(Hook::Rebased(rewritten));
        // Report the original recovery ID before the broader journal check can mask it.
        super::check_saved(ctx, true, self.saved)?;
        journal.verify()
    }

    fn finish(
        &self,
        ctx: &mut Context<'_>,
        refs: &dyn RefStore<H>,
        tip: Id<H>,
        restore: Option<crate::pull::autostash::Saved<H>>,
        journal: Journal<'_>,
    ) -> Result<ExitStatus> {
        if let Some(stash) = restore {
            // Applying progress on stdout precedes the autostash result on stderr.
            ctx.out.flush().map_err(crate::output_error)?;
            super::check_saved(ctx, true, self.saved)?;
            journal.verify()?;
            super::check_restore(ctx, refs, self.branch, tip)?;
            stash.apply_detached(ctx)?;
        }
        super::check_saved(ctx, true, self.saved)?;
        state::retire_rebase_with(self.dir, self.saved.map(|s| s.id), || journal.verify())?;
        Ok(ExitStatus::Success)
    }
}

fn publish<H: HashKind>(
    ctx: &Context<'_>,
    machine: &Replay<'_, H>,
    log: &[u8],
    parent: Id<H>,
    tree: Id<H>,
    author: &[u8],
    text: &[u8],
) -> Result<Option<Id<H>>> {
    let Some(id) = super::write_commit(ctx, machine, tree, &[parent], author, text, None)? else { return Ok(None) };
    super::advance_head(ctx, machine.refs, parent, id, log)?;
    Ok(Some(id))
}
