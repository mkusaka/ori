use crate::{
    Context,
    effects::index::{Action, Updates},
    stage, switch,
};
use fori_core::{Error, HashKind, Id, Result};
use fori_diff::merge::{Merged, Plan, staged_paths};
use fori_odb::ObjectStore;

/// The worktree receives the marker tree, but the same index publication
/// must replace conflicted paths with their original numbered stages.
pub(crate) struct Overlay<'a, H: HashKind> {
    ours: Id<H>,
    plan: &'a Plan<H>,
    root: Id<H>,
    objects: &'a ObjectStore<H>,
    labels: Option<[&'a [u8]; 3]>,
    stage_two: bool,
    pub(crate) strategy: bool,
}
impl<H: HashKind> Overlay<'_, H> {
    pub(crate) fn check(&self, trees: &stage::Materialize<'_, H>, image: &fori_index::Image<H>) -> Result<()> {
        if !staged_paths(trees, self.ours, image)?.is_empty() {
            return Err(Error::invalid("local changes would be overwritten by merge"));
        }
        Ok(())
    }
    pub(crate) fn target(
        &self,
        trees: &stage::Materialize<'_, H>,
        tree: Option<Id<H>>,
    ) -> Result<crate::restore::Leaves<H>> {
        let source = super::preflight::Proposed { trees, plan: self.labels.is_none().then_some(self.plan) };
        if self.stage_two {
            // Octopus runs merge-one-file against stage two, not ort's marker blob.
            let mut leaves = crate::restore::Leaves::default();
            crate::read_tree::unpack(&source, tree, |path, item| {
                leaves.push(path, self.plan.conflicts.get(path).and_then(|stages| stages[1]).unwrap_or(item));
                Ok(())
            })?;
            return Ok(leaves);
        }
        crate::restore::Leaves::read(&source, tree)
    }
    pub(crate) fn attributes(&self, destination: Option<Id<H>>) -> Option<Id<H>> {
        if self.labels.is_none() { Some(self.ours) } else { destination }
    }
    pub(crate) fn needs_local_inputs(&self) -> bool {
        self.stage_two
    }

    pub(crate) fn installed(&self) -> bool {
        self.labels.is_some()
    }
    pub(crate) fn conflict_free(&self) -> bool {
        self.plan.conflicts.is_empty()
    }
    pub(crate) fn replaces(&self, path: &[u8]) -> bool {
        self.plan.conflicts.contains_key(path)
    }
    /// Use the cache from the target tree walk, not the pre-merge index:
    /// clean directories may have been added by the other side. Checkout
    /// only offers it when all other entries match the materialized tree.
    pub(crate) fn cache(&self, payload: &[u8], count: usize) -> Result<Option<Vec<u8>>> {
        if self.labels.is_none() || self.plan.conflicts.is_empty() {
            return Ok(None);
        }
        let mut tree = fori_index::Index::<H>::checkout_cache(payload, count, self.root)?;
        for path in self.plan.conflicts.keys() {
            tree.invalidate(path);
        }
        let mut out = Vec::new();
        tree.encode(&mut out)?;
        Ok(Some(out))
    }
    pub(crate) fn stage(self, ctx: &Context<'_>, updates: &mut Updates<H>) -> Result<bool> {
        // The failed write-tree before merge-index removes the cache tree.
        updates.discard_tree |= self.stage_two;
        for (path, stages) in &self.plan.conflicts {
            for (stage, item) in (1..=3).zip(stages) {
                if let Some(item) = item {
                    updates
                        .push(path, Action::Stage(stage, item.id, item.mode, Default::default(), Default::default()));
                }
            }
        }
        // An automatic merge-resolve leaves the merged blobs in the index,
        // not a persisted tree or an AUTO_MERGE reference.
        let Some(labels) = self.labels else { return Ok(false) };
        crate::effects::sequence::auto_merge(ctx, self.objects, self.root, (!self.plan.clean()).then_some(labels))?;
        Ok(self.plan.conflicts.is_empty())
    }
}

pub(crate) fn publish<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    ours: Id<H>,
    merged: &Merged<H>,
    labels: [&[u8]; 3],
) -> Result<bool> {
    super::preflight::target(ctx, objects, ours, merged.root, Some(&merged.plan))?;
    super::install(objects, &merged.plan)?;
    installed(ctx, objects, ours, merged, labels)
}

pub(crate) fn automatic<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    ours: Id<H>,
    merged: &mut Merged<H>,
    stages: std::collections::BTreeMap<Vec<u8>, fori_diff::merge::Stages<H>>,
) -> Result<bool> {
    if !merged.plan.clean() {
        return Err(Error::unsupported("automatic merge with conflicts"));
    }
    super::preflight::target(ctx, objects, ours, merged.root, Some(&merged.plan))?;
    check_attributes(ctx, objects, ours, merged)?;
    for (id, bytes) in &merged.plan.blobs {
        if objects.write(fori_core::ObjectKind::Blob, bytes)? != *id {
            return Err(Error::corrupt("merge blob id mismatch"));
        }
    }
    merged.plan.conflicts = stages;
    staged(ctx, objects, ours, merged, false)
}

// A private destination tree cannot supply attributes from disk.
pub(super) fn check_attributes<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    ours: Id<H>,
    merged: &Merged<H>,
) -> Result<()> {
    let source =
        super::preflight::Proposed { trees: &stage::Store(objects).materialize(ctx)?, plan: Some(&merged.plan) };
    fori_diff::tree_to_tree(&source, Some(ours), Some(merged.root), |change| {
        if change.path.rsplit(|b| *b == b'/').next() == Some(b".gitattributes") {
            return Err(Error::unsupported("automatic merge changes attributes"));
        }
        Ok(())
    })
}

pub(super) fn staged<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    ours: Id<H>,
    merged: &Merged<H>,
    stage_two: bool,
) -> Result<bool> {
    let overlay =
        Overlay { objects, ours, plan: &merged.plan, root: merged.root, labels: None, stage_two, strategy: false };
    switch::transition_with(
        ctx,
        objects,
        Some(ours),
        merged.root,
        (switch::Operation::Integrate, switch::Ignored::Overwrite),
        true,
        Some(overlay),
    )
}

pub(crate) fn installed<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    ours: Id<H>,
    merged: &Merged<H>,
    labels: [&[u8]; 3],
) -> Result<bool> {
    install_with(ctx, objects, ours, merged, labels, false)
}

pub(super) fn install_with<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    ours: Id<H>,
    merged: &Merged<H>,
    labels: [&[u8]; 3],
    strategy: bool,
) -> Result<bool> {
    let overlay = Overlay {
        objects,
        ours,
        plan: &merged.plan,
        root: merged.root,
        labels: Some(labels),
        stage_two: false,
        strategy,
    };
    switch::transition_with(
        ctx,
        objects,
        Some(ours),
        merged.root,
        (switch::Operation::Integrate, switch::Ignored::Overwrite),
        true,
        Some(overlay),
    )
}
