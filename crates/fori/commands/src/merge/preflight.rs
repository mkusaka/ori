use crate::{Context, effects, stage};
use fori_core::{Error, HashKind, Id, ObjectKind, RepoPath, Result};
use fori_diff::{ReadTrees, merge::Plan};
use fori_odb::ObjectStore;
use fori_work::{SnapshotAttributes, checkout::Smudge};

// A replacement cannot introduce or remove a sparse boundary. Both
// physical directory swaps and full-index skip-bit edits can carry it.
fn replacement<H: HashKind>(change: &fori_diff::Change<'_, H>) -> bool {
    matches!((change.before, change.after), (Some(a), Some(b)) if a.mode == b.mode && a.mode & 0o170000 == 0o100000)
}

pub(super) fn sparse_conflicts<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    image: &fori_index::Image<H>,
    old: Id<H>,
    merged: &fori_diff::merge::Merged<H>,
) -> Result<Vec<Vec<u8>>> {
    let mut cleaner = fori_work::Cleaner::new(&ctx.repo, image)?;
    let mut bytes = Vec::new();
    let mut dirty = Vec::new();
    let source = Proposed { trees: &stage::Store(objects).materialize(ctx)?, plan: Some(&merged.plan) };
    let mut paths: std::collections::BTreeSet<&[u8]> = merged.plan.conflicts.keys().map(Vec::as_slice).collect();
    let mut modified = Vec::new();
    fori_diff::tree_to_tree(&source, Some(old), Some(merged.root), |change| {
        if change.before.is_some() {
            modified.push(change.path.to_vec());
        }
        Ok(())
    })?;
    paths.extend(modified.iter().map(Vec::as_slice));
    for path in paths {
        let Some(entry) = image.cursor().get(path, 0)? else { continue };
        // A missing skipped directory is normal. Attribute conversion
        // requires an existing parent and only matters for present files.
        if entry.flags.skip_worktree && cleaner.stat_cached(path)?.is_none() {
            continue;
        }
        if entry.flags.assume_valid || entry.mode & 0o170000 != 0o100000 || cleaner.would_convert_observed(path)? {
            if merged.plan.conflicts.contains_key(path) {
                return Err(Error::unsupported("special sparse merge entry"));
            }
            continue;
        }
        if entry.flags.skip_worktree && !merged.plan.conflicts.contains_key(path) {
            continue;
        }
        if cleaner.read_raw(path, &mut bytes)? && fori_core::hash_object(ObjectKind::Blob, &bytes)? != entry.id {
            dirty.push(path.to_vec());
        }
    }
    if dirty.is_empty() {
        let rules = crate::sparse_checkout::Rules::open(ctx)?.ok_or_else(|| Error::invalid("missing sparse rules"))?;
        for (path, stages) in &merged.plan.conflicts {
            if !rules.includes(path)
                && (!stages.iter().all(|side| side.is_some_and(|item| item.mode & 0o170000 == 0o100000))
                    || image.cursor().get(path, 0)?.is_none())
            {
                return Err(Error::unsupported("structural conflict outside sparse patterns"));
            }
        }
        fori_diff::tree_to_tree(&source, Some(old), Some(merged.root), |change| {
            let gitlink = [change.before, change.after].into_iter().flatten().any(|item| item.mode == 0o160000);
            if !rules.includes_entry(change.path, gitlink)
                && !merged.plan.conflicts.contains_key(change.path)
                && !replacement(&change)
            {
                return Err(Error::unsupported("sparse merge changes an excluded path"));
            }
            Ok(())
        })?;
        check_paths(image, &rules, &mut cleaner, Some(ctx))?;
    }
    Ok(dirty)
}

pub(crate) fn sparse_paths<H: HashKind>(
    image: &fori_index::Image<H>,
    rules: &crate::sparse_checkout::Rules,
    cleaner: &mut fori_work::Cleaner<'_, H>,
) -> Result<()> {
    check_paths(image, rules, cleaner, None)
}

