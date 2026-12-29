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
    labels: [&'a [u8]; 3],
}
impl<H: HashKind> Overlay<'_, H> {
    pub(crate) fn check(&self, objects: &ObjectStore<H>, image: &fori_index::Image<H>) -> Result<()> {
        if !staged_paths(&stage::Store(objects), self.ours, image)?.is_empty() {
            return Err(Error::invalid("local changes would be overwritten by merge"));
        }
        Ok(())
    }
    pub(crate) fn replaces(&self, path: &[u8]) -> bool {
        self.plan.conflicts.contains_key(path)
    }
    /// Use the cache from the target tree walk, not the pre-merge index:
    /// clean directories may have been added by the other side. Checkout
    /// only offers it when all other entries match the materialized tree.
    pub(crate) fn cache(&self, payload: &[u8], count: usize) -> Result<Option<Vec<u8>>> {
        if self.plan.conflicts.is_empty() {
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
        for (path, stages) in &self.plan.conflicts {
            for (stage, item) in (1..=3).zip(stages) {
                if let Some(item) = item {
                    updates
                        .push(path, Action::Stage(stage, item.id, item.mode, Default::default(), Default::default()));
                }
            }
        }
        crate::effects::sequence::auto_merge(ctx, self.root, (!self.plan.clean()).then_some(self.labels))?;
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

pub(crate) fn installed<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    ours: Id<H>,
    merged: &Merged<H>,
    labels: [&[u8]; 3],
) -> Result<bool> {
    let overlay = Overlay { ours, plan: &merged.plan, root: merged.root, labels };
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
