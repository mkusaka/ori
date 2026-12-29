//! A skipped subtree has no inode to rename. Move its index entries
//! and check out the new paths in one preflighted checkout plan.
use super::{
    Context, Decision, Disk, Error, ExitStatus, HashKind, Mode, Options, PathState, RepoPath, Result, Rules, Snapshot,
    Trees, Worktree, plan, working,
};
use fori_diff::Item;

pub(super) fn explicit<H: HashKind>(
    ctx: &Context<'_>,
    opts: &Options,
    base: Snapshot<H>,
    rules: &Rules,
    from: &[u8],
    dest: &[u8],
    expanded: bool,
) -> Result<Option<ExitStatus>> {
    let index = &base.index;
    let mut cursor = index.cursor();
    let entries = if expanded && cursor.get(from, 0)?.is_some() {
        cursor.position() - 1..cursor.position()
    } else {
        index.directory(from)
    };
    if entries.is_empty() || dest.strip_prefix(from).is_some_and(|p| p.starts_with(b"/")) {
        return Err(Error::unsupported("untracked or overlapping sparse directory move"));
    }
    let tree = Worktree::open(ctx.root()?, &ctx.repo.config)?;
    let cone = ctx.repo.config.boolean("core.sparsecheckoutcone", false)?;
    let source = RepoPath::new(from)?;
    let target = RepoPath::new(dest)?;
    if tree.blocker(source)?.is_some() || tree.blocker(target)?.is_some() {
        return Err(Error::unsupported("obstructed sparse move path"));
    }
    for (i, _) in dest.iter().enumerate().filter(|(_, b)| **b == b'/') {
        if index.cursor().get(dest.split_at(i).0, 0)?.is_some() {
            return Err(Error::unsupported("tracked ancestor of sparse move destination"));
        }
    }
    if let Some(file) = tree.stat(source)? {
        if expanded {
            return Err(Error::invalid("sparse move source appeared"));
        }
        if file.mode & 0o170000 != 0o040000 {
            return Err(Error::unsupported("sparse directory source obstruction"));
        }
        if cone && !rules.includes(dest) {
            return super::outgoing::move_out(ctx, opts, base, rules, from, dest, &tree);
        }
        // A populated directory moves as a unit, including untracked files.
        return Ok(None);
    }
    if !cone
        || opts.force
        || !index.directory(dest).is_empty()
        || index.cursor().get(dest, 0)?.is_some()
        || tree.stat(target)?.is_some()
    {
        return Err(Error::unsupported("skipped directory move with options or obstruction"));
    }
    let objects = ctx.objects::<H>()?;
    let mut updates = working::Updates::for_image(&base);
    let mut names = Vec::new();
    let mut files = Vec::new();
    for pos in entries {
        let entry = index.entry(index.slot(pos).ok_or_else(|| Error::corrupt("missing move source"))?)?;
        if !entry.flags.skip_worktree
            || entry.flags.assume_valid
            || entry.flags.intent_to_add
            || !matches!(entry.mode & 0o170000, 0o100000 | 0o120000)
        {
            return Err(Error::unsupported("mixed or special skipped directory"));
        }
        let suffix = entry
            .path
            .strip_prefix(from)
            .filter(|s| s.is_empty() || s.starts_with(b"/"))
            .ok_or_else(|| Error::corrupt("move source path"))?;
        let start = names.len();
        names.extend_from_slice(dest);
        names.extend_from_slice(suffix);
        let path = names.get(start..).ok_or_else(|| Error::corrupt("move destination"))?;
        if !rules.includes(path) || objects.header(&entry.id)?.0 != fori_core::ObjectKind::Blob {
            return Err(Error::unsupported("excluded destination or non-blob in skipped directory"));
        }
        updates.push(entry.path, working::Action::Remove);
        updates.push(path, working::Action::Stage(0, entry.id, entry.mode, entry.stat, Default::default()));
        files.push((start..names.len(), Item { id: entry.id, mode: entry.mode }));
    }
    let mut paths = Vec::with_capacity(files.len());
    for (range, item) in files {
        let path = RepoPath::new(names.get(range).ok_or_else(|| Error::corrupt("move destination"))?)?;
        paths.push(PathState { path, trees: Trees::One, index: None, target: Some(item), disk: Disk::Missing });
    }
    let Decision::Ready(plan) = plan(paths, Mode::Discard)? else {
        return Err(Error::invalid("sparse directory move refused"));
    };
    let prepared = crate::checkout_index::prepare_paths(ctx, &objects, &base, None, &plan, true)?;
    if prepared.has_filters() {
        return Err(Error::unsupported("skipped directory move with filters"));
    }
    working::preflight_racy(&base, &mut fori_work::Cleaner::new(&ctx.repo, index)?)?;
    let apply = || {
        if tree.blocker(source)?.is_some()
            || tree.blocker(target)?.is_some()
            || tree.stat(source)?.is_some()
            || tree.stat(target)?.is_some()
        {
            return Err(Error::invalid("sparse move path changed"));
        }
        // mv leaves the stat fields of incoming skipped entries unrefreshed.
        crate::checkout_index::materialize(ctx, &objects, prepared, &tree, &plan).map(drop)
    };
    if expanded {
        updates.sparse_reset(ctx, base, |dir| !rules.includes(dir), || apply().map(|()| Vec::new()))?;
    } else {
        working::LockedIndex::after_preflight(ctx, base)?.check(ctx, updates)?.publish_after(ctx, apply)?;
    }
    Ok(Some(ExitStatus::Success))
}