fn check_paths<H: HashKind>(
    image: &fori_index::Image<H>,
    rules: &crate::sparse_checkout::Rules,
    cleaner: &mut fori_work::Cleaner<'_, H>,
    merge: Option<&Context<'_>>,
) -> Result<()> {
    let sparse_index = image.extension(b"sdir").is_some();
    for slot in image.slots() {
        let entry = image.entry(slot)?;
        let path = entry.path.strip_suffix(b"/").unwrap_or(entry.path);
        let included = rules.includes_entry(entry.path, entry.mode == 0o160000);
        // The merge delta above excludes gitlink edits. Checkout retains a
        // populated child even when its directory is outside the patterns.
        if let Some(ctx) = merge
            && !sparse_index
            && !included
            && entry.mode == 0o160000
            && cleaner.stat_cached(path)?.is_some_and(|s| s.mode & 0o170000 == 0o040000)
            && crate::submodule::children::merge_child(ctx, path, &mut std::io::sink())?.is_some()
        {
            continue;
        }
        if sparse_index && entry.flags.skip_worktree && entry.mode != fori_diff::DIRECTORY
            || entry.flags.skip_worktree == included
            || entry.flags.skip_worktree && cleaner.stat_cached(path)?.is_some()
        {
            return Err(Error::unsupported("sparse checkout with stale skip bits"));
        }
    }
    Ok(())
}

pub(crate) fn index<H: HashKind>(ctx: &Context<'_>, image: &fori_index::Image<H>) -> Result<()> {
    if let Some(rules) = crate::sparse_checkout::Rules::open(ctx)? {
        sparse_merge(ctx, image)?;
        if image.extension(b"sdir").is_some()
            && (!ctx.repo.config.boolean("core.sparsecheckoutcone", false)?
                || ctx.repo.config.raw("core.fsmonitor").is_some())
        {
            return Err(Error::unsupported("sparse replay with monitor or non-cone rules"));
        }
        return sparse_paths(image, &rules, &mut fori_work::Cleaner::new(&ctx.repo, image)?);
    }
    checked_index(ctx, image, false)
}

pub(crate) fn checked_index<H: HashKind>(ctx: &Context<'_>, image: &fori_index::Image<H>, pull: bool) -> Result<()> {
    check(ctx, image, pull, false)
}

// Rehearse the sole local pick against the private fetch store. Longer series
// need a checked pending tree for each intermediate checkout.
pub(crate) fn sparse_rebase<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    before: Id<H>,
    next: Id<H>,
    rules: &crate::sparse_checkout::Rules,
) -> Result<()> {
    let mut buf = Vec::new();
    if objects.read(&before, &mut buf)? != ObjectKind::Commit {
        return Err(Error::corrupt("invalid pull tip"));
    }
    let local = fori_history::Commit::<H>::parse(&buf)?;
    let mut parents = local.parents();
    let parent = parents.next().ok_or_else(|| Error::unsupported("sparse root rebase"))?;
    if parents.next().is_some() || !crate::ranges::history(ctx, objects)?.is_ancestor(parent, next)? {
        return Err(Error::unsupported("sparse rebase requires one local commit"));
    }
    let base = crate::revision::tree(objects, parent, &mut Vec::new())?;
    let onto = crate::revision::tree(objects, next, &mut Vec::new())?;
    let snapshot = stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let mut cleaner = fori_work::Cleaner::new(&ctx.repo, &snapshot.index)?;
    fori_diff::tree_to_tree(&stage::Store(objects), Some(base), Some(local.tree), |change| {
        if !replacement(&change) || !rules.includes(change.path) || cleaner.would_convert_observed(change.path)? {
            return Err(Error::unsupported("structural, filtered or excluded local rebase edit"));
        }
        Ok(())
    })?;
    let mut replay = super::replay_trees(&ctx.repo, objects, &snapshot.index, local.tree)?;
    let result = replay([base, onto, local.tree], &super::settings(&ctx.repo.config)?, &Plan::default())?;
    if !result.plan.clean()
        || !result.plan.blobs.is_empty()
        || detach(ctx, objects, local.tree, onto, &result.plan)?.is_none()
    {
        return Err(Error::unsupported("sparse rebase conflict or obstruction"));
    }
    target(ctx, objects, onto, result.root, Some(&result.plan))?;
    target(ctx, objects, local.tree, result.root, Some(&result.plan))
}

