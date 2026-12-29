use crate::{Context, effects, stage};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_diff::{ReadTrees, merge::Plan};
use fori_odb::ObjectStore;
use fori_work::{SnapshotAttributes, checkout::Smudge};

pub(crate) fn index<H: HashKind>(ctx: &Context<'_>, image: &fori_index::Image<H>) -> Result<()> {
    effects::index::check_write_config(ctx)?;
    let config = &ctx.repo.config;
    if config.boolean("core.sparsecheckout", false)? || config.boolean("submodule.recurse", false)? {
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
struct Proposed<'a, H: HashKind> {
    objects: &'a ObjectStore<H>,
    plan: Option<&'a Plan<H>>,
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
    fori_diff::tree_to_tree(&source, Some(old), Some(new), |change| {
        if let Some(item) = change.after {
            plain &= change.before.is_some_and(|old| old.mode == item.mode)
                && item.mode & 0o170000 == 0o100000
                && change.path.rsplit(|b| *b == b'/').next() != Some(b".gitattributes");
            if item.mode != 0o160000 && change.before.is_some_and(|old| old.mode == 0o160000) {
                let path = fori_core::RepoPath::new(change.path)?;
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
