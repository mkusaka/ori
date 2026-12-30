//! am reconstructs all touched paths, including clean additions beside a conflict.
use crate::{
    Context, ExitStatus, merge,
    sequence::{Replay, message, plan},
    stage,
};
use fori_core::{Error, HashKind, Id, Result};
use fori_index::{Edit, Entry, Index};

pub(super) fn check<H: HashKind>(machine: &Replay<'_, H>, step: &plan::Prepared<H>, source: Id<H>) -> Result<()> {
    let conflicts = &step.merged.plan.conflicts;
    let Some((path, [base, Some(ours), Some(theirs)])) = conflicts.first_key_value() else {
        return Err(Error::unsupported("apply conflict type"));
    };
    if conflicts.len() != 1
        || ours.mode != 0o100644
        || theirs.mode != ours.mode
        || base.is_some_and(|b| b.mode != ours.mode)
    {
        return Err(Error::unsupported("apply conflict modes or paths"));
    }
    fori_diff::tree_to_tree(&stage::Store(machine.objects), Some(step.base), Some(source), |change| {
        if change.path == path.as_slice() {
            if change.before != *base || change.after != Some(*theirs) {
                return Err(Error::unsupported("apply conflict stages"));
            }
        } else if change.before.is_some() || !change.after.is_some_and(|item| item.mode == 0o100644) {
            return Err(Error::unsupported("apply conflict with other changes"));
        }
        Ok(())
    })
}

fn fallback<'a>(ctx: &mut Context<'_>, changes: impl Iterator<Item = (u8, &'a [u8])>) -> Result<()> {
    ctx.line(b"Using index info to reconstruct a base tree...")?;
    for (status, path) in changes {
        let mut line = vec![status, b'\t'];
        fori_diff::quote_path(&mut line, path, ctx.repo.config.boolean("core.quotepath", true)?);
        ctx.line(&line)?;
    }
    ctx.line(b"Falling back to patching base and 3-way merge...")
}

pub(super) fn clean<H: HashKind>(
    ctx: &mut Context<'_>,
    machine: &Replay<'_, H>,
    step: &plan::Prepared<H>,
    quiet: bool,
) -> Result<()> {
    if step.output.is_empty() {
        return Ok(());
    }
    crate::effects::sequence::auto_merge(ctx, machine.objects, step.merged.root, None)?;
    if !quiet {
        let paths = step.merged.plan.messages.iter().filter_map(|m| m.paths.first());
        fallback(ctx, paths.map(|path| (b'M', path.as_slice())))?;
        ctx.out.write_all(&step.output).map_err(crate::output_error)?;
    }
    Ok(())
}

fn reconstruct<H: HashKind>(
    journal: &mut super::Journal<'_>,
    ctx: &mut Context<'_>,
    machine: &Replay<'_, H>,
    step: &plan::Prepared<H>,
    id: Id<H>,
    quiet: bool,
) -> Result<()> {
    let source = crate::revision::tree(machine.objects, id, &mut Vec::new())?;
    let mut paths = Vec::new();
    fori_diff::tree_to_tree(&stage::Store(machine.objects), Some(step.base), Some(source), |change| {
        paths.push((change.path.to_vec(), [change.before, change.after]));
        Ok(())
    })?;
    paths.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let index = Index::empty();
    for side in 0..2 {
        let edits = paths
            .iter()
            .filter_map(|(path, items)| {
                let item = items[side]?;
                Some(Edit::Put(Entry {
                    path,
                    stage: 0,
                    id: item.id,
                    mode: item.mode,
                    flags: Default::default(),
                    stat: Default::default(),
                }))
            })
            .collect::<Vec<_>>();
        let splice = index.splice(&edits, &Default::default())?;
        let (_, cache) = stage::build_trees(machine.objects, &splice)?;
        let mut encoded = Vec::new();
        splice.write(Some(&cache), &mut encoded)?;
        journal.save(ctx, "patch-merge-index", &encoded)?;
    }
    if !quiet {
        // Git compares HEAD to the fake ancestor: a deletion already applied looks like an addition.
        let changed = paths.iter().filter(|(_, items)| items[0].is_some());
        fallback(ctx, changed.map(|(path, items)| (if items[1].is_none() { b'A' } else { b'M' }, path.as_slice())))?;
    }
    Ok(())
}

pub(super) fn already_applied<H: HashKind>(
    journal: &mut super::Journal<'_>,
    ctx: &mut Context<'_>,
    machine: &Replay<'_, H>,
    step: &plan::Prepared<H>,
    id: Id<H>,
    quiet: bool,
) -> Result<()> {
    reconstruct(journal, ctx, machine, step, id, quiet)?;
    // Even a tree-identical fallback publishes AUTO_MERGE and clears the preceding resolution's REUC.
    if !merge::checkout::installed(
        ctx,
        machine.objects,
        step.merged.root,
        &step.merged,
        [&step.ancestor, b"HEAD", &step.label],
    )? {
        return Err(Error::invalid("could not install already applied patch"));
    }
    if !quiet {
        ctx.line(b"No changes -- Patch already applied.")?;
    }
    Ok(())
}

pub(super) fn obstructed<H: HashKind>(
    journal: &mut super::Journal<'_>,
    ctx: &mut Context<'_>,
    machine: &Replay<'_, H>,
    step: &plan::Prepared<H>,
    id: Id<H>,
    number: usize,
    quiet: bool,
) -> Result<ExitStatus> {
    reconstruct(journal, ctx, machine, step, id, quiet)?;
    failed(ctx, step, number)
}

pub(super) fn stop<H: HashKind>(
    journal: &mut super::Journal<'_>,
    ctx: &mut Context<'_>,
    machine: &Replay<'_, H>,
    tree: Id<H>,
    step: &plan::Prepared<H>,
    id: Id<H>,
    number: usize,
) -> Result<ExitStatus> {
    reconstruct(journal, ctx, machine, step, id, false)?;
    if !merge::checkout::installed(ctx, machine.objects, tree, &step.merged, [&step.ancestor, b"HEAD", &step.label])? {
        return Ok(ExitStatus::Failure);
    }
    ctx.out.write_all(&step.output).map_err(crate::output_error)?;
    if machine.rerere {
        crate::rerere::record_with::<H>(ctx, machine.opts.rerere_auto)?;
    }
    failed(ctx, step, number)
}

fn failed<H: HashKind>(ctx: &mut Context<'_>, step: &plan::Prepared<H>, number: usize) -> Result<ExitStatus> {
    eprintln!("error: Failed to merge in the changes.");
    ctx.line(&[format!("Patch failed at {number:04} ").as_bytes(), message::subject(&step.text)].concat())?;
    // Git builtin/am.c:die_user_resolve and builtin/rebase.c:run_am.
    eprintln!("hint: Use 'git am --show-current-patch=diff' to see the failed patch");
    if ctx.repo.config.boolean("advice.mergeconflict", true)? {
        eprintln!(
            "hint: Resolve all conflicts manually, mark them as resolved with\nhint: \"git add/rm <conflicted_files>\", then run \"git rebase --continue\".\nhint: You can instead skip this commit: run \"git rebase --skip\".\nhint: To abort and get back to the state before \"git rebase\", run \"git rebase --abort\"."
        );
        if ctx.repo.config.get("advice.mergeconflict").is_none() {
            eprintln!("hint: Disable this message with \"git config set --global advice.mergeConflict false\"");
        }
    }
    Ok(ExitStatus::Failure)
}