// Fetch still owns a private object store here. Do not publish a tip that needs
// a sparse boundary change or a checkout of a nested repository.
pub(crate) fn sparse_pull<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    old: Id<H>,
    new: Id<H>,
    rules: &crate::sparse_checkout::Rules,
) -> Result<()> {
    let source = stage::Store(objects).materialize(ctx)?;
    let snapshot = stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    if !fori_diff::merge::staged_paths(&source, old, &snapshot.index)?.is_empty() {
        return Err(Error::unsupported("sparse pull with staged changes"));
    }
    let work = fori_work::checkout::Worktree::open(ctx.root()?, &ctx.repo.config)?;
    if snapshot.index.extension(b"sdir").is_some()
        && crate::switch::sparse_target(ctx, objects, &work, &snapshot, new, None)?.is_none()
    {
        return Err(Error::unsupported("pull changes a sparse boundary"));
    }
    let mut cleaner = fori_work::Cleaner::new(&ctx.repo, &snapshot.index)?;
    let policy = effects::index::policy(ctx)?;
    let mut bytes = Vec::new();
    fori_diff::tree_to_tree(&source, Some(old), Some(new), |change| {
        if change.before.is_none() != change.after.is_none()
            && change.before.or(change.after).is_some_and(|item| item.mode & 0o170000 == 0o100000)
            && rules.includes(change.path)
        {
            let path = RepoPath::new(change.path)?;
            if let Some(old) = change.before {
                if cleaner.would_convert_observed(change.path)?
                    || !cleaner.read_raw_stat(change.path, &mut bytes)?.is_some_and(|s| {
                        s.mode & 0o170000 == 0o100000
                            && effects::index::mode(&s, Some(old.mode), policy).ok() == Some(old.mode)
                    })
                    || fori_core::hash_object(ObjectKind::Blob, &bytes)? != old.id
                {
                    return Err(Error::unsupported("dirty or filtered sparse pull deletion"));
                }
            } else if work.blocker(path)?.is_some() || work.stat(path)?.is_some() {
                return Err(Error::unsupported("obstructed sparse pull addition"));
            }
            return Ok(());
        }
        if replacement(&change)
            || matches!((change.before, change.after), (Some(a), Some(b))
            if a.mode == 0o160000 && b.mode == a.mode && rules.includes_entry(change.path, true))
        {
            return Ok(());
        }
        Err(Error::unsupported("structural sparse pull"))
    })
}

// A divergent sparse pull may fetch when its merge will refuse without a checkout.
pub(crate) fn sparse_pull_refusal<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    head: Id<H>,
    incoming: Id<H>,
) -> Result<()> {
    let old = crate::revision::tree(objects, head, &mut Vec::new())?;
    let snapshot = stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    sparse_merge(ctx, &snapshot.index)?;
    if !fori_diff::merge::staged_paths(&stage::Store(objects).materialize(ctx)?, old, &snapshot.index)?.is_empty() {
        return Ok(());
    }
    let bases = crate::ranges::history(ctx, objects)?.merge_bases(head, &[incoming])?;
    let [base] = bases.as_slice() else { return Err(Error::unsupported("non-fast-forward sparse pull")) };
    let mut scratch = Vec::new();
    let base = crate::revision::tree(objects, *base, &mut scratch)?;
    let incoming = crate::revision::tree(objects, incoming, &mut scratch)?;
    let options = super::settings(&ctx.repo.config)?;
    let (merged, _) = super::integrate(ctx, objects, super::Input::Trees([base, old, incoming]), &options)?;
    if sparse_conflicts(ctx, objects, &snapshot.index, old, &merged)?.is_empty() {
        return Err(Error::unsupported("non-fast-forward sparse pull"));
    }
    Ok(())
}

pub(crate) fn sparse_merge<H: HashKind>(ctx: &Context<'_>, image: &fori_index::Image<H>) -> Result<()> {
    if image.shared_base().is_some() {
        return Err(Error::unsupported("merge with split sparse checkout"));
    }
    check(ctx, image, false, true)
}

pub(super) fn fetch_before_ff_only<H: HashKind>(ctx: &Context<'_>, image: &fori_index::Image<H>) -> Result<()> {
    // Even a divergent pull records FETCH_HEAD. Actual checkout still validates its own index.
    validate(ctx, image, true, false, true)
}

