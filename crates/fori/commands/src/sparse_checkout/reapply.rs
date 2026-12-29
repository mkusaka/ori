use super::{Rules, cleanup::Cleanup, metadata::Update};
use crate::{
    Context, ExitStatus, checkout_index,
    effects::index::{self, Action, LockedIndex, Updates},
    stage::Snapshot,
};
use fori_core::{Error, HashKind, ObjectKind, RepoPath, Result, hash_object};
use fori_diff::Item;
use fori_index::Comparison;
use fori_work::checkout::{Decision, Disk, Mode, PathState, Trees, Worktree, plan};
use std::io::{self, Write};

pub(super) fn preflight<H: HashKind>(ctx: &Context<'_>, base: &Snapshot<H>) -> Result<()> {
    if base.index.conflicts().len() != 0 {
        return Err(Error::unsupported("reapply with conflicts"));
    }
    index::check_write_config(ctx)
}

pub(super) fn apply<H: HashKind>(
    ctx: &Context<'_>,
    base: Snapshot<H>,
    rules: &Rules,
    metadata: Update,
    conversion: Option<bool>,
) -> Result<ExitStatus> {
    if conversion == Some(true) && !matches!(&rules.0, super::Matcher::Cone(_)) {
        return Err(Error::unsupported("non-cone sparse index"));
    }
    let cache = conversion.map(|_| super::convert::cache(ctx, &base)).transpose()?;
    let tree = Worktree::open(ctx.root()?, &ctx.repo.config)?;
    let store = ctx.objects::<H>()?;
    let mut cleaner =
        fori_work::Cleaner::with_blobs(&ctx.repo, &base.index, |id, data| match store.read(id, data)? {
            ObjectKind::Blob => Ok(()),
            _ => Err(Error::corrupt("expected attribute blob")),
        })?;
    let policy = index::policy(ctx)?;
    let empty = hash_object::<H>(ObjectKind::Blob, b"")?;
    let mut updates = Updates::for_image(&base);
    let mut names = Vec::new();
    let mut dirty = Vec::new();
    let mut changes = Vec::new();
    let mut data = Vec::new();
    for slot in base.index.slots() {
        let entry = base.index.entry(slot)?;
        let include = rules.includes(entry.path);
        if include && !entry.flags.skip_worktree {
            continue;
        }
        if entry.flags.intent_to_add || entry.flags.assume_valid || entry.mode == 0o160000 {
            return Err(Error::unsupported("reapply intent, assume-valid or submodule entry"));
        }
        let path = RepoPath::new(entry.path)?;
        let disk = tree.stat(path)?;
        let mut skip = !include;
        let mut change = false;
        if let Some(actual) = &disk {
            if !include {
                // A populated skip-worktree path is local work until proved otherwise.
                let clean = !entry.flags.skip_worktree
                    && entry.stat.compare(entry.mode, &actual.stat, actual.mode, policy, entry.id == empty, false)
                        == Comparison::Clean;
                if clean
                    && cleaner.read_raw(entry.path, &mut data)?
                    && hash_object::<H>(ObjectKind::Blob, &data)? == entry.id
                {
                    change = true;
                } else {
                    skip = false;
                    dirty.push(b'\t');
                    dirty.extend_from_slice(entry.path);
                    dirty.push(b'\n');
                }
            }
        } else if include {
            match store.header(&entry.id) {
                Ok((ObjectKind::Blob, _)) => (),
                Ok(_) => return Err(Error::corrupt("expected blob")),
                Err(e)
                    if matches!(e.reason(), fori_core::Reason::Missing(_))
                        && ctx
                            .repo
                            .config
                            .entries()
                            .any(|(_, key, _)| key.starts_with(b"remote.") && key.ends_with(b".promisor")) =>
                {
                    return Err(Error::unsupported("sparse checkout requires a promised blob"));
                }
                Err(e) => return Err(e),
            }
            change = true;
        }
        if skip == entry.flags.skip_worktree {
            continue;
        }
        let mut flags = entry.flags;
        flags.skip_worktree = skip;
        flags.fsmonitor_valid = false;
        updates.push(entry.path, Action::Stage(0, entry.id, entry.mode, entry.stat, flags));
        if change {
            let start = names.len();
            names.extend_from_slice(entry.path);
            changes.push((start..names.len(), Item { id: entry.id, mode: entry.mode }, disk));
        }
    }
    let cleanup = Cleanup::plan(ctx, &base, rules, &tree)?;
    updates.force_write = conversion.is_some();
    if conversion.is_none() && updates.is_empty() && cleanup.names.is_empty() {
        let _held = LockedIndex::reserve(ctx, &base)?;
        metadata.start()?.publish()?;
        warn_dirty(&dirty);
        return Ok(ExitStatus::Success);
    }
    index::preflight_racy(&base, &mut cleaner)?;
    drop(cleaner);
    let mut paths = Vec::with_capacity(changes.len());
    for (range, item, disk) in &changes {
        let path = RepoPath::new(names.get(range.clone()).ok_or_else(|| Error::corrupt("sparse checkout path"))?)?;
        paths.push(PathState {
            path,
            trees: Trees::One,
            index: Some(*item),
            target: disk.is_none().then_some(*item),
            disk: if disk.is_none() { Disk::Missing } else { Disk::Clean },
        });
    }
    let Decision::Ready(mut plan) = plan(paths, Mode::Discard)? else {
        return Err(Error::invalid("sparse checkout refused"));
    };
    plan.displace(&cleanup.names)?;
    let prepared = checkout_index::prepare(ctx, &store, &base, None, &plan)?;
    updates.updated_workdir = !changes.is_empty();
    updates.updated_skipworktree = true;
    let checked = LockedIndex::after_preflight(ctx, base)?.check(ctx, updates)?;
    let mut finish = None;
    let outside = |dir: &[u8]| !rules.includes(dir);
    checked.publish_sparse(ctx, cache, (conversion == Some(true)).then_some(outside), || {
        for (range, _, before) in &changes {
            let path = RepoPath::new(names.get(range.clone()).ok_or_else(|| Error::corrupt("sparse checkout path"))?)?;
            if tree.stat(path)?.as_ref().map(|f| (f.mode, f.stat)) != before.as_ref().map(|f| (f.mode, f.stat)) {
                return Err(Error::invalid("worktree changed during sparse checkout"));
            }
        }
        cleanup.verify(&tree)?;
        finish = Some(metadata.start()?);
        let stats = checkout_index::materialize(ctx, &store, prepared, &tree, &plan)?;
        Ok(plan.files.iter().zip(stats).map(|((path, _), stat)| (path.as_bytes().to_vec(), stat)).collect())
    })?;
    finish.ok_or_else(|| Error::invalid("missing sparse checkout transition"))?.publish()?;
    warn_dirty(&dirty);
    Ok(ExitStatus::Success)
}

fn warn_dirty(paths: &[u8]) {
    if !paths.is_empty() {
        let mut err = io::stderr().lock();
        let _ = writeln!(err, "warning: The following paths are not up to date and were left despite sparse patterns:");
        let _ = err.write_all(paths);
        let _ = writeln!(err, "\nAfter fixing the above paths, you may want to run `git sparse-checkout reapply`.");
    }
}
