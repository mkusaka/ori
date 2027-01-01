//! Choose deletions from a single pre-deletion view. Protect bases of
//! surviving branches only after all candidates are known.
use super::{
    Context, Error, ExitStatus, HashKind, Options, RefName, RefStore, Result, Target, config, protected::Protected,
    ranges, refs, revision,
};
use crate::{
    branch::{Forks, List},
    for_each_ref, transfer,
};
use fori_repo::Pattern;
use std::collections::{BTreeMap, BTreeSet};

// Git walks a strset, grown before protected bases are removed. Rehashing
// prepends each entry to its new bucket, reversing collisions on every resize.
fn deletion_order<'a>(names: impl Iterator<Item = &'a [u8]>, protected: &BTreeSet<&[u8]>) -> Vec<(usize, &'a [u8])> {
    let mut size = 64usize;
    let mut order = Vec::new();
    for name in names {
        let hash = name.iter().fold(0x811c9dc5u32, |h, &b| h.wrapping_mul(0x01000193) ^ u32::from(b));
        order.push((hash as usize, name));
        if order.len() > size.saturating_mul(80) / 100 {
            order.reverse();
            size = size.saturating_mul(4);
        }
    }
    order.retain(|(_, name)| !protected.contains(name));
    order.reverse();
    order.sort_by_key(|(hash, _)| hash & (size - 1));
    while size > 64 && order.len() < size.saturating_mul(80) / 100 / 5 {
        size /= 4;
        order.reverse();
        order.sort_by_key(|(hash, _)| hash & (size - 1));
    }
    order
}