pub(crate) fn patch_index<H: HashKind>(ctx: &Context<'_>, image: &fori_index::Image<H>) -> Result<()> {
    validate(ctx, image, false, false, true)
}

fn check<H: HashKind>(ctx: &Context<'_>, image: &fori_index::Image<H>, pull: bool, sparse: bool) -> Result<()> {
    validate(ctx, image, pull, sparse, false)
}

fn validate<H: HashKind>(
    ctx: &Context<'_>,
    image: &fori_index::Image<H>,
    pull: bool,
    sparse: bool,
    allow_intent: bool,
) -> Result<()> {
    effects::index::check_write_config(ctx)?;
    let config = &ctx.repo.config;
    if !sparse && config.boolean("core.sparsecheckout", false)?
        || !pull && config.boolean("submodule.recurse", false)?
    {
        return Err(Error::unsupported("sparse or recursive checkout"));
    }
    if (cfg!(target_os = "macos") && !config.boolean("core.protecthfs", true)?)
        || !config.boolean("core.protectntfs", true)?
    {
        return Err(Error::unsupported("checkout relaxed filesystem protection"));
    }
    ctx.repo.policies()?;
    ctx.root()?;
    let mut intent_blob = None;
    for slot in image.slots() {
        let entry = image.entry(slot)?;
        if entry.flags.intent_to_add && allow_intent && intent_blob.is_none() {
            intent_blob = Some(fori_core::hash_object(ObjectKind::Blob, b"")?);
        }
        if entry.flags.skip_worktree && !sparse
            || entry.flags.assume_valid
            || entry.flags.intent_to_add
                && (Some(entry.id) != intent_blob || entry.stage != 0 || !matches!(entry.mode, 0o100644 | 0o100755))
        {
            return Err(Error::unsupported("checkout special index flags"));
        }
    }
    Ok(())
}

/// Look up attributes in the proposed tree without installing any objects.
pub(crate) struct Proposed<'a, H: HashKind> {
    pub(crate) trees: &'a stage::Materialize<'a, H>,
    pub(crate) plan: Option<&'a Plan<H>>,
}
impl<H: HashKind> ReadTrees<H> for Proposed<'_, H> {
    fn read_tree(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        if let Some(bytes) = self.plan.and_then(|p| p.trees.get(&id)) {
            out.clear();
            out.extend_from_slice(bytes);
            return Ok(());
        }
        self.trees.read_tree(id, out)
    }
}

pub(crate) fn target<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    old: Id<H>,
    new: Id<H>,
    plan: Option<&Plan<H>>,
) -> Result<()> {
    inspect_with(ctx, objects, old, new, plan, None, true).map(|_| ())
}

/// A proven obstruction is a normal merge failure, not a missing
/// checkout feature. Pull must still publish the fetch in that case.
pub(crate) fn incoming<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    old: Id<H>,
    new: Id<H>,
    plan: Option<&Plan<H>>,
) -> Result<Option<Vec<u8>>> {
    let mut check = ReplayCheck { obstruction: None, collision: None };
    inspect_with(ctx, objects, old, new, plan, Some(&mut check), false)?;
    Ok(check.collision)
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
    let mut check = ReplayCheck { obstruction: None, collision: None };
    let plain = inspect_with(ctx, objects, old, new, plan, Some(&mut check), true)?;
    if let Some(path) = check.collision {
        return Err(Error::invalid(format!(
            "untracked working tree file '{}' would be overwritten by merge",
            String::from_utf8_lossy(&path)
        )));
    }
    Ok(plain)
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
) -> Result<Option<bool>> {
    let mut check = ReplayCheck { obstruction: Some(false), collision: None };
    inspect_with(ctx, objects, old, new, Some(plan), Some(&mut check), true)?;
    if let Some(path) = check.collision {
        eprintln!(
            "error: untracked working tree file '{}' would be overwritten by checkout",
            String::from_utf8_lossy(&path)
        );
        return Ok(None);
    }
    Ok(check.obstruction)
}

struct ReplayCheck {
    // Only a detach needs to test unrelated additions too.
    obstruction: Option<bool>,
    collision: Option<Vec<u8>>,
}

