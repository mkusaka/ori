//! Git writes the rebase header after am has already stopped at a conflict.
use super::{Journal, Ready, Session, interrupted::Prefix, read, revision};
use crate::{
    Context, checkout_index,
    effects::index::{self, Action, LockedIndex, Updates},
    prune_packed::Stamp,
    restore,
    sequence::{
        self,
        rebase::{self, rollback},
    },
    stage,
};
use fori_core::{Error, HashKind, ObjectKind, RepoPath, Result, hash_object};
use fori_history::Commit;
use fori_refs::{RefName, RefStore, Target};
use fori_work::checkout::{Decision, Disk, Mode, PathState, Trees, Worktree, plan};
use std::path::Path;

pub(in crate::sequence::rebase) fn skip_partial<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    dir: &Path,
    journal: &Journal<'_>,
    name: &[u8],
) -> Result<()> {
    let git = &ctx.repo.layout.git_dir;
    let Some(stamp) = Stamp::get(&git.join("MERGE_LABELS"))? else { return Ok(()) };
    let Some(last) =
        read(dir, "last")?.and_then(|v| revision::number(v.trim_ascii()).ok()).filter(|n| (2..=9999).contains(n))
    else {
        return Ok(());
    };
    if !journal.partial(last)
        || ctx.repo.config.boolean("core.sparsecheckout", false)?
        || ctx.repo.config.entries().any(|(_, key, _)| key.starts_with(b"filter."))
        || rebase::has_hook(ctx, "reference-transaction")?
        || rebase::has_hook(ctx, "post-index-change")?
    {
        return Ok(());
    }
    let Some(Target::Direct(original, _)) = refs.read(RefName::new(b"ORIG_HEAD")?)? else { return Ok(()) };
    let Some(Target::Direct(tip, _)) = refs.read(RefName::new(b"HEAD")?)? else { return Ok(()) };
    let objects = ctx.objects::<H>()?;
    let Some(prefix) = Prefix::read(dir, &objects, refs, last, original, tip)? else { return Ok(()) };
    let Some(active) = prefix.pending else { return Ok(()) };
    let onto = prefix.onto;
    let next = prefix.mapped + 1;
    let mut raw = Vec::new();
    objects.read(&active, &mut raw)?;
    let commit = Commit::<H>::parse(&raw)?;
    let Some(author) = commit.headers().find_map(|h| h.value(b"author")) else { return Ok(()) };
    if read(dir, "next")? != Some(format!("{next}\n").into_bytes())
        || read(dir, "abort-safety")? != Some(format!("{tip}\n").into_bytes())
        || read(dir, "original-commit")? != Some(format!("{active}\n").into_bytes())
        || read(dir, "final-commit")?.as_deref() != Some(commit.message())
        || read(dir, "author-script")?.as_deref().and_then(rebase::continue_pick::script_author).as_deref()
            != Some(author)
    {
        return Ok(());
    }
    // Exactly one truncated file, with the later header files still absent.
    let mut branch = Vec::new();
    let stored = read(dir, "onto")?;
    let orig = read(dir, "orig-head")?;
    match (name, stored.as_deref(), orig.as_deref()) {
        (b"", None, None) => {
            let mut matches = 0;
            crate::ranges::ref_pages(refs, b"refs/heads/", |page| {
                for row in page.rows().filter(|row| row.id == original) {
                    branch = row.name.to_vec();
                    matches += 1;
                }
                Ok(())
            })?;
            if matches != 1 {
                return Ok(());
            }
        }
        (_, Some(b""), None) | (_, Some(_), Some(b"")) => {
            let Some(key) = name.strip_suffix(b"\n").filter(|key| key.starts_with(b"refs/heads/")) else {
                return Ok(());
            };
            if orig.is_some() && stored != Some(format!("{onto}\n").into_bytes()) {
                return Ok(());
            }
            branch = key.to_vec();
        }
        _ => return Ok(()),
    }
    RefName::new(&branch)?;
    sequence::check_reset_locks(ctx, &branch)?;
    sequence::check_replay_locks(ctx)?;
    sequence::check_locks([git.join("REBASE_HEAD.lock"), git.join("ORIG_HEAD.lock")])?;
    let snapshot = stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    if snapshot.index.conflicts().len() != 3 || snapshot.index.extension(b"REUC").is_some() {
        return Ok(());
    }
    let Some(auto) =
        rollback::mail_conflict(ctx, &objects, dir, next, onto, next, rollback::Resolution::Pending(&snapshot.index))?
    else {
        return Ok(());
    };
    let tree = revision::tree(&objects, tip, &mut raw)?;
    let session =
        Session { dir, branch: &branch, original, onto, before: Ready { tip, tree }, saved: None, am_only: false };
    // A full reset could discard an unrelated resolution or a user's edits. Only
    // replace the one marker file, and require all other entries to match HEAD.
    let store = stage::Store(&objects);
    let mut changes = Vec::new();
    fori_diff::tree_to_tree(&store, Some(tree), Some(auto), |change| {
        if changes.len() < 2 {
            changes.push((change.path.to_vec(), change.before, change.after));
        }
        Ok(())
    })?;
    let [(path, Some(ours), Some(marker))] = changes.as_slice() else { return Ok(()) };
    let mut cleaner = fori_work::Cleaner::new(&ctx.repo, &snapshot.index)?;
    let mut slots = snapshot.index.slots();
    let mut updates = Updates::for_image(&snapshot);
    updates.discard_undo = true;
    let mut observed = None;
    let changed = || Error::invalid("checkout changed during interrupted apply rebase");
    let mut budget = crate::bounded::Budget::new(128 << 20);
    let payload = crate::read_tree::unpack(&store, Some(tree), |key, item| {
        let conflict = key == path;
        let disk = if conflict { *marker } else { item };
        for stage in if conflict { 1..=3 } else { 0..=0 } {
            let entry = snapshot.index.entry(slots.next().ok_or_else(changed)?)?;
            if entry.path != key
                || entry.stage != stage
                || entry.flags != Default::default()
                || matches!(stage, 0 | 2) && (item.id != entry.id || item.mode != entry.mode)
            {
                return Err(changed());
            }
        }
        if !matches!(disk.mode, 0o100644 | 0o100755) || cleaner.would_convert(key)? {
            return Err(changed());
        }
        let stat = cleaner.stat(key)?.ok_or_else(changed)?;
        budget.charge(stat.stat.size as usize)?;
        if stat.mode & 0o170100 != disk.mode & 0o170100
            || stat.nlink != 1
            || cleaner.read_raw_stat(key, &mut raw)? != Some(stat)
            || hash_object::<H>(ObjectKind::Blob, &raw)? != disk.id
        {
            return Err(changed());
        }
        if conflict {
            observed = Some(stat);
            updates.push(key, Action::Stage(0, item.id, item.mode, Default::default(), Default::default()));
        } else {
            updates.push(key, Action::Refresh(stat.stat));
        }
        Ok(())
    })?;
    let Some(before) = observed else { return Ok(()) };
    if slots.next().is_some() || objects.read(&ours.id, &mut raw)? != ObjectKind::Blob {
        return Ok(());
    }
    drop(cleaner);
    let mut work = Worktree::open(ctx.root()?, &ctx.repo.config)?;
    let key = RepoPath::checked(path, true, true)?;
    let state =
        PathState { path: key, trees: Trees::One, index: Some(*marker), target: Some(*ours), disk: Disk::Modified };
    let Decision::Ready(mut plan) = plan([state], Mode::Discard)? else { return Ok(()) };
    plan.expect_removals(vec![(key, before)])?;
    index::check_checkout(ctx, &plan)?;
    session.cleanup(ctx, refs, journal, (stamp, auto, Some(active)), |check| {
        let original = checkout_index::index_identity(&snapshot);
        let checked = LockedIndex::after_preflight(ctx, snapshot)?.check(ctx, updates)?;
        let mut written = None;
        let result = checked.publish_paths_with_tree(ctx, Some(&payload), None::<fn(&[u8]) -> bool>, || {
            check()?;
            if work.stat(key)? != Some(before) {
                return Err(changed());
            }
            restore::save_inputs(ctx, &mut work, &plan)?;
            let stats = checkout_index::write_bodies(&work, &plan, &[&raw]).inspect_err(|_| work.restore_unopened())?;
            let [stat] = stats.as_slice() else { return Err(changed()) };
            written = Some(*stat);
            check()?;
            Ok(vec![(path.clone(), *stat)])
        });
        // An index error can follow publication. Only undo our exact output
        // under a new reservation on the original physical index.
        if result.is_err()
            && let Some(stat) = written
            && let Ok(current) = LockedIndex::<H>::take(ctx)
            && checkout_index::index_identity(current.base()) == original
        {
            checkout_index::discard_filtered(&work, path, stat, &raw);
            work.restore_unopened();
        }
        restore::finish_inputs(&mut work, true, result)
    })
}
