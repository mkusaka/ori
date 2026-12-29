use crate::{Context, effects, stage};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_diff::{ReadTrees, merge::Plan};
use fori_odb::ObjectStore;
use fori_work::{SnapshotAttributes, checkout::Smudge};

pub(super) fn sparse_conflicts<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    image: &fori_index::Image<H>,
    heads: [Id<H>; 2],
    options: &fori_diff::merge::Options<'_>,
) -> Result<Vec<Vec<u8>>> {
    let old = crate::revision::tree(objects, heads[0], &mut Vec::new())?;
    if image.extension(b"sdir").is_some()
        || !fori_diff::merge::staged_paths(&stage::Store(objects), old, image)?.is_empty()
    {
        return Err(Error::unsupported("sparse merge with staged changes or sparse index"));
    }
    let (merged, _) = super::integrate(ctx, objects, super::Input::Heads(heads, false), options)?;
    let mut cleaner = fori_work::Cleaner::new(&ctx.repo, image)?;
    let mut bytes = Vec::new();
    let mut dirty = Vec::new();
    for path in merged.plan.conflicts.keys() {
        let Some(entry) = image.cursor().get(path, 0)? else { continue };
        if entry.flags.assume_valid || entry.mode & 0o170000 != 0o100000 || cleaner.would_convert(path)? {
            return Err(Error::unsupported("special sparse merge entry"));
        }
        if cleaner.read_raw(path, &mut bytes)? && fori_core::hash_object(ObjectKind::Blob, &bytes)? != entry.id {
            dirty.push(path.clone());
        }
    }
    Ok(dirty)
}

pub(crate) fn index<H: HashKind>(ctx: &Context<'_>, image: &fori_index::Image<H>) -> Result<()> {
    checked_index(ctx, image, false)
}

pub(super) fn checked_index<H: HashKind>(ctx: &Context<'_>, image: &fori_index::Image<H>, pull: bool) -> Result<()> {
    effects::index::check_write_config(ctx)?;
    let config = &ctx.repo.config;
    if config.boolean("core.sparsecheckout", false)? || !pull && config.boolean("submodule.recurse", false)? {
        return Err(Error::unsupported("sparse or recursive checkout"));
    }
    if (cfg!(target_os = "macos") && !config.boolean("core.protecthfs", true)?)
        || !config.boolean("core.protectntfs", true)?
    {
        return Err(Error::unsupported("checkout relaxed filesystem protection"));
    }
    ctx.repo.policies()?;
    ctx.root()?;
    for slot in image.slots() {
        let entry = image.entry(slot)?;
        if entry.flags.skip_worktree || entry.flags.intent_to_add || entry.flags.assume_valid {
            return Err(Error::unsupported("checkout special index flags"));
        }
    }
    Ok(())
}

/// Look up attributes in the proposed tree without installing any objects.
pub(super) struct Proposed<'a, H: HashKind> {
    pub(super) objects: &'a ObjectStore<H>,
    pub(super) plan: Option<&'a Plan<H>>,
}
impl<H: HashKind> ReadTrees<H> for Proposed<'_, H> {
    fn read_tree(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        if let Some(bytes) = self.plan.and_then(|p| p.trees.get(&id)) {
            out.clear();
            out.extend_from_slice(bytes);
            return Ok(());
        }
        stage::Store(self.objects).read_tree(id, out)
    }
}

pub(crate) fn target<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    old: Id<H>,
    new: Id<H>,
    plan: Option<&Plan<H>>,
) -> Result<()> {
    inspect(ctx, objects, old, new, plan).map(|_| ())
}

/// Only tracked regular-file edits can be deferred without hiding an
/// intermediate untracked obstruction, type change or conversion.
pub(crate) fn inspect<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    old: Id<H>,
    new: Id<H>,
    plan: Option<&Plan<H>>,
) -> Result<bool> {
    inspect_with(ctx, objects, old, new, plan, |_| Ok(()))
}

