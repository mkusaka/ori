//! Keep the branch decision and subsequent section cleanup tied to the same configuration.
use super::{Context, Error, HashKind, RefName, RefStore, Result, config, refs};
use fori_repo::{Config, DiscoverOptions, Repository, Scope};
use std::collections::BTreeSet;

pub(super) fn check_push_sources(repo: &Repository) -> Result<()> {
    // Legacy remote files are outside the configuration snapshot checked at publication.
    for dir in ["remotes", "branches"] {
        let path = repo.layout.common_dir.join(dir);
        match std::fs::read_dir(&path) {
            Ok(mut entries) => {
                if entries.next().transpose().map_err(|e| Error::io("read", &path, e))?.is_some() {
                    return Err(Error::unsupported("branch selection by push destination with legacy remotes"));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(Error::io("open", &path, e)),
        }
    }
    Ok(())
}

fn entries<'a>(
    config: &'a Config,
    selected: &'a BTreeSet<Vec<u8>>,
    tracking: bool,
    dependents: bool,
    push: bool,
) -> impl Iterator<Item = (Scope, Option<&'a std::path::Path>, &'a [u8], Option<&'a [u8]>)> {
    config.entries().filter_map(move |(source, key, value)| {
        let section = key.rsplitn(2, |&b| b == b'.').nth(1)?;
        // Even a new remote can change the implicit destination of a push mark.
        let relevant = selected.contains(section)
            || push
                && (key == b"push.default"
                    || key.starts_with(b"remote.")
                    || key.starts_with(b"url.")
                    || key.starts_with(b"branch.") && key.ends_with(b".pushremote"))
            || tracking
                && (key == b"core.warnambiguousrefs"
                    || key.starts_with(b"remote.")
                        && (key.ends_with(b".fetch") || dependents && key.ends_with(b".push")))
            || dependents && key.starts_with(b"branch.") && (key.ends_with(b".merge") || key.ends_with(b".remote"));
        relevant.then_some((source.scope, source.file.as_deref(), key, value))
    })
}

// Re-expand includes and worktree config after the prepared hook, not once per branch.
pub(super) fn unchanged(
    ctx: &Context<'_>,
    selected: &BTreeSet<Vec<u8>>,
    tracking: bool,
    dependents: bool,
    push: bool,
) -> Result<bool> {
    let layout = &ctx.repo.layout;
    let options = DiscoverOptions {
        git_dir: Some(&layout.git_dir),
        worktree: layout.worktree.as_deref(),
        overrides: &ctx.overrides,
    };
    let fresh = Repository::discover_with_ref_dirs(&ctx.cwd, &options)?;
    Ok(fresh.layout.ref_dirs() == layout.ref_dirs()
        && fresh.layout.ref_storage == layout.ref_storage
        && fresh.layout.format == layout.format
        && entries(&ctx.repo.config, selected, tracking, dependents, push).eq(entries(
            &fresh.config,
            selected,
            tracking,
            dependents,
            push,
        )))
}

pub(super) fn publish<H: HashKind>(
    ctx: &Context<'_>,
    store: &dyn RefStore<H>,
    names: &[refs::UnconditionalDelete],
    opts: &super::Options<'_>,
    check: impl FnOnce() -> Result<()>,
) -> Result<bool> {
    if names.is_empty() {
        return Ok(true);
    }
    let prefix = if opts.remote { b"refs/remotes/".as_slice() } else { b"refs/heads/" };
    let mut selected = BTreeSet::new();
    for refs::UnconditionalDelete(name) in names {
        let short = name.strip_prefix(prefix).ok_or_else(|| Error::invalid("invalid branch deletion"))?;
        selected.insert([b"branch.".as_slice(), short].concat());
    }
    let layout = &ctx.repo.layout;
    let expected = &ctx.repo.config;
    let push = if opts.merged.is_empty() {
        opts.push_operands()
    } else {
        opts.merged.iter().any(|spec| crate::branch::push_mark(spec).is_some())
    };
    let dependents = push
        || !opts.merged.is_empty()
        || opts.upstream_operands()
        || !opts.remote && !opts.force && selected.contains(b"branch.HEAD".as_slice());
    let tracking = dependents || !opts.remote && !opts.force;
    let deleted = refs::delete_names(ctx, store, names, || {
        if !unchanged(ctx, &selected, tracking, dependents, push)? {
            return Err(Error::invalid("branch configuration changed during deletion"));
        }
        check()
    })?;
    if !deleted {
        return Ok(false);
    }
    let path = layout.common_dir.join("config");
    let local: BTreeSet<_> = expected
        .entries()
        .filter_map(|(src, key, _)| {
            let section = key.rsplitn(2, |&b| b == b'.').nth(1)?;
            (src.scope == Scope::Local && src.file.as_deref() == Some(&path) && selected.contains(section))
                .then_some(section)
        })
        .collect();
    if !local.is_empty() {
        let absent = || {
            for refs::UnconditionalDelete(name) in names {
                if store.read(RefName::for_deletion(name)?)?.is_some() {
                    return Err(Error::invalid("branch recreated during configuration cleanup"));
                }
            }
            Ok(())
        };
        let request = config::Request::RemoveBranches { path: &path, expected, selected: &local, absent: &absent };
        config::edit_local(ctx, request).map_err(|error| {
            eprintln!(
                "warning: branch deletion was published; configuration cleanup failed; do not repeat the deletion"
            );
            error.after_ref_publication()
        })?;
    }
    Ok(true)
}
