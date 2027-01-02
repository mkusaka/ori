//! Sparse publication consumes the expanded snapshot before the first
//! filesystem edit. Retain only the paths used during materialization,
//! without copying all the unchanged rows or their object ids.
use super::{Action, Context, Error, HashKind, Id, Leaves, ObjectStore, RepoPath, Result, Store, Updates, Worktree};
use fori_work::checkout::Plan;

// The caller proved that the index already describes the requested tree.
// Only explicit entries participate in a one-tree pattern change.
pub(super) fn reapply<H: HashKind>(
    ctx: &Context<'_>,
    work: &Worktree,
    base: &crate::stage::Snapshot<H>,
    rules: &crate::sparse_checkout::Rules,
) -> Result<Leaves<H>> {
    crate::merge::preflight::sparse_merge(ctx, &base.index)?;
    if ctx.repo.config.raw("core.fsmonitor").is_some() || !ctx.repo.config.boolean("core.sparsecheckoutcone", false)? {
        return Err(Error::unsupported("sparse index edit with monitor or non-cone rules"));
    }
    let mut leaves = Leaves::default();
    for slot in base.index.slots() {
        let entry = base.index.entry(slot)?;
        if let Some(dir) = entry.path.strip_suffix(b"/") {
            if rules.descend(entry.path) || work.stat(RepoPath::new(dir)?)?.is_some() {
                return Err(Error::unsupported("read-tree opening a collapsed sparse directory"));
            }
        } else {
            leaves.push(entry.path, fori_diff::Item { id: entry.id, mode: entry.mode });
        }
    }
    Ok(leaves)
}

// Keep directory rows when both trees use the same sparse boundaries.
// A new or removed boundary still needs the full checkout planner.
pub(crate) fn target<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    work: &Worktree,
    base: &crate::stage::Snapshot<H>,
    to: Id<H>,
    expected_patterns: Option<&[u8]>,
) -> Result<Option<(Leaves<H>, Updates<H>)>> {
    let Some((rules, patterns)) = base.sparse_rules_with_patterns(ctx)? else { return Ok(None) };
    if expected_patterns.is_some_and(|expected| patterns != expected) {
        return Err(Error::invalid("sparse settings changed during read-tree"));
    }
    if to == fori_core::hash_object::<H>(fori_core::ObjectKind::Tree, b"")? {
        return Ok(None);
    }
    let mut count = 0usize;
    for slot in base.index.slots() {
        let entry = base.index.entry(slot)?;
        if let Some(dir) = entry.path.strip_suffix(b"/") {
            if rules.includes(entry.path) || work.stat(RepoPath::new(dir)?)?.is_some() {
                return Ok(None);
            }
            count = count.saturating_add(1);
        } else if entry.flags.skip_worktree || !rules.includes_entry(entry.path, entry.mode == 0o160000) {
            return Ok(None);
        }
    }
    let mut cursor = base.index.cursor();
    let mut updates = Updates::for_image(base);
    let mut leaves = Leaves::default();
    let mut outside = false;
    crate::read_tree::unpack_except(
        &Store(objects).materialize(ctx)?,
        Some(to),
        |path, item| {
            outside |= !rules.includes_entry(path, item.mode == 0o160000);
            leaves.push(path, item);
            Ok(())
        },
        |dir, id| {
            let Some(entry) = cursor.get(dir, 0)? else { return Ok(false) };
            count = count.checked_sub(1).ok_or_else(|| Error::corrupt("duplicate sparse directory"))?;
            if id != entry.id {
                if objects.header(&id)?.0 != fori_core::ObjectKind::Tree {
                    return Err(Error::corrupt("invalid sparse checkout tree"));
                }
                updates.push(dir, Action::Stage(0, id, entry.mode, Default::default(), entry.flags));
            }
            Ok(true)
        },
    )?;
    Ok((count == 0 && !outside).then_some((leaves, updates)))
}

pub(super) fn retain<'a, H: HashKind>(
    plan: &Plan<'_, H>,
    missing: &[RepoPath<'_>],
    bytes: &'a mut Vec<u8>,
) -> Result<(Plan<'a, H>, Vec<RepoPath<'a>>)> {
    for path in missing
        .iter()
        .chain(&plan.removals)
        .chain(&plan.prune_only)
        .chain(&plan.directories)
        .chain(plan.files.iter().map(|(p, _)| p))
    {
        bytes.extend_from_slice(path.as_bytes());
    }
    let mut rest = bytes.as_slice();
    let mut copy = |path: &RepoPath<'_>| -> Result<RepoPath<'a>> {
        let (name, suffix) =
            rest.split_at_checked(path.as_bytes().len()).ok_or_else(|| Error::invalid("short checkout path arena"))?;
        rest = suffix;
        RepoPath::new(name)
    };
    let missing = missing.iter().map(&mut copy).collect::<Result<_>>()?;
    let retained = Plan {
        removals: plan.removals.iter().map(&mut copy).collect::<Result<_>>()?,
        expected: plan.expected.clone(),
        prune_only: plan.prune_only.iter().map(&mut copy).collect::<Result<_>>()?,
        directories: plan.directories.iter().map(&mut copy).collect::<Result<_>>()?,
        files: plan.files.iter().map(|(path, item)| Ok((copy(path)?, *item))).collect::<Result<_>>()?,
        // Index edits have already been transferred to Updates.
        edits: Vec::new(),
    };
    Ok((retained, missing))
}