/// New paths on the initial rebase checkout can collide with user files.
/// In that case let checkout decide *before* publishing any replay object,
/// even if a later pick would remove the obstructed path again.
pub(crate) fn detach<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    old: Id<H>,
    new: Id<H>,
    plan: &Plan<H>,
) -> Result<bool> {
    let mut obstruction = false;
    let mut work = None;
    inspect_with(ctx, objects, old, new, Some(plan), |name| {
        if !obstruction {
            let path = fori_core::RepoPath::new(name)?;
            let work = match &work {
                Some(tree) => tree,
                None => work.insert(fori_work::checkout::Worktree::open(ctx.root()?, &ctx.repo.config)?),
            };
            obstruction = work.blocker(path)?.is_some() || work.stat(path)?.is_some();
        }
        Ok(())
    })?;
    Ok(obstruction)
}

fn inspect_with<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    old: Id<H>,
    new: Id<H>,
    plan: Option<&Plan<H>>,
    mut added: impl FnMut(&[u8]) -> Result<()>,
) -> Result<bool> {
    let mut plain = true;
    let source = Proposed { objects, plan };
    let mut attrs = SnapshotAttributes::from_tree(&ctx.repo, new, |id, buf| {
        if let Some(plan) = plan {
            for (kind, items) in [(ObjectKind::Tree, &plan.trees), (ObjectKind::Blob, &plan.blobs)] {
                if let Some(bytes) = items.get(id) {
                    buf.clear();
                    buf.extend_from_slice(bytes);
                    return Ok(kind);
                }
            }
        }
        objects.read(id, buf)
    })?;
    let conversion = &ctx.repo.policies()?.conversion;
    let mut work = None;
    let mut removed_links = std::collections::BTreeSet::new();
    fori_diff::tree_to_tree(&source, Some(old), Some(new), |change| {
        // The tree walk emits a gitlink deletion before the new directory's
        // leaves. Check the old directory before merge publishes any state.
        if change.after.is_none() && change.before.is_some_and(|old| old.mode == 0o160000) {
            removed_links.insert(change.path.to_vec());
        }
        if let Some(item) = change.after {
            if change.before.is_none() {
                added(change.path)?;
            }
            plain &= change.before.is_some_and(|old| old.mode == item.mode)
                && item.mode & 0o170000 == 0o100000
                && change.path.rsplit(|b| *b == b'/').next() != Some(b".gitattributes");
            let replaced = if item.mode != 0o160000 && change.before.is_some_and(|old| old.mode == 0o160000) {
                Some(change.path)
            } else if !removed_links.is_empty() {
                memchr::memchr_iter(b'/', change.path)
                    .filter_map(|i| change.path.get(..i))
                    .find(|parent| removed_links.contains(*parent))
            } else {
                None
            };
            if let Some(replaced) = replaced {
                let path = fori_core::RepoPath::new(replaced)?;
                let work = match &work {
                    Some(tree) => tree,
                    None => work.insert(fori_work::checkout::Worktree::open(ctx.root()?, &ctx.repo.config)?),
                };
                if work.stat(path)?.is_some_and(|s| s.mode & 0o170000 == 0o040000)
                    && !work.vacant_after(path, |_| false)?
                {
                    return Err(Error::unsupported("checkout over populated submodule"));
                }
            }
            match item.mode & 0o170000 {
                0o100000 => {
                    let attr = attrs.query(change.path, false)?;
                    plain &= Smudge::select(&attr, conversion)?.is_none()
                        && matches!(
                            attr.get(b"filter"),
                            fori_repo::Attribute::Unspecified | fori_repo::Attribute::Unset
                        );
                }
                0o120000 | 0o160000 => (),
                _ => return Err(Error::unsupported("checkout file mode")),
            }
        } else {
            plain = false;
        }
        Ok(())
    })?;
    Ok(plain)
}
