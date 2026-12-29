//! A clean content merge still passes through stages 1, 2 and 3. Resolving
//! those stages, rather than treating it as a fast-forward, records REUC.
use crate::{
    Context,
    effects::index::{Action, LockedIndex, Updates},
    merge, read_tree,
    stage::{Snapshot, Store},
};
use fori_core::{Error, HashKind, Id, Result};
use fori_diff::{
    Item,
    merge::{Merged, Stages},
};
use fori_odb::ObjectStore;
use fori_work::Cleaner;
use std::collections::BTreeMap;

pub(super) fn apply<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    trees: [Id<H>; 3],
    mut merged: Merged<H>,
) -> Result<bool> {
    let [_, ours, _] = trees;
    let mut paths = BTreeMap::new();
    for msg in &merged.plan.messages {
        let [path] = msg.paths.as_slice() else { return Err(Error::unsupported("multi-path automatic merge")) };
        paths.insert(path.clone(), Stages::<H>::default());
    }
    for (n, id) in trees.into_iter().enumerate() {
        read_tree::unpack(&Store(objects), Some(id), |path, item| {
            if let Some(stages) = paths.get_mut(path) {
                let slot = stages.get_mut(n).ok_or_else(|| Error::invalid("invalid merge stage"))?;
                *slot = Some(item);
            }
            Ok(())
        })?;
    }
    for (path, stages) in &paths {
        let [Some(base), Some(left), Some(right)] = stages else {
            return Err(Error::unsupported("automatic merge with missing stage"));
        };
        if !matches!(left.mode, 0o100644 | 0o100755) || right.mode != left.mode || base.mode != left.mode {
            return Err(Error::unsupported("automatic merge mode change"));
        }
        let Some(Some(result)) = merged.plan.checkout.get(path) else {
            return Err(Error::unsupported("automatic merge without a changed leaf"));
        };
        if result.mode != left.mode || !merged.plan.blobs.contains_key(&result.id) {
            return Err(Error::unsupported("automatic merge with reused content"));
        }
    }
    let empty = fori_index::Image::<H>::empty();
    let mut work = Cleaner::new(&ctx.repo, &empty)?;
    let mut body = Vec::new();
    if !merge::checkout::automatic(ctx, objects, ours, &mut merged, paths)? {
        return Ok(false);
    }
    let image = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let mut cursor = image.index.cursor();
    let mut updates = Updates::for_image(&image);
    // The failed write-tree preceding merge-index drops the cache-tree.
    updates.discard_tree = true;
    for (path, stages) in &merged.plan.conflicts {
        for (stage, expected) in (1..=3).zip(stages) {
            if cursor.get(path, stage)?.map(|e| Item { id: e.id, mode: e.mode }) != *expected {
                return Err(Error::invalid("index changed during automatic merge"));
            }
        }
        let item =
            merged.plan.checkout.get(path).copied().flatten().ok_or_else(|| Error::invalid("missing merge result"))?;
        // Do not cache a concurrent editor's stat against the merged blob.
        // Converted files are left for the next normal index refresh.
        let stat = work
            .read_raw_stat(path, &mut body)?
            .filter(|s| {
                s.mode & 0o170000 == 0o100000
                    && (s.mode & 0o100) == (item.mode & 0o100)
                    && merged.plan.blobs.get(&item.id) == Some(&body)
            })
            .map(|s| s.stat)
            .unwrap_or_default();
        updates.push(path, Action::Stage(0, item.id, item.mode, stat, Default::default()));
    }
    LockedIndex::after_preflight(ctx, image)?.check(ctx, updates)?.publish(ctx)?;
    Ok(true)
}
