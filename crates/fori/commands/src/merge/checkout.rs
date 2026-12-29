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
    pub(crate) fn stage(self, ctx: &Context<'_>, updates: &mut Updates<H>) -> Result<bool> {
        for (path, stages) in &self.plan.conflicts {
            for (stage, item) in (1..=3).zip(stages) {
                if let Some(item) = item {
                    updates
                        .push(path, Action::Stage(stage, item.id, item.mode, Default::default(), Default::default()));
                }
            }
        }
        // Splicing stages invalidates affected cache-tree entries, retaining
        // the invalid root and unaffected subtrees like unpack-trees.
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
