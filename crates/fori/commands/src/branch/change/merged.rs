//! Choose deletions from a single pre-deletion view. Protect bases of
//! surviving branches only after all candidates are known.
use super::{
    Context, Error, ExitStatus, HashKind, Options, RefName, RefStore, Result, Target, config, protected::Protected,
    ranges, refs, revision,
};
use crate::{branch::List, for_each_ref, transfer::refspec::Spec};
use fori_repo::{Config, Pattern};
use std::collections::{BTreeMap, BTreeSet};

fn published(config: &Config, branch: &[u8], full: &[u8], target: &[u8]) -> Result<bool> {
    let remote = config.branch_values(branch, b".remote").flatten().next_back().unwrap_or(b"origin");
    if remote == b"." {
        return Ok(false);
    }
    let mut explicit = false;
    let mut push = None;
    for (owner, raw) in config.remote_fields(b".push") {
        if owner != remote {
            continue;
        }
        explicit = true;
        let spec = Spec::fetch(raw.ok_or_else(|| Error::invalid("empty push refspec"))?)?;
        if !spec.source.starts_with(b"refs/") || spec.destination.is_none() {
            return Err(Error::unsupported("non-canonical branch push refspec"));
        }
        if let Some(mapped) = spec.mapped(full)? {
            push = Some(mapped);
            break;
        }
    }
    if explicit && push.is_none() {
        return Ok(false);
    }
    Ok(super::tracking::mappings(config, Some(remote), push.as_deref().unwrap_or(full))?
        .is_some_and(|(_, mapped)| mapped == target))
}

pub(super) fn run<H: HashKind>(
    ctx: &mut Context<'_>,
    store: &dyn RefStore<H>,
    opts: &Options<'_>,
) -> Result<ExitStatus> {
    if opts.delete
        || opts.copy
        || opts.rename
        || opts.force
        || opts.describe
        || opts.unset
        || opts.upstream.is_some()
        || opts.track != super::Mode::Auto
        || opts.log
    {
        return Ok(ExitStatus::Usage);
    }
    let mut filter = List::default();
    let config = &ctx.repo.config;
    let tracking = for_each_ref::tracking::branches(config, store)?;
    filter.fork(config, store, &opts.merged, &tracking)?;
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
        if let Some(base) = row.target.strip_prefix(b"refs/heads/") {
            bases.insert(row.branch, base);
        }
        let Target::Direct(tip, _) = target else { continue };
        if !filter.accepts(&full) || row.target.is_empty() || occupied.get(&full)?.is_some() {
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
        if published(config, row.owner, source, &row.target)? {
            continue;
        }
        let Some(base) = ranges::peel(&objects, upstream, &mut scratch)? else { continue };
        if !history.is_ancestor(tip, base)? {
            continue;
        }
        if let Some(value) = config.branch_values(row.branch, b".deletemerged").next_back()
            && !fori_repo::config_boolean(value)?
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
    selected.retain(|name, _| !protected.contains(name));
    if !opts.dry && !selected.is_empty() {
        let names: Vec<_> = selected.values().map(|(name, ..)| refs::UnconditionalDelete(name.clone())).collect();
        if !super::deletion::publish(ctx, store, &names, opts, || {
            let current = for_each_ref::tracking::branches(config, store)?;
            if for_each_ref::tracking::find(&current, b"HEAD").map(|r| r.owner)
                != for_each_ref::tracking::find(&tracking, b"HEAD").map(|r| r.owner)
            {
                return Err(Error::invalid("checkout changed during merged branch deletion"));
            }
            let mut check = List::default();
            check.fork(config, store, &opts.merged, &current)?;
            let occupied = Protected::read(ctx, store, None)?;
            for row in &current {
                if let Some((name, tip, target, upstream)) = selected.get(row.branch) {
                    if !check.accepts(name)
                        || occupied.get(name)?.is_some()
                        || !matches!(store.read(RefName::new(name)?)?, Some(Target::Direct(id, _)) if id == *tip)
                        || row.target != *target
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
        for (name, (_, id, ..)) in selected {
            let hex = id.hex();
            let old = revision::abbreviated(&objects, id, &hex, minimum)?;
            messages.push([verb, name, b" (was ", old, b")."].concat());
        }
        for message in messages {
            ctx.line(&message)?;
        }
    }
    Ok(ExitStatus::Success)
}
