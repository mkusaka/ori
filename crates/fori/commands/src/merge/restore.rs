//! Plan the restoration against the *future* reset tree before giving up
//! the autostash reference. An abort must not merge into the conflict tree.
use crate::{Context, effects::refs, revision, stage, stash};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_diff::merge::Merged;
use fori_odb::ObjectStore;
use fori_refs::{Change, Edit, Expected, Follow, RefName, RefStore};

const LABELS: [&[u8]; 3] = [b"Stash base", b"Updated upstream", b"Stashed changes"];

pub(crate) struct Restore<H: HashKind> {
    id: Id<H>,
    target: Id<H>,
    merged: Merged<H>,
}
impl<H: HashKind> Restore<H> {
    pub(crate) fn plan(ctx: &Context<'_>, objects: &ObjectStore<H>, id: Id<H>, target: Id<H>) -> Result<Self> {
        crate::pull::autostash::check(ctx)?;
        let mut raw = Vec::new();
        if objects.read(&id, &mut raw)? != ObjectKind::Commit {
            return Err(Error::invalid("invalid autostash"));
        }
        let stash = fori_history::Commit::<H>::parse(&raw)?;
        let mut parents = stash.parents();
        let (Some(head), Some(_), None) = (parents.next(), parents.next(), parents.next()) else {
            return Err(Error::invalid("invalid autostash parents"));
        };
        let base = revision::tree(objects, head, &mut Vec::new())?;
        let options = fori_diff::merge::Options { labels: LABELS, ..super::settings(&ctx.repo.config)? };
        let (merged, _) = super::integrate(ctx, objects, super::Input::Trees([base, target, stash.tree]), &options)?;
        super::preflight::target(ctx, objects, target, merged.root, Some(&merged.plan))?;
        Ok(Self { id, target, merged })
    }
    pub(super) fn detach(&self, ctx: &Context<'_>, store: &dyn RefStore<H>) -> Result<()> {
        let edit = Edit {
            name: RefName::new(b"MERGE_AUTOSTASH")?,
            expected: Expected::Id(self.id),
            change: Change::Delete,
            follow: Follow::NoDeref,
            message: b"",
        };
        refs::publish(ctx, store, &[edit], false)
    }
    pub(crate) fn from_ref(
        ctx: &Context<'_>,
        objects: &ObjectStore<H>,
        store: &dyn RefStore<H>,
        target: Id<H>,
    ) -> Result<()> {
        let id = store
            .resolve(RefName::new(b"MERGE_AUTOSTASH")?)?
            .id
            .ok_or_else(|| Error::invalid("autostash disappeared"))?;
        let restore = Self::plan(ctx, objects, id, target)?;
        restore.apply(ctx, objects, store)?;
        restore.detach(ctx, store)
    }
    pub(crate) fn apply(&self, ctx: &Context<'_>, objects: &ObjectStore<H>, store: &dyn RefStore<H>) -> Result<()> {
        super::install(objects, &self.merged.plan)?;
        if super::checkout::installed(ctx, objects, self.target, &self.merged, LABELS)? && self.merged.plan.clean() {
            stash::apply::unstage(ctx, &stage::Store(objects), self.target)?;
            eprintln!("Applied autostash.");
        } else {
            stash::save(ctx, store, self.id, b"autostash")?;
            eprintln!(
                "Applying autostash resulted in conflicts.\nYour changes are safe in the stash.\nYou can run \"git stash pop\" or \"git stash drop\" at any time."
            );
        }
        Ok(())
    }
}
