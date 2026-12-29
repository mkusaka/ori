//! Fold clean, independent heads into a private tree overlay. Refuse a
//! repeated path rather than hide a worktree obstruction at an earlier step.
use crate::{Context, ExitStatus, merge, output_error, ranges, revision, stage};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_diff::merge::{Merged, Plan};
use std::{collections::BTreeSet, ffi::OsString, os::unix::ffi::OsStrExt};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut heads = args.iter().skip_while(|arg| *arg != "--");
    heads.next();
    let Some(head) = heads.next() else { return Ok(ExitStatus::Code(2)) };
    let remotes = heads.collect::<Vec<_>>();
    if remotes.len() < 2 {
        return Ok(ExitStatus::Code(2));
    }
    if remotes.len() > 64 {
        return Err(Error::unsupported("more than 64 octopus heads"));
    }
    match ctx.repo.layout.format {
        Format::Sha1 => execute::<Sha1>(ctx, head, &remotes),
        Format::Sha256 => execute::<Sha256>(ctx, head, &remotes),
    }
}

fn execute<H: HashKind>(ctx: &mut Context<'_>, head: &std::ffi::OsStr, remotes: &[&OsString]) -> Result<ExitStatus> {
    let snapshot = stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    merge::preflight::index(ctx, &snapshot.index)?;
    let objects = ctx.objects::<H>()?;
    let first = ranges::commit(ctx, &objects, head.as_bytes())?;
    if revision::head::<H>(&ctx.repo.layout)?.id != Some(first) || snapshot.index.conflicts().len() != 0 {
        return Err(Error::unsupported("octopus merge without a matching clean HEAD"));
    }
    let mut buf = Vec::new();
    let ours = revision::tree(&objects, first, &mut buf)?;
    let store = stage::Store(&objects);
    let staged = fori_diff::merge::staged_paths(&store, ours, &snapshot.index)?;
    if !staged.is_empty() {
        return super::local_changes(ctx, staged);
    }
    let mut history = ranges::history(ctx, &objects)?;
    let mut settings = merge::settings(&ctx.repo.config)?;
    settings.renames = None;
    let mut integrate = merge::replay_trees(&ctx.repo, &objects, &snapshot.index, ours)?;
    let mut result = Merged { root: ours, plan: Plan::default() };
    let mut output = Vec::new();
    let mut touched = BTreeSet::new();
    let mut parents = vec![first];
    for remote in remotes {
        let raw = remote.as_bytes();
        if !raw.iter().all(|c| c.is_ascii_alphanumeric() || b"_./".contains(c)) {
            return Err(Error::unsupported("octopus head spelling"));
        }
        let id = ranges::commit(ctx, &objects, raw)?;
        let bases = history.merge_bases(id, &parents)?;
        let [base] = bases.as_slice() else { return Err(Error::unsupported("octopus needs one common base per head")) };
        let name = super::label(raw, id.hex().as_str().len());
        if *base == id {
            if raw != id.hex().as_bytes() {
                return Err(Error::unsupported("octopus up-to-date symbolic head"));
            }
            output.extend_from_slice(b"Already up to date with ");
        } else {
            let before = revision::tree(&objects, *base, &mut buf)?;
            let target = revision::tree(&objects, id, &mut buf)?;
            fori_diff::tree_to_tree(&store, Some(before), Some(target), |change| {
                if change.path.rsplit(|b| *b == b'/').next() == Some(b".gitattributes")
                    || change
                        .before
                        .into_iter()
                        .chain(change.after)
                        .any(|item| !matches!(item.mode, 0o100644 | 0o100755))
                    || !touched.insert(change.path.to_vec())
                {
                    return Err(Error::unsupported("overlapping or special octopus path"));
                }
                Ok(())
            })?;
            if parents.as_slice() == [*base] {
                output.extend_from_slice(b"Fast-forwarding to: ");
                parents.clear();
                result.root = target;
            } else {
                output.extend_from_slice(b"Trying simple merge with ");
                let next = integrate([before, result.root, target], &settings, &result.plan)?;
                if !next.plan.clean() || !next.plan.messages.is_empty() {
                    return Err(Error::unsupported("nontrivial octopus merge"));
                }
                result.root = next.root;
                result.plan.trees.extend(next.plan.trees);
                result.plan.blobs.extend(next.plan.blobs);
            }
            parents.push(id);
        }
        output.extend_from_slice(&name);
        output.push(b'\n');
    }
    drop(integrate);
    if result.root != ours && !super::publish_clean(ctx, &objects, ours, &result)? {
        return Ok(ExitStatus::Code(2));
    }
    ctx.out.write_all(&output).map_err(output_error)?;
    Ok(ExitStatus::Success)
}
