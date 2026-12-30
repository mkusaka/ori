//! A stopped am_next can leave a resolved conflict but no skippable draft.
use super::{Journal, Session, envelope, message, read, start::Mail, state};
use crate::{Context, prune_packed::Stamp, sequence::rebase, stage};
use fori_core::{Error, HashKind, Id, Result};
use fori_history::Commit;
use fori_odb::ObjectStore;
use fori_refs::{RefName, RefStore, Target};

struct Boundary<H: HashKind> {
    mapped: usize,
    patch: usize,
    active: Option<Id<H>>,
}

pub(super) struct Prefix<H: HashKind> {
    pub mapped: usize,
    pub onto: Id<H>,
    pub pending: Option<Id<H>>,
    completed: (Id<H>, Id<H>),
}

impl<H: HashKind> Prefix<H> {
    // Require a contiguous source chain ending at the original branch and a
    // connected prefix of replacement commits from onto to detached HEAD.
    pub(super) fn read(
        dir: &std::path::Path,
        objects: &ObjectStore<H>,
        refs: &dyn RefStore<H>,
        last: usize,
        original: Id<H>,
        before: Id<H>,
    ) -> Result<Option<Self>> {
        let required = |name| read(dir, name)?.ok_or_else(|| Error::invalid("missing apply receipt"));
        let mut budget = crate::bounded::Budget::new(128 << 20);
        let (rewritten, _) = budget.regular_file(&dir.join("rewritten"))?;
        let mapped = rewritten.split_inclusive(|&b| b == b'\n').count();
        if !(1..=last).contains(&mapped)
            || required("last")? != format!("{last}\n").as_bytes()
            || !required("rebasing")?.is_empty()
            || !required("apply-opt")?.is_empty()
        {
            return Ok(None);
        }
        let head = refs.reflog(RefName::new(b"HEAD")?)?;
        let mut log = head.checked_entries().rev();
        let mut rows = rewritten.split_inclusive(|&b| b == b'\n').rev();
        let mut tip = before;
        let mut source = original;
        let mut completed = None;
        let mut pending = None;
        let mut raw = Vec::new();
        for n in (1..=last).rev() {
            let (mail, _) = budget.regular_file(&dir.join(format!("{n:04}")))?;
            if envelope::<H>(&mail)? != source {
                return Ok(None);
            }
            if objects.read(&source, &mut raw)? != fori_core::ObjectKind::Commit {
                return Ok(None);
            }
            let commit = Commit::<H>::parse(&raw)?;
            let Some(parent) = super::plan::parent(None, &commit)? else { return Ok(None) };
            if n == mapped + 1 {
                pending = Some(source);
            }
            if n <= mapped {
                let Some(entry) = log.next().transpose()? else { return Ok(None) };
                if rows.next() != Some(format!("{source} {tip}\n").as_bytes()) || entry.new != tip {
                    return Ok(None);
                }
                objects.read(&tip, &mut raw)?;
                let pick = Commit::<H>::parse(&raw)?;
                if !pick.parents().eq([entry.old])
                    || entry.message != [b"rebase (pick): ".as_slice(), message::subject(pick.message())].concat()
                {
                    return Ok(None);
                }
                completed.get_or_insert((source, entry.old));
                tip = entry.old;
            }
            source = parent;
        }
        let Some(start) = log.next().transpose()? else { return Ok(None) };
        if start.new != tip || start.old != original || !start.message.starts_with(b"rebase (start): checkout ") {
            return Ok(None);
        }
        Ok(completed.map(|completed| Self { mapped, onto: tip, pending, completed }))
    }
}

