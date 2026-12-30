//! Choose deletions from a single pre-deletion view. Protect bases of
//! surviving branches only after all candidates are known.
use super::{
    Context, Error, ExitStatus, Follow, HashKind, Options, RefName, RefStore, Result, Target, config, in_use, ranges,
    refs, revision,
};
use crate::{branch::List, for_each_ref, transfer::refspec::Spec};
use fori_refs::{Change, Edit, Expected};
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
    for spec in &opts.merged {
        filter.fork(ctx, spec)?;
    }
    filter.patterns = opts.names.iter().map(|n| Pattern::new(n, false, false)).collect();
    let objects = ctx.objects::<H>()?;
    let minimum = revision::minimum(&ctx.repo.config, &objects)?;
    let mut history = ranges::history(ctx, &objects)?;
    let config = &ctx.repo.config;
    let tracking = for_each_ref::tracking::read_with(config, store)?;
    let mut selected = BTreeMap::new();
    let mut bases = BTreeMap::new();
    for row in &tracking {
        let full = [b"refs/heads/".as_slice(), row.branch].concat();
        let Some(target) = store.read(RefName::new(&full)?)? else { continue };
        if let Some(base) = row.target.strip_prefix(b"refs/heads/") {
            bases.insert(row.branch, base);
        }
        let Target::Direct(tip, _) = target else { continue };
        if !filter.accepts(&full) || row.target.is_empty() || in_use(ctx, store, &full)?.is_some() {
            continue;
        }
        let Some(upstream) = store.resolve(RefName::new(&row.target)?)?.id else { continue };
        if published(config, row.branch, &full, &row.target)? || !history.is_ancestor(tip, upstream)? {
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
        selected.insert(row.branch, (full, tip));
    }
    let protected: BTreeSet<_> = bases
        .iter()
        .filter_map(|(&name, &base)| (!selected.contains_key(name) && selected.contains_key(base)).then_some(base))
        .collect();
    selected.retain(|name, _| !protected.contains(name));
    if !opts.dry && !selected.is_empty() {
        let mut edits = Vec::new();
        for (name, id) in selected.values() {
            edits.push(Edit {
                name: RefName::new(name)?,
                change: Change::Delete,
                expected: Expected::Id(*id),
                follow: Follow::NoDeref,
                message: b"",
            });
        }
        refs::publish(ctx, store, &edits, false)?;
        for name in selected.keys() {
            config::remove_local(ctx, &[b"branch.".as_slice(), name].concat())?;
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
        for (name, (_, id)) in selected {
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
