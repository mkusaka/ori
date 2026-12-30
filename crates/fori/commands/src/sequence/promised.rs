//! Keep promised content private until the executable prefix has passed preflight.
use super::{Action, Replay, plan};
use crate::{
    Context,
    effects::claim::Claimed,
    prune_packed::Stamp,
    revision, stage,
    transfer::{promisor, receive},
};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_history::Commit;
use fori_odb::{ObjectStore, ReceivedPack, StoreOptions};
use fori_refs::RefName;
use std::collections::HashMap;

pub(super) struct Inputs<H: HashKind> {
    pub objects: ObjectStore<H>,
    packs: Vec<ReceivedPack<H>>,
    scratch: Claimed,
}

impl<H: HashKind> Inputs<H> {
    pub(super) fn enabled(ctx: &Context<'_>) -> Result<bool> {
        Ok(crate::submodule::children::partial(&ctx.repo) && crate::fsck::has_promisor(ctx)?)
    }

    pub(super) fn prepare(
        ctx: &Context<'_>,
        machine: &Replay<'_, H>,
        ours: Id<H>,
        source: Id<H>,
    ) -> Result<Option<Self>> {
        if !Self::enabled(ctx)? {
            return Ok(None);
        }
        let objects = machine.objects;
        let mut raw = Vec::new();
        if objects.read(&source, &mut raw)? != ObjectKind::Commit {
            return Err(Error::invalid("expected commit"));
        }
        let mut inputs = None;
        Self::extend(&mut inputs, ctx, machine, ours, &Commit::parse(&raw)?, None)?;
        Ok(inputs)
    }

    pub(super) fn extend(
        inputs: &mut Option<Self>,
        ctx: &Context<'_>,
        machine: &Replay<'_, H>,
        ours: Id<H>,
        commit: &Commit<'_, H>,
        pending: Option<&fori_diff::merge::Plan<H>>,
    ) -> Result<()> {
        let objects = inputs.as_ref().map_or(machine.objects, |i| &i.objects);
        let Some(parent) = plan::parent(machine.opts.mainline, commit)? else { return Ok(()) };
        let parent = revision::tree(objects, parent, &mut Vec::new())?;
        let (base, theirs) = match machine.action {
            Action::Pick => (parent, commit.tree),
            Action::Revert => (commit.tree, parent),
        };
        if base == ours || base == theirs || ours == theirs {
            return Ok(());
        }
        let trees =
            crate::merge::preflight::Proposed { trees: &stage::Store(objects).materialize(ctx)?, plan: pending };
        let mut wants = content_merges(&trees, base, ours, theirs)?;
        if let Some(plan) = pending {
            // Locally merged blobs may never have existed on the remote.
            wants.retain(|id| !plan.blobs.contains_key(id));
        }
        let missing = promisor::missing(objects, wants)?;
        if missing.is_empty() {
            return Ok(());
        }
        let staged = if let Some(staged) = inputs {
            staged.scratch.directory_handle()?;
            staged
        } else {
            let scratch = Claimed::scratch(ctx.repo.layout.worktree.as_deref())?;
            scratch.packs()?;
            let options = StoreOptions {
                alternates: machine.objects.dirs().map(std::path::Path::to_owned).collect(),
                ..Default::default()
            };
            let objects = ObjectStore::open(scratch.path(), &options)?;
            inputs.insert(Self { objects, packs: Vec::new(), scratch })
        };
        // A configured upload helper can edit the checkout or the stopped operation.
        let observe = || -> Result<_> {
            let layout = &ctx.repo.layout;
            let files = [
                "MERGE_MSG",
                "SQUASH_MSG",
                "COMMIT_EDITMSG",
                "MERGE_MODE",
                "MERGE_LABELS",
                "sequencer/head",
                "sequencer/opts",
                "sequencer/todo",
                "sequencer/abort-safety",
            ]
            .into_iter()
            .map(|name| Stamp::get(&layout.git_dir.join(name)))
            .collect::<Result<Vec<_>>>()?;
            let heads = ["HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "AUTO_MERGE", "REBASE_HEAD", "MERGE_HEAD"]
                .into_iter()
                .map(|name| machine.refs.read(RefName::new(name.as_bytes())?))
                .collect::<Result<Vec<_>>>()?;
            Ok((machine.refs.resolve(RefName::new(b"HEAD")?)?, Stamp::get(&layout.index_file)?, files, heads))
        };
        let before = observe()?;
        let mut pack = promisor::download(ctx, &staged.objects, missing)?
            .ok_or_else(|| Error::invalid("missing promised replay inputs"))?;
        if observe()? != before {
            return Err(Error::invalid("replay state changed while fetching missing objects"));
        }
        staged.scratch.directory_handle()?;
        // Live maintenance cannot reach the private store. Release its keep descriptor now.
        drop(pack.guard.take());
        staged.packs.push(pack);
        Ok(())
    }

    pub(super) fn install(&self, ctx: &Context<'_>, store: &ObjectStore<H>) -> Result<ObjectStore<H>> {
        let mut options = receive::options::<H>(ctx, false)?;
        options.missing_blobs();
        for pack in &self.packs {
            self.scratch.directory_handle()?;
            let path = self.scratch.path().join("pack").join(format!("pack-{}.pack", pack.checksum));
            receive::install_staged(&options, store, pack, &path)?;
        }
        ctx.objects::<H>()
    }
}

// Like merge-ort's prefetch_for_content_merges, skip one-sided changes,
// identical results and mode-only changes. Never walk intermediate upstream trees.
fn content_merges<H: HashKind>(
    trees: &impl fori_diff::ReadTrees<H>,
    base: Id<H>,
    ours: Id<H>,
    theirs: Id<H>,
) -> Result<Vec<Id<H>>> {
    let mut incoming = HashMap::new();
    fori_diff::tree_to_tree(trees, Some(base), Some(theirs), |change| {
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
    fori_diff::tree_to_tree(trees, Some(base), Some(ours), |change| {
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