impl<H: HashKind> Session<'_, H> {
    fn boundary(&self, objects: &ObjectStore<H>, refs: &dyn RefStore<H>, last: usize) -> Result<Option<Boundary<H>>> {
        let dir = self.dir;
        let Some(Prefix { mapped, onto, pending, completed }) =
            Prefix::read(dir, objects, refs, last, self.original, self.before.tip)?
        else {
            return Ok(None);
        };
        if onto != self.onto {
            return Ok(None);
        }
        let required = |name| read(dir, name)?.ok_or_else(|| Error::invalid("missing apply receipt"));
        let next = required("next")?;
        let safety = required("abort-safety")?;
        let advanced = next == format!("{}\n", mapped + 1).as_bytes();
        if !advanced && !next.is_empty() && next != format!("{mapped}\n").as_bytes() {
            return Ok(None);
        }
        // Git can truncate the target, while a failed lock publication keeps its old value.
        let (picked, parent) = completed;
        let prior = safety == format!("{parent}\n").as_bytes();
        if safety != format!("{}\n", self.before.tip).as_bytes()
            && (advanced || next.is_empty() || !safety.is_empty() && !prior)
        {
            return Ok(None);
        }
        let mut boundary = Boundary { mapped, patch: mapped, active: None };
        let original = read(dir, "original-commit")?;
        let script = read(dir, "author-script")?;
        let text = read(dir, "final-commit")?;
        if original.is_none() && script.is_none() && text.is_none() {
            // The operation deletion follows the mapping but precedes abort-safety.
            if prior && super::active_mail(refs)? == Some(picked) {
                boundary.active = Some(picked);
            }
            return Ok(Some(boundary));
        }
        let Some(id) = pending.filter(|_| advanced) else { return Ok(None) };
        if let Some(original) = original {
            // The Git producer has already extracted the next patch.
            if text.is_some() {
                return Ok(None);
            }
            if !original.is_empty() {
                if original != format!("{id}\n").as_bytes() || script.as_deref() != Some(b"") {
                    return Ok(None);
                }
                boundary.active = Some(id);
            } else if script.is_some() {
                return Ok(None);
            }
            boundary.patch = mapped + 1;
        } else {
            // The native producer writes the author and message before the operation ref.
            let mut raw = Vec::new();
            objects.read(&id, &mut raw)?;
            let commit = Commit::<H>::parse(&raw)?;
            if script != Some(Mail::script(&raw)?) || text.is_some_and(|t| t != commit.message()) {
                return Ok(None);
            }
        }
        Ok(Some(boundary))
    }

    pub(super) fn interrupted(
        &self,
        ctx: &Context<'_>,
        objects: &ObjectStore<H>,
        refs: &dyn RefStore<H>,
        snapshot: stage::Snapshot<H>,
        journal: &Journal<'_>,
        last: usize,
    ) -> Result<()> {
        let git = &ctx.repo.layout.git_dir;
        let labels = git.join("MERGE_LABELS");
        if !self.branch.starts_with(b"refs/heads/")
            || !journal.interrupted(last)
            || snapshot.index.conflicts().next().is_some()
            || snapshot.index.extension(b"REUC").is_none()
            || ctx.repo.config.entries().any(|(_, key, _)| key.starts_with(b"filter."))
            || rebase::has_hook(ctx, "reference-transaction")?
            || rebase::has_hook(ctx, "post-index-change")?
        {
            return Ok(());
        }
        let Some(stamp) = Stamp::get(&labels)? else { return Ok(()) };
        let Some(boundary) = self.boundary(objects, refs, last)? else { return Ok(()) };
        let Some(auto) = rebase::rollback::mail_conflict(
            ctx,
            objects,
            self.dir,
            boundary.mapped,
            self.onto,
            boundary.patch,
            rebase::rollback::Resolution::Completed(Some(&snapshot.index)),
        )?
        else {
            return Ok(());
        };
        if super::plan::preview_index(ctx, objects, &snapshot.index)?.0 != self.before.tree {
            return Ok(());
        }
        let scan = fori_work::scan(&ctx.repo, &snapshot.index, fori_work::Untracked::No)?;
        let mut dirty = false;
        let ((), mut updates) =
            crate::status::refresh_after(ctx, &snapshot, objects, &scan, None, |_, _, _, _| dirty = true, || Ok(()))?;
        if dirty {
            return Ok(());
        }
        self.cleanup(ctx, refs, journal, (stamp, auto, boundary.active), |check| {
            updates.discard_undo = true;
            let lock = crate::working::LockedIndex::after_preflight(ctx, snapshot)?;
            let mut checked = lock.check(ctx, updates)?;
            if checked.tree(ctx, objects)? != self.before.tree {
                return Err(Error::invalid("index changed during apply rebase"));
            }
            checked.publish_after(ctx, check)
        })
    }

    pub(super) fn cleanup(
        &self,
        ctx: &Context<'_>,
        refs: &dyn RefStore<H>,
        journal: &Journal<'_>,
        (stamp, auto, active): (Stamp, Id<H>, Option<Id<H>>),
        publish: impl FnOnce(&dyn Fn() -> Result<()>) -> Result<()>,
    ) -> Result<()> {
        let git = &ctx.repo.layout.git_dir;
        let labels = git.join("MERGE_LABELS");
        let direct = |key: &[u8]| -> Result<_> {
            match refs.read(RefName::new(key)?)? {
                Some(Target::Direct(id, _)) => Ok(Some(id)),
                None => Ok(None),
                _ => Err(Error::invalid("symbolic apply rebase receipt")),
            }
        };
        let verify = || {
            journal.verify()?;
            rebase::check_checkout(refs, b"HEAD", self.before.tip)?;
            for key in [
                "MERGE_RR",
                "MERGE_RR.lock",
                "SQUASH_MSG",
                "MERGE_HEAD",
                "MERGE_MODE",
                "MERGE_MSG",
                "MERGE_AUTOSTASH",
                "sequencer",
                "rebase-merge",
                "BISECT_LOG",
            ] {
                if Stamp::get(&git.join(key))?.is_some() {
                    return Err(Error::invalid("another operation during apply rebase"));
                }
            }
            if direct(self.branch)? != Some(self.original)
                || direct(b"ORIG_HEAD")? != Some(self.original)
                || direct(b"REBASE_HEAD")? != active
                || direct(b"AUTO_MERGE")? != Some(auto)
                || direct(b"CHERRY_PICK_HEAD")?.is_some()
                || direct(b"REVERT_HEAD")?.is_some()
            {
                return Err(Error::invalid("apply rebase receipts changed"));
            }
            Ok(())
        };
        let check = || {
            verify()?;
            if !stamp.matches(&labels) {
                return Err(Error::invalid("apply conflict labels changed"));
            }
            Ok(())
        };
        check()?;
        publish(&check)?;
        state::finish_merge_checked(ctx, refs, check, verify)?;
        if direct(b"AUTO_MERGE")?.is_some() || Stamp::get(&labels)?.is_some() {
            return Err(Error::invalid("incomplete apply conflict cleanup"));
        }
        Ok(())
    }
}
