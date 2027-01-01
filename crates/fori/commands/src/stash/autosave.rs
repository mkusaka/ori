//! checkout -m retries a refused two-tree transition under a recoverable
//! autostash. Do not move HEAD until the merge and stash handling finish.
use super::{apply, create, save};
use crate::{
    Context, ExitStatus, checkout_index,
    effects::refs,
    merge, revision,
    stage::{Snapshot, Store},
    switch::{Ignored, Operation, transition},
};
use fori_core::{Error, HashKind, Id, Result};
use fori_odb::ObjectStore;
use fori_refs::{Change, Edit, Expected, Follow, RefName, RefStore};
use std::{ffi::OsString, os::unix::ffi::OsStringExt};

pub(crate) fn switch_with_local<H: HashKind>(
    ctx: &mut Context<'_>,
    store: &dyn RefStore<H>,
    objects: &ObjectStore<H>,
    old: Id<H>,
    target: Id<H>,
    options: fori_diff::merge::Options<'_>,
    reset: Option<Ignored>,
) -> Result<Option<bool>> {
    let name = RefName::new(b"CHECKOUT_AUTOSTASH_HEAD")?;
    if let Some(id) = store.resolve(name)?.id {
        return Err(super::Recovery::pending("CHECKOUT_AUTOSTASH_HEAD", id));
    }
    let labels = options.labels;
    let snapshot = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    merge::preflight::checked_index(ctx, &snapshot.index, false)?;
    checkout_index::preflight_tree(ctx, objects, old)?;
    checkout_index::preflight_tree(ctx, objects, target)?;
    let mut cleaner =
        fori_work::Cleaner::with_blobs(&ctx.repo, &snapshot.index, |id, buf| objects.read(id, buf).map(|_| ()))?;
    for slot in snapshot.index.slots() {
        let path = snapshot.index.entry(slot)?.path;
        let attrs = cleaner.checkout_attributes(path)?;
        if matches!(attrs.get(b"merge"), fori_repo::Attribute::Value(_))
            || matches!(attrs.get(b"conflict-marker-size"), fori_repo::Attribute::Value(_))
        {
            return Err(Error::unsupported("custom checkout merge attributes"));
        }
    }
    let message = [b"autostash while switching to '".as_slice(), labels[1], b"'"].concat();
    let mut captured = None;
    let status = create(ctx, store, false, &[OsString::from_vec(message.clone())], Some(&mut captured))?;
    let Some(captured) = captured.filter(|_| status == ExitStatus::Success) else { return Ok(None) };
    let id = captured.id;
    let saved = revision::tree(objects, id, &mut Vec::new())?;
    let (result, _) = merge::integrate(ctx, objects, merge::Input::Trees([old, target, saved]), &options)?;
    merge::preflight::target(ctx, objects, target, result.root, Some(&result.plan))?;
    if !snapshot.unchanged(&ctx.repo.layout.index_file) {
        return Err(Error::invalid("index changed while stashing"));
    }
    let edit =
        Edit { name, expected: Expected::Missing, follow: Follow::NoDeref, change: Change::Set(id), message: b"" };
    refs::publish(ctx, store, &[edit], false)
        .inspect_err(|_| super::Recovery::published(store, name, id, "CHECKOUT_AUTOSTASH_HEAD"))?;
    let recovery = super::Recovery::new("CHECKOUT_AUTOSTASH_HEAD", id);
    // A directory refusal survives the save, even if a peer has since moved the obstruction.
    let Some(ignored) = reset else {
        crate::switch::refresh_refused(ctx, objects, snapshot, Operation::DiscardTracked)?;
        return Err(Error::invalid("could not reset --hard"));
    };
    if !captured.discard(ctx, objects, old, &|ctx| super::check_marker(ctx, name, id))? {
        return Err(Error::invalid("checkout failed; changes saved in CHECKOUT_AUTOSTASH_HEAD"));
    }
    let switched = transition(ctx, objects, Some(old), target, (Operation::Switch, ignored), true)?;
    // An untracked obstruction can survive the retry. HEAD did not move:
    // reapply to the original tree, never publish the refused target.
    let (target, result) = if switched {
        (target, result)
    } else {
        let (restore, _) = merge::integrate(ctx, objects, merge::Input::Trees([old, old, saved]), &options)?;
        (old, restore)
    };
    let clean = merge::checkout::publish(ctx, objects, target, &result, labels)? && result.plan.clean();
    if clean {
        apply::unstage(ctx, &Store(objects), target)?;
        eprintln!("Applied autostash.");
    } else {
        save(ctx, store, id, &message)?;
        super::autostash_conflict();
    }
    refs::publish(
        ctx,
        store,
        &[Edit { name, expected: Expected::Id(id), follow: Follow::NoDeref, change: Change::Delete, message: b"" }],
        false,
    )?;
    recovery.done();
    Ok(switched.then_some(!clean))
}
