//! Keep promised content private until the complete pick has passed preflight.
use super::{Action, Replay, plan};
use crate::{
    Context,
    effects::claim::Claimed,
    revision, stage,
    transfer::{promisor, receive},
};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_history::Commit;
use fori_odb::{ObjectStore, ReceivedPack, StoreOptions};
use std::collections::HashMap;

pub(super) struct Inputs<H: HashKind> {
    pub objects: ObjectStore<H>,
    pack: ReceivedPack<H>,
    scratch: Claimed,
}

impl<H: HashKind> Inputs<H> {
    pub(super) fn prepare(
        ctx: &Context<'_>,
        machine: &Replay<'_, H>,
        ours: Id<H>,
        source: Id<H>,
    ) -> Result<Option<Self>> {
        if !crate::submodule::children::partial(&ctx.repo) || !crate::fsck::has_promisor(ctx)? {
            return Ok(None);
        }
        let objects = machine.objects;
        let mut raw = Vec::new();
        if objects.read(&source, &mut raw)? != ObjectKind::Commit {
            return Err(Error::invalid("expected commit"));
        }
        let commit = Commit::<H>::parse(&raw)?;
        let Some(parent) = plan::parent(machine.opts.mainline, &commit)? else { return Ok(None) };
        let parent = revision::tree(objects, parent, &mut Vec::new())?;
        let (base, theirs) = match machine.action {
            Action::Pick => (parent, commit.tree),
            Action::Revert => (commit.tree, parent),
        };
        if base == ours || base == theirs || ours == theirs {
            return Ok(None);
        }
        let wants = content_merges(objects, base, ours, theirs)?;
        let missing = promisor::missing(objects, wants)?;
        if missing.is_empty() {
            return Ok(None);
        }
        let scratch = Claimed::scratch(ctx.repo.layout.worktree.as_deref())?;
        scratch.packs()?;
        let options =
            StoreOptions { alternates: objects.dirs().map(std::path::Path::to_owned).collect(), ..Default::default() };
        let staged = ObjectStore::open(scratch.path(), &options)?;
        let pack = promisor::download(ctx, &staged, missing)?
            .ok_or_else(|| Error::invalid("missing promised replay inputs"))?;
        scratch.directory_handle()?;
        let objects = ObjectStore::open(scratch.path(), &options)?;
        Ok(Some(Self { objects, pack, scratch }))
    }

    pub(super) fn install(&self, ctx: &Context<'_>, store: &ObjectStore<H>) -> Result<ObjectStore<H>> {
        let mut options = receive::options::<H>(ctx, false)?;
        options.missing_blobs();
        self.scratch.directory_handle()?;
        let path = self.scratch.path().join("pack").join(format!("pack-{}.pack", self.pack.checksum));
        receive::install_staged(&options, store, &self.pack, &path)?;
        ctx.objects::<H>()
    }
}

// Like merge-ort's prefetch_for_content_merges, skip one-sided changes,
// identical results and mode-only changes. Never walk intermediate upstream trees.
fn content_merges<H: HashKind>(
    objects: &ObjectStore<H>,
    base: Id<H>,
    ours: Id<H>,
    theirs: Id<H>,
) -> Result<Vec<Id<H>>> {
    let trees = stage::Store(objects);
    let mut incoming = HashMap::new();
    fori_diff::tree_to_tree(&trees, Some(base), Some(theirs), |change| {
        if let Some(item) = change.after
            && matches!(item.mode, 0o100644 | 0o100755)
            && change.before.is_none_or(|old| old.id != item.id)
        {
            incoming.insert(change.path.to_vec(), item.id);
        }
        Ok(())
    })?;
    let mut ids = Vec::new();
    if incoming.is_empty() {
        return Ok(ids);
    }
    fori_diff::tree_to_tree(&trees, Some(base), Some(ours), |change| {
        if let Some(item) = change.after
            && matches!(item.mode, 0o100644 | 0o100755)
            && let Some(&other) = incoming.get(change.path)
            && item.id != other
            && change.before.is_none_or(|old| old.id != item.id)
        {
            ids.extend([item.id, other]);
            if let Some(old) = change.before.filter(|old| matches!(old.mode, 0o100644 | 0o100755)) {
                ids.push(old.id);
            }
        }
        Ok(())
    })?;
    Ok(ids)
}