fn inspect_with<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    old: Id<H>,
    new: Id<H>,
    plan: Option<&Plan<H>>,
    mut replay: Option<&mut ReplayCheck>,
    restrict_sparse: bool,
) -> Result<bool> {
    // Replay can publish a journal before checkout. Reject excluded edits
    // while the proposed objects and all steps are still private.
    let rules = if restrict_sparse { crate::sparse_checkout::Rules::open(ctx)? } else { None };
    let mut plain = true;
    let source = Proposed { trees: &stage::Store(objects).materialize(ctx)?, plan };
    // A replay refreshes the index after this check, before switch runs.
    // Newly merged blobs are private and must never be requested from a peer.
    let refreshed = crate::checkout_index::promised(ctx, objects, || {
        let mut ids = Vec::new();
        if !restrict_sparse || replay.is_none() {
            return Ok(ids);
        }
        fori_diff::tree_to_tree(&source, Some(old), Some(new), |change| {
            if let Some(item) = change.after
                && item.mode != 0o160000
                && rules.as_ref().is_none_or(|rules| rules.includes(change.path))
                && !plan.is_some_and(|p| p.blobs.contains_key(&item.id))
            {
                ids.push(source.trees.resolve(item.id)?);
            }
            Ok(())
        })?;
        Ok(ids)
    })?;
    let objects = refreshed.as_ref().unwrap_or(objects);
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
        objects.read(&source.trees.resolve(*id)?, buf)
    })?;
    let conversion = &ctx.repo.policies()?.conversion;
    let mut work = None;
    let mut removed_links = std::collections::BTreeSet::new();
    fori_diff::tree_to_tree(&source, Some(old), Some(new), |change| {
        if rules.as_ref().is_some_and(|rules| !rules.includes(change.path)) {
            if !replacement(&change) || plan.is_some_and(|p| p.conflicts.contains_key(change.path)) {
                return Err(Error::unsupported("replay changes an excluded sparse boundary or conflict"));
            }
            // No checkout or smudge conversion for an absent skipped file.
            return Ok(());
        }
        if replay.as_ref().is_some_and(|check| check.collision.is_some()) {
            return Ok(());
        }
        // The tree walk emits a gitlink deletion before the new directory's
        // leaves. Check the old directory before merge publishes any state.
        if change.after.is_none() && change.before.is_some_and(|old| old.mode == 0o160000) {
            removed_links.insert(change.path.to_vec());
        }
        if let Some(item) = change.after {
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
            let added = match replay.as_deref_mut().and_then(|check| check.obstruction.as_mut()) {
                Some(b) if !*b && change.before.is_none() => Some((b, RepoPath::new(change.path)?)),
                _ => None,
            };
            let replaced = replaced.map(RepoPath::new).transpose()?;
            if added.is_some() || replaced.is_some() {
                let work = match &work {
                    Some(tree) => tree,
                    None => work.insert(fori_work::checkout::Worktree::open(ctx.root()?, &ctx.repo.config)?),
                };
                if let Some((blocked, path)) = added {
                    *blocked = work.blocker(path)?.is_some() || work.stat(path)?.is_some();
                }
                if let Some(path) = replaced
                    && work.stat(path)?.is_some_and(|s| s.mode & 0o170000 == 0o040000)
                    && !work.vacant_after(path, |_| false)?
                {
                    // A real unignored file under a former
                    // gitlink blocks checkout just like any untracked file.
                    // Never infer this from the mere presence of a repository.
                    let leaf = RepoPath::new(change.path)?;
                    if let Some(check) = replay.as_deref_mut()
                        && change.before.is_none()
                        && work.stat(leaf)?.is_some_and(|s| s.mode & 0o170000 == 0o100000)
                        && !work.ignored(&fori_repo::Ignore::open(&ctx.repo)?, leaf, false)?
                    {
                        check.collision = Some(change.path.to_vec());
                        return Ok(());
                    }
                    return Err(Error::unsupported("checkout over populated submodule"));
                }
            }
            match item.mode & 0o170000 {
                0o100000 => {
                    use fori_repo::Attribute::{Unset, Unspecified};
                    let (builtin, filter) = Smudge::recipe(&attrs.query(change.path, false)?, conversion)?;
                    plain &= builtin.is_none() && matches!(filter, Unspecified | Unset);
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
