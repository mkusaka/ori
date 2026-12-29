//! am reconstructs the touched paths, not the whole source tree. For
//! a single added or modified regular file the conflict stages give the
//! inputs to that reconstruction and the current checkout.
use crate::{
    Context, ExitStatus,
    effects::sequence::Apply,
    merge,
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
        if change.path != path.as_slice() || change.before != *base || change.after != Some(*theirs) {
            return Err(Error::unsupported("apply conflict with other changes"));
        }
        Ok(())
    })
}

fn fallback<'a>(ctx: &mut Context<'_>, modified: impl Iterator<Item = &'a [u8]>) -> Result<()> {
    ctx.line(b"Using index info to reconstruct a base tree...")?;
    for path in modified {
        let mut line = b"M\t".to_vec();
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
        fallback(ctx, step.merged.plan.messages.iter().filter_map(|m| m.paths.first().map(Vec::as_slice)))?;
        ctx.out.write_all(&step.output).map_err(crate::output_error)?;
    }
    Ok(())
}

type PatchPath<H> = (Vec<u8>, [Option<fori_diff::Item<H>>; 2]);

fn reconstruct<H: HashKind>(
    ctx: &mut Context<'_>,
    machine: &Replay<'_, H>,
    paths: &[PatchPath<H>],
    quiet: bool,
) -> Result<()> {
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
        Apply::save(ctx, "patch-merge-index", &encoded)?;
    }
    if !quiet {
        fallback(ctx, paths.iter().filter(|(_, items)| items[0].is_some()).map(|(path, _)| path.as_slice()))?;
    }
    Ok(())
}

pub(super) fn obstructed<H: HashKind>(
    ctx: &mut Context<'_>,
    machine: &Replay<'_, H>,
    step: &plan::Prepared<H>,
    id: Id<H>,
    number: usize,
    quiet: bool,
) -> Result<ExitStatus> {
    let source = crate::revision::tree(machine.objects, id, &mut Vec::new())?;
    let mut paths = Vec::new();
    fori_diff::tree_to_tree(&stage::Store(machine.objects), Some(step.base), Some(source), |change| {
        paths.push((change.path.to_vec(), [change.before, change.after]));
        Ok(())
    })?;
    paths.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    reconstruct(ctx, machine, &paths, quiet)?;
    failed(ctx, step, number)
}

pub(super) fn stop<H: HashKind>(
    ctx: &mut Context<'_>,
    machine: &Replay<'_, H>,
    tree: Id<H>,
    step: &plan::Prepared<H>,
    number: usize,
) -> Result<ExitStatus> {
    let Some((path, [base, _, Some(theirs)])) = step.merged.plan.conflicts.first_key_value() else {
        return Err(Error::corrupt("missing apply stages"));
    };
    reconstruct(ctx, machine, &[(path.clone(), [*base, Some(*theirs)])], false)?;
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
