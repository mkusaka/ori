use super::{Rules, cleanup::Cleanup, metadata::Update};
use crate::{
    Context, ExitStatus, checkout_index,
    effects::index::{self, Action, LockedIndex, Updates},
    stage::Snapshot,
};
use fori_core::{Error, HashKind, ObjectKind, RepoPath, Result, hash_object};
use fori_diff::Item;
use fori_work::checkout::{Decision, Disk, Mode, PathState, Trees, Worktree, plan};
use std::io::{self, Write};

pub(super) fn apply<H: HashKind>(
    ctx: &Context<'_>,
    base: Snapshot<H>,
    rules: &Rules,
    patterns: super::modify::Patterns,
    metadata: Update,
    conversion: Option<bool>,
) -> Result<ExitStatus> {
    if conversion == Some(true) && !matches!(&rules.0, super::Matcher::Cone(_)) {
        return Err(Error::unsupported("non-cone sparse index"));
    }
    let mut tree = Worktree::open(ctx.root()?, &ctx.repo.config)?;
    let store = ctx.objects::<H>()?;
    // Expanding a sparse index can validate the staged trees before checkout.
    let store = checkout_index::promised(ctx, &store, || {
        let mut ids = Vec::new();
        for slot in base.index.slots() {
            let entry = base.index.entry(slot)?;
            if entry.flags.skip_worktree
                && !matches!(entry.mode, fori_diff::DIRECTORY | 0o160000)
                && rules.includes(entry.path)
                && tree.stat(RepoPath::new(entry.path)?)?.is_none()
            {
                ids.push(entry.id);
            }
        }
        Ok(ids)
    })?
    .unwrap_or(store);
    let rebuild = conversion == Some(false)
        || (conversion.is_none()
            && base.index.conflicts().len() == 0
            && base.index.cache_tree()?.is_some_and(|tree| tree.valid.is_none()));
    let mut cache = rebuild.then(|| super::convert::cache(&store, &base)).transpose()?;
    // On an already full index Git writes the staged trees during the
    // sparsity check, but retains the original invalid TREE extension.
    let pending =
        if conversion.is_none() { cache.take().map(|proof| proof.for_image(&base)).transpose()? } else { None };
    let mut cleaner =
        fori_work::Cleaner::with_blobs(&ctx.repo, &base.index, |id, data| match store.read(id, data)? {
            ObjectKind::Blob => Ok(()),
            _ => Err(Error::corrupt("expected attribute blob")),
        })?;
    let policy = index::policy(ctx)?;
    let mut updates = Updates::for_image(&base);
    let mut names = Vec::new();
    let mut dirty = Vec::new();
    let mut unmerged = Vec::new();
    let mut protected = Vec::new();
    let mut directories = Vec::new();
    let mut changes = Vec::new();
    let mut data = Vec::new();
    for slot in base.index.slots() {
        let entry = base.index.entry(slot)?;
        if entry.mode == fori_diff::DIRECTORY {
            protected.push(entry.path);
            continue;
        }
        if entry.stage != 0 {
            if protected.last().copied() != Some(entry.path) {
                protected.push(entry.path);
                unmerged.push(b'\t');
                unmerged.extend_from_slice(entry.path);
                unmerged.push(b'\n');
            }
            continue;
        }
        if entry.mode == 0o160000 {
            protected.push(entry.path);
        }
        let include = rules.includes_entry(entry.path, entry.mode == 0o160000);
        if include && !entry.flags.skip_worktree {
            continue;
        }
        if entry.flags.assume_valid {
            return Err(Error::unsupported("reapply assume-valid entry"));
        }
        let path = RepoPath::new(entry.path)?;
        let disk = tree.stat(path)?;
        // An intent entry has no staged content to compare or restore.
        // A present file is dirty even if its contents are empty.
        if entry.flags.intent_to_add && (entry.flags.skip_worktree || disk.is_none()) {
            return Err(Error::unsupported("reapply absent or skipped intent entry"));
        }
        let mut skip = !include;
        let mut change = false;
        if entry.mode == 0o160000 {
            if ctx.repo.config.boolean("submodule.recurse", false)? {
                return Err(Error::unsupported("recursive sparse checkout"));
            }
            if disk.is_some() {
                let mut sink = io::sink();
                if crate::submodule::children::merge_child(ctx, entry.path, &mut sink)?.is_none() {
                    return Err(Error::unsupported("unpopulated submodule directory"));
                }
                if !include {
                    directories.extend_from_slice(b"warning: unable to rmdir '");
                    directories.extend_from_slice(entry.path);
                    directories.extend_from_slice(b"': Directory not empty\n");
                }
            } else if include {
                return Err(Error::unsupported("materializing submodule directory"));
            }
        } else if let Some(actual) = &disk {
            if !include {
                // Git leaves stat-dirty paths visible. Still prove the contents
                // before removing a stat-clean path, including racy entries.
                if !entry.flags.skip_worktree
                    && !entry.flags.intent_to_add
                    && entry.stat.matches(&actual.stat, policy)
                    && actual.mode & 0o170000 == 0o100000
                    && entry.mode & 0o170000 == 0o100000
                    && index::mode(actual, Some(entry.mode), policy)? == entry.mode
                    && !cleaner.would_convert(entry.path)?
                    && cleaner.read_raw_stat(entry.path, &mut data)?.as_ref() == Some(actual)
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
    let mut cleanup = Cleanup::plan(ctx, &base, rules, &tree, &protected)?;
    // A later cache-tree preflight may still require a clean refusal.
    cleanup.warnings.append(&mut directories);
    updates.force_write = conversion.is_some();
    if conversion.is_none() && updates.is_empty() && cleanup.names.is_empty() {
        let held = LockedIndex::reserve(ctx, &base)?;
        patterns.verify(ctx)?;
        if let Some(trees) = pending {
            trees.objects.commit()?;
        }
        let finish = metadata.start()?;
        patterns.verify(ctx)?;
        finish.publish()?;
        held.release_submodule()?;
        warn_dirty(&cleanup.warnings, &dirty, &unmerged);
        return Ok(ExitStatus::Success);
    }
    index::preflight_racy(&base, &mut cleaner)?;
    drop(cleaner);
    let mut paths = Vec::with_capacity(changes.len());
    let mut observed = Vec::new();
    for (range, item, disk) in &changes {
        let path = RepoPath::new(names.get(range.clone()).ok_or_else(|| Error::corrupt("sparse checkout path"))?)?;
        if let Some(file) = disk {
            observed.push((path, *file));
        }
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
    cleanup.include(&mut plan, observed)?;
    let mut prepared = checkout_index::prepare(ctx, &store, &base, None, &plan)?;
    prepared.remember_outputs();
    let outputs = crate::restore::output_check(&plan, &[], false);
    // Ignored files are displaced without an index edit. A peer can recreate
    // their parent for an unrelated file, but must not take over a saved name.
    let ignored = cleanup
        .names
        .iter()
        .zip(&cleanup.before)
        .filter(|(_, file)| file.mode & 0o170000 != 0o040000)
        .map(|(name, _)| RepoPath::new(name))
        .collect::<Result<Vec<_>>>()?;
    let verify = |tree: &Worktree, written: &[_]| {
        patterns.verify(ctx)?;
        cleanup.verify_exclusions(ctx, tree, true)?;
        tree.verify_absent(&ignored)?;
        outputs(tree, written)
    };
    updates.updated_workdir = !changes.is_empty();
    updates.updated_skipworktree = true;
    let discard = prepared.cleanup_paths(&base, &plan, false, None, true);
    let mut written = Vec::new();
    let mut finish = None;
    let edit = || {
        for (range, _, before) in &changes {
            let path = RepoPath::new(names.get(range.clone()).ok_or_else(|| Error::corrupt("sparse checkout path"))?)?;
            if tree.stat(path)?.as_ref().map(|f| (f.mode, f.stat)) != before.as_ref().map(|f| (f.mode, f.stat)) {
                return Err(Error::invalid("worktree changed during sparse checkout"));
            }
        }
        cleanup.verify(&tree)?;
        patterns.verify(ctx)?;
        cleanup.verify_exclusions(ctx, &tree, false)?;
        cleanup.save(ctx, &mut tree, &plan)?;
        if let Some(trees) = pending {
            trees.objects.commit()?;
        }
        finish = Some(metadata.start()?);
        written = checkout_index::materialize(ctx, &store, prepared, &tree, &plan)?;
        verify(&tree, &written)?;
        Ok(plan.files.iter().zip(&written).map(|((path, _), &stat)| (path.as_bytes().to_vec(), stat)).collect())
    };
    let result = if conversion == Some(true) {
        updates.sparse_reset(ctx, base, |dir| !rules.includes(dir), edit)
    } else {
        let checked = LockedIndex::after_preflight(ctx, base)?.check(ctx, updates)?;
        checked.publish_sparse(ctx, cache, edit)
    };
    let installed = result.is_ok();
    let result = result.inspect_err(|_| discard(ctx, &tree, &written)).and_then(|()| {
        let finish = finish.ok_or_else(|| Error::invalid("missing sparse checkout transition"))?;
        // post-index-change ran after the last worktree check.
        verify(&tree, &written).and_then(|()| finish.publish()).inspect_err(|_| {
            eprintln!("warning: sparse index update was installed; inspect sparse settings before retrying");
        })
    });
    // Tracked-only evictions are byte-proven against the installed index.
    // A batch containing ignored inputs has no such backup on metadata failure.
    if installed && cleanup.names.is_empty() {
        let release = crate::restore::finish_inputs(&mut tree, true, Ok(()));
        result?;
        release?;
    } else {
        crate::restore::finish_inputs(&mut tree, true, result)?;
    }
    warn_dirty(&cleanup.warnings, &dirty, &unmerged);
    Ok(ExitStatus::Success)
}

fn warn_dirty(directories: &[u8], dirty: &[u8], unmerged: &[u8]) {
    let mut err = io::stderr().lock();
    let _ = err.write_all(directories);
    for (paths, reason) in [(dirty, "not up to date"), (unmerged, "unmerged")] {
        if !paths.is_empty() {
            let _ = writeln!(err, "warning: The following paths are {reason} and were left despite sparse patterns:");
            let _ = err.write_all(paths);
            let _ = writeln!(err);
        }
    }
    if !dirty.is_empty() || !unmerged.is_empty() {
        let _ = writeln!(err, "After fixing the above paths, you may want to run `git sparse-checkout reapply`.");
    }
}
