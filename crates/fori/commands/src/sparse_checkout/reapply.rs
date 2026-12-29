use super::{Rules, cleanup::Cleanup, metadata::Update};
use crate::{
    Context, ExitStatus, checkout_index,
    effects::index::{self, Action, LockedIndex, Updates},
    stage::Snapshot,
};
use fori_core::{Error, Format, HashKind, ObjectKind, RepoPath, Result, Sha1, Sha256, hash_object};
use fori_diff::Item;
use fori_index::Comparison;
use fori_work::checkout::{Decision, Disk, Mode, PathState, Trees, Worktree, plan};
use std::io::{self, Write};

pub(super) fn run(ctx: &Context<'_>) -> Result<ExitStatus> {
    ctx.root()?;
    let rules =
        Rules::open(ctx)?.ok_or_else(|| Error::invalid("must be in a sparse-checkout to reapply sparsity patterns"))?;
    match ctx.repo.layout.format {
        Format::Sha1 => current::<Sha1>(ctx, &rules),
        Format::Sha256 => current::<Sha256>(ctx, &rules),
    }
}

fn current<H: HashKind>(ctx: &Context<'_>, rules: &Rules) -> Result<ExitStatus> {
    let base = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    preflight(ctx, &base)?;
    apply(ctx, base, rules, Update::default())
}

pub(super) fn preflight<H: HashKind>(ctx: &Context<'_>, base: &Snapshot<H>) -> Result<()> {
    if ctx.repo.config.boolean("index.sparse", false)? || base.index.extension(b"sdir").is_some() {
        return Err(Error::unsupported("reapply sparse index"));
    }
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
) -> Result<ExitStatus> {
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
                    let _ = writeln!(
                        io::stderr(),
                        "warning: The following paths are not up to date and were left despite sparse patterns:\n\t{}",
                        String::from_utf8_lossy(entry.path)
                    );
                }
            }
        } else if include {
            if store.header(&entry.id)?.0 != ObjectKind::Blob {
                return Err(Error::corrupt("expected blob"));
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
    if updates.is_empty() && cleanup.names.is_empty() {
        let _held = LockedIndex::reserve(ctx, &base)?;
        metadata.start()?.publish()?;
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
    checked.publish_sparse(ctx, || {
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
    Ok(ExitStatus::Success)
}