pub(super) fn run<H: HashKind>(
    ctx: &mut Context<'_>,
    store: &dyn RefStore<H>,
    opts: &Options<'_>,
) -> Result<ExitStatus> {
    let config = &ctx.repo.config;
    let resolve = |tracking: &[for_each_ref::tracking::Tracking<'_>], warn: bool| -> Result<List> {
        let mut forks = Forks::default();
        let mut filter = List::default();
        for spec in &opts.merged {
            forks.add(&ctx.repo, store, tracking, spec, warn.then_some(&mut filter.warned))?;
        }
        filter.fork(&forks, tracking);
        Ok(filter)
    };
    let tracking = for_each_ref::tracking::branches(config, store)?;
    let mut filter = resolve(&tracking, true)?;
    let push = for_each_ref::push::Push::read(config, &ctx.repo.layout)?;
    // Only eligible branches consult deleteMerged, and the last setting wins.
    let mut policy = BTreeMap::new();
    for (_, key, value) in config.entries() {
        if let Some(branch) = key.strip_prefix(b"branch.").and_then(|key| key.strip_suffix(b".deletemerged")) {
            policy.insert(branch, (key, value));
        }
    }
    filter.patterns = opts.names.iter().map(|n| Pattern::new(n, false, false)).collect();
    let objects = ctx.objects::<H>()?;
    let minimum = revision::minimum(&ctx.repo.config, &objects)?;
    let mut history = ranges::history(ctx, &objects)?;
    let occupied = Protected::read(ctx, store, None)?;
    let mut scratch = Vec::new();
    let mut selected = BTreeMap::new();
    let mut bases = BTreeMap::new();
    for row in &tracking {
        let full = [b"refs/heads/".as_slice(), row.branch].concat();
        let Some(target) = store.read(RefName::new(&full)?)? else { continue };
        // Stacked-base protection consults surviving branches even outside the name filter.
        row.warn_once(&mut filter.warned);
        if let Some(base) = row.target.strip_prefix(b"refs/heads/") {
            bases.insert(row.branch, base);
        }
        let Target::Direct(tip, _) = target else { continue };
        if !filter.accepts(&full)
            || row.target.is_empty()
            || row.dangling.contains(&row.target)
            || occupied.get(&full)?.is_some()
        {
            continue;
        }
        let Some(upstream) = for_each_ref::tracking::target_id(store, &row.target)? else { continue };
        let owner;
        let source = if row.branch == row.owner {
            &full
        } else {
            owner = [b"refs/heads/".as_slice(), row.owner].concat();
            &owner
        };
        if push.published(row.remote, source, &row.target) {
            continue;
        }
        let Some(base) = ranges::peel(&objects, upstream, &mut scratch)? else { continue };
        if !crate::deletion::branch(false, true, Some(history.is_ancestor(tip, base)?)) {
            continue;
        }
        if let Some(&(key, value)) = policy.get(row.branch)
            && !transfer::config::boolean(key, value)?
        {
            if !opts.quiet {
                let name = String::from_utf8_lossy(row.branch);
                eprintln!("Skipping '{name}' (branch.{name}.deleteMerged is false)");
            }
            continue;
        }
        selected.insert(row.branch, (full, tip, row.target.as_slice(), upstream));
    }
    let protected: BTreeSet<_> = bases
        .iter()
        .filter_map(|(&name, &base)| (!selected.contains_key(name) && selected.contains_key(base)).then_some(base))
        .collect();
    let order = deletion_order(selected.keys().copied(), &protected);
    selected.retain(|name, _| !protected.contains(name));
    let ordered = order.into_iter().filter_map(|(_, short)| selected.get(short).map(|row| (short, row)));
    if !opts.dry && !selected.is_empty() {
        let names: Vec<_> = ordered.clone().map(|(_, (name, ..))| refs::UnconditionalDelete(name.clone())).collect();
        if !super::deletion::publish(ctx, store, &names, opts, || {
            let current = for_each_ref::tracking::branches(config, store)?;
            if for_each_ref::tracking::find(&current, b"HEAD").map(|r| r.owner)
                != for_each_ref::tracking::find(&tracking, b"HEAD").map(|r| r.owner)
            {
                return Err(Error::invalid("checkout changed during merged branch deletion"));
            }
            let check = resolve(&current, false)?;
            let occupied = Protected::read(ctx, store, None)?;
            for row in &current {
                if let Some((name, tip, target, upstream)) = selected.get(row.branch) {
                    let checked_out = !check.accepts(name) || occupied.get(name)?.is_some();
                    let unchanged = !checked_out
                        && matches!(store.read(RefName::new(name)?)?, Some(Target::Direct(id, _)) if id == *tip);
                    // Only branches with an ancestor witness entered `selected`.
                    if !crate::deletion::branch(checked_out, unchanged, Some(true))
                        || row.target != *target
                        || row.dangling.contains(&row.target)
                        || for_each_ref::tracking::target_id(store, &row.target)? != Some(*upstream)
                    {
                        return Err(Error::invalid("branch or upstream changed during merged branch deletion"));
                    }
                } else if protected.contains(row.branch) {
                    if row.target.strip_prefix(b"refs/heads/") != bases.get(row.branch).copied() {
                        return Err(Error::invalid("protected branch changed upstream during deletion"));
                    }
                } else if let Some(base) = row.target.strip_prefix(b"refs/heads/")
                    && selected.contains_key(base)
                    && store.read(RefName::new(&[b"refs/heads/".as_slice(), row.branch].concat())?)?.is_some()
                {
                    return Err(Error::invalid("branch acquired a dependent during merged branch deletion"));
                }
            }
            Ok(())
        })? {
            return Ok(ExitStatus::Failure);
        }
        for name in protected {
            if bases.get(name).is_some_and(|base| selected.contains_key(base)) {
                let merge = [b"branch.".as_slice(), name, b".merge"].concat();
                let remote = [b"branch.".as_slice(), name, b".remote"].concat();
                use config::LocalPair::Single;
                config::set_local_checked(ctx, &[Single(&merge, None), Single(&remote, None)])?;
            }
        }
    }
    if !opts.quiet {
        let verb = if opts.dry { b"Would delete branch ".as_slice() } else { b"Deleted branch " };
        let mut messages = Vec::new();
        for (name, (_, id, ..)) in ordered {
            let hex = id.hex();
            let old = revision::abbreviated(&objects, *id, &hex, minimum)?;
            messages.push([verb, name, b" (was ", old, b")."].concat());
        }
        for message in messages {
            ctx.line(&message)?;
        }
    }
    Ok(ExitStatus::Success)
}
