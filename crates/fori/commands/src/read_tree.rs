//! Populate the index from a tree. A plain read drops cached stat information;
//! a one-tree merge preserves it on entries that already match.
use crate::{
    Context, ExitStatus,
    effects::index::{Action, LockedIndex, Updates},
    revision,
    stage::Store,
};
use fori_core::{Error, Format, HashKind, Id, RepoPath, Result, Sha1, Sha256};
use fori_diff::{DIRECTORY, Item, ReadTrees, TreeIter};
use fori_index::{Cursor, Entry, StatData};
use std::{ffi::OsString, io::Write, os::unix::ffi::OsStrExt};

#[derive(Default)]
struct Options<'a> {
    recurse: bool,
    tree: Option<&'a [u8]>,
    earlier: Vec<&'a [u8]>,
    update: bool,
    aggressive: bool,
    verify_worktree: bool,
    merge: bool,
    reset: bool,
    dry_run: bool,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = Options::default();
    let mut recurse = ctx.repo.config.boolean("submodule.recurse", false)?;
    let mut empty = false;
    let mut index_only = false;
    let mut literal = false;
    for arg in args {
        let arg = arg.as_bytes();
        if !literal && arg.starts_with(b"-") {
            match arg {
                b"--" => literal = true,
                b"--empty" => empty = true,
                b"--no-recurse-submodules" => recurse = false,
                b"--recurse-submodules" => recurse = true,
                b"--reset" => opts.reset = true,
                b"-i" => index_only = true,
                b"-m" => opts.merge = true,
                b"--aggressive" => opts.aggressive = true,
                b"-u" => opts.update = true,
                b"-mu" | b"-um" => {
                    opts.update = true;
                    opts.merge = true;
                }
                b"-mi" | b"-im" => {
                    opts.merge = true;
                    index_only = true;
                }
                b"--dry-run" | b"-n" => opts.dry_run = true,
                _ => return Err(Error::unsupported("read-tree option")),
            }
        } else if let Some(previous) = opts.tree.replace(arg) {
            opts.earlier.push(previous);
        }
    }
    if empty && opts.tree.is_some() {
        return Err(Error::invalid("passing trees as arguments contradicts --empty"));
    }
    opts.recurse = recurse;
    if opts.update && (index_only || !(opts.merge || opts.reset)) {
        return Err(Error::invalid("invalid read-tree -u combination"));
    }
    if !opts.earlier.is_empty() && (!opts.merge || opts.earlier.len() > 2) {
        return Err(Error::unsupported("read-tree combination"));
    }
    if opts.update
        && (opts.dry_run
            || opts.earlier.len() > 1
            || (ctx.repo.config.boolean("core.sparsecheckout", false)?
                && (opts.reset || opts.recurse || !opts.earlier.is_empty())))
    {
        return Err(Error::unsupported("read-tree worktree options"));
    }
    if opts.merge && opts.reset {
        return Err(Error::invalid("which one? -m, --reset, or --prefix?"));
    }
    if opts.merge || opts.reset {
        if opts.tree.is_none() {
            return Err(Error::invalid("you must specify at least one tree to merge"));
        }
        opts.verify_worktree = opts.merge && !index_only && !opts.update;
    } else if index_only {
        return Err(Error::invalid("-i is meaningless without -m, --reset, or --prefix"));
    } else if !empty && opts.tree.is_none() {
        eprintln!("warning: read-tree: emptying the index with no arguments is deprecated; use --empty");
    }
    match ctx.repo.layout.format {
        Format::Sha1 => apply::<Sha1>(ctx, opts),
        Format::Sha256 => apply::<Sha256>(ctx, opts),
    }
}

fn apply<H: HashKind>(ctx: &Context<'_>, opts: Options<'_>) -> Result<ExitStatus> {
    crate::effects::index::policy(ctx)?;
    let config = &ctx.repo.config;
    let hfs = config.boolean("core.protecthfs", cfg!(target_os = "macos"))?;
    let ntfs = config.boolean("core.protectntfs", true)?;
    // Index splicing and the worktree executor enforce at least the host
    // defaults. Never silently override an explicit relaxation of them.
    if (cfg!(target_os = "macos") && !hfs) || !ntfs {
        return Err(Error::unsupported("read-tree relaxed filesystem protection"));
    }
    let objects = ctx.objects::<H>()?;
    let root = opts
        .tree
        .map(|name| {
            let id = revision::resolve::<H>(ctx, name)?.id;
            revision::tree(&objects, id, &mut Vec::new())
        })
        .transpose()?;
    let empty = fori_core::hash_object::<H>(fori_core::ObjectKind::Tree, b"")?;
    let mut earlier = opts
        .earlier
        .iter()
        .map(|name| {
            let id = revision::resolve::<H>(ctx, name)?.id;
            revision::tree(&objects, id, &mut Vec::new()).map(|id| (id != empty).then_some(id))
        })
        .collect::<Result<Vec<_>>>()?;
    if opts.update {
        use crate::switch::{Operation, transition};
        let op = if opts.reset {
            Operation::Discard
        } else if earlier.is_empty() {
            Operation::Merge
        } else {
            Operation::ReadTree
        };
        let to = root.ok_or_else(|| Error::invalid("missing checkout tree"))?;
        let from = earlier.pop().flatten();
        let applied = if opts.recurse {
            crate::switch::recursive_transition(ctx, &objects, from, to, op)?
        } else {
            transition(ctx, &objects, from, to, (op, crate::switch::Ignored::Overwrite), true)?
        };
        return if applied { Ok(ExitStatus::Success) } else { Ok(ExitStatus::Fatal) };
    }
    let store = Store(&objects).materialize(ctx)?;
    let root = root.filter(|id| *id != empty);
    if !earlier.is_empty() {
        let ours = earlier.pop().flatten();
        return multi(ctx, &store, earlier.pop(), ours, root, &opts);
    }
    let snapshot =
        crate::stage::Snapshot::<H>::read_for_replacement(&ctx.repo.layout.index_file, !opts.merge && !opts.reset)?;
    let base = &snapshot;
    let mut updates = Updates::for_image(base);
    let mut cursor = base.index.cursor();
    let mut current = cursor.advance()?;
    let payload = unpack(&store, root, |path, item| {
        let checked = RepoPath::checked(path, hfs, ntfs)?;
        if item.mode == 0o120000 {
            checked.check_symlink(hfs, ntfs)?;
        }
        remove_until(&mut cursor, &mut current, Some(path), &mut updates, opts.merge)?;
        let matching = current.filter(|e| e.path == path);
        if matching.is_some_and(|e| e.stage != 0) && opts.merge {
            return Err(Error::invalid("you need to resolve your current index first"));
        }
        if let Some(entry) = matching {
            while current.is_some_and(|e| e.path == entry.path) {
                current = cursor.advance()?;
            }
            if (opts.merge || opts.reset) && entry.stage == 0 && entry.id == item.id && entry.mode == item.mode {
                return Ok(());
            }
        }
        updates.push(path, Action::Stage(0, item.id, item.mode, StatData::default(), Default::default()));
        Ok(())
    })?;
    remove_until(&mut cursor, &mut current, None, &mut updates, opts.merge)?;
    // Unchanged entries survive one-tree merges even with local edits.
    // Only replacements and removals need worktree verification.
    if opts.verify_worktree && !updates.is_empty() {
        return Err(Error::unsupported("read-tree worktree verification"));
    }
    updates.force_write = true;
    updates.discard_undo = true;
    updates.updated_workdir = true;
    if !opts.dry_run {
        if !base.index.racy().is_empty() && ctx.repo.layout.worktree.is_some() {
            let mut cleaner = fori_work::Cleaner::new(&ctx.repo, &base.index)?;
            crate::effects::index::preflight_racy(base, &mut cleaner)?;
        }
        let mut checked = LockedIndex::after_preflight(ctx, snapshot)?.check(ctx, updates)?;
        checked.prime(ctx, &payload)?;
        checked.publish(ctx)?;
    }
    Ok(ExitStatus::Success)
}

// A file replacing a directory conflicts both at the file and below it.
// Look in the consumed part of the tree: a sibling like d.txt can occur
// between d and d/x, so the last consumed path alone is not enough.
fn file_parent<H: HashKind>(tree: &crate::restore::Leaves<H>, end: usize, path: &[u8]) -> Result<bool> {
    for (offset, _) in path.iter().enumerate().filter(|(_, b)| **b == b'/') {
        let parent = path.get(..offset).ok_or_else(|| Error::corrupt("read-tree parent"))?;
        let (mut low, mut high) = (0, end);
        while low < high {
            let mid = low + (high - low) / 2;
            let (name, _) = tree.get(mid)?.ok_or_else(|| Error::corrupt("read-tree position"))?;
            match name.cmp(parent) {
                std::cmp::Ordering::Equal => return Ok(true),
                std::cmp::Ordering::Less => low = mid + 1,
                std::cmp::Ordering::Greater => high = mid,
            }
        }
    }
    Ok(false)
}

fn multi<H: HashKind>(
    ctx: &Context<'_>,
    store: &impl ReadTrees<H>,
    ancestor: Option<Option<Id<H>>>,
    ours: Option<Id<H>>,
    theirs: Option<Id<H>>,
    opts: &Options<'_>,
) -> Result<ExitStatus> {
    use crate::{restore::Leaves, stage::Snapshot};
    use fori_work::checkout::{Change, Disk, Mode, PathState, Trees};
    let snapshot = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    if snapshot.index.conflicts().len() != 0 {
        return Err(Error::invalid("you need to resolve your current index first"));
    }
    let mut verifier = if opts.verify_worktree {
        if opts.recurse || ctx.repo.config.boolean("core.sparsecheckout", false)? {
            return Err(Error::unsupported("recursive or sparse read-tree verification"));
        }
        Some((fori_work::Cleaner::new(&ctx.repo, &snapshot.index)?, crate::effects::index::policy(ctx)?))
    } else {
        None
    };
    let empty = fori_core::hash_object::<H>(fori_core::ObjectKind::Blob, b"")?;
    let mut contents = Vec::new();
    let mut updates = Updates::for_image(&snapshot);
    updates.updated_workdir = true;
    updates.force_write = true;
    updates.discard_undo = true;
    let mut cursor = snapshot.index.cursor();
    let mut entry = cursor.advance()?;
    let mut exact = true;
    let hfs = ctx.repo.config.boolean("core.protecthfs", cfg!(target_os = "macos"))?;
    let common = Leaves::read(store, ancestor.flatten())?;
    let left = Leaves::read(store, ours)?;
    let right = Leaves::read(store, theirs)?;
    let (mut i, mut j, mut k) = (0, 0, 0);
    loop {
        let (a, b, c) = (common.get(i)?, left.get(j)?, right.get(k)?);
        let Some(path) =
            [a.map(|e| e.0), b.map(|e| e.0), c.map(|e| e.0), entry.map(|e| e.path)].into_iter().flatten().min()
        else {
            break;
        };
        let take = |e: Option<(&[u8], Item<H>)>, n: &mut usize| {
            e.filter(|e| e.0 == path).map(|e| {
                *n = n.saturating_add(1);
                e.1
            })
        };
        let base = take(a, &mut i);
        let old = take(b, &mut j);
        let target = take(c, &mut k);
        let cached = entry.filter(|e| e.path == path);
        if cached.is_some() {
            entry = cursor.advance()?;
        }
        if cached.is_some_and(|e| e.flags.skip_worktree || e.flags.intent_to_add) {
            return Err(Error::unsupported("read-tree special flags"));
        }
        let index = cached.map(|e| Item { id: e.id, mode: e.mode });
        let directory = |tree: &Leaves<H>, e: Option<(&[u8], Item<H>)>, end| -> Result<bool> {
            if let Some(tail) = e.and_then(|(name, _)| name.strip_prefix(path)) {
                if tail.starts_with(b"/") {
                    return Ok(true);
                }
                if tail.first().is_some_and(|c| *c < b'/') && tree.first_descendant(path)?.is_some() {
                    return Ok(true);
                }
            }
            file_parent(tree, end, path)
        };
        let trees = if ancestor.is_some() {
            Trees::Three {
                base,
                ours: old,
                ours_directory: old.is_none() && target.is_some() && directory(&left, b, j)?,
                theirs_directory: target.is_none() && old.is_some() && directory(&right, c, k)?,
                aggressive: opts.aggressive,
            }
        } else {
            Trees::Two { old, initial: snapshot.metadata.is_none() }
        };
        let state = PathState { path: RepoPath::checked(path, hfs, true)?, trees, index, target, disk: Disk::Missing };
        if [base, old, target].into_iter().flatten().any(|item| item.mode == 0o120000) {
            state.path.check_symlink(hfs, true)?;
        }
        let stage = |n, item: Item<H>| Action::Stage(n, item.id, item.mode, StatData::default(), Default::default());
        let change = state.decide(Mode::IndexOnly).map_err(|_| {
            Error::invalid(format!("Entry '{}' would be overwritten by merge", String::from_utf8_lossy(path)))
        })?;
        // Without -u Git checks replaced entries, but never checks for
        // untracked obstructions: no working files will be written.
        if let (Some((cleaner, policy)), Some(e)) = (&mut verifier, cached)
            && !matches!(change, Change::Keep)
        {
            if e.flags.assume_valid || e.mode == 0o160000 {
                return Err(Error::unsupported("read-tree special worktree entry"));
            }
            if let Some(file) = cleaner.stat(path)? {
                let status = e.stat.compare(e.mode, &file.stat, file.mode, *policy, e.id == empty, false);
                // Unlike a refresh, verify_uptodate rejects even a pure
                // stat change. Only a racy match needs a content check.
                let mut clean = status == fori_index::Comparison::Clean;
                if clean && e.stat.is_racy(e.mode, snapshot.timestamp(), policy.nanoseconds) {
                    if cleaner.would_convert(path)? {
                        return Err(Error::unsupported("read-tree racy conversion"));
                    }
                    contents.clear();
                    cleaner.read(path, &file, &mut contents)?;
                    clean = fori_core::hash_object::<H>(fori_core::ObjectKind::Blob, &contents)? == e.id;
                }
                if !clean {
                    eprintln!("error: Entry '{}' not uptodate. Cannot merge.", String::from_utf8_lossy(path));
                    return Ok(ExitStatus::Fatal);
                }
            }
        }
        match change {
            Change::Keep => exact &= index == target,
            Change::Replace(None) => updates.push(path, Action::Remove),
            Change::Replace(Some(item)) => {
                exact &= Some(item) == target;
                updates.push(path, stage(0, item));
            }
            Change::Conflict { base, ours, theirs } => {
                exact = false;
                updates.discard_tree = true;
                for (n, item) in [(1, base), (2, ours), (3, theirs)] {
                    if let Some(item) = item {
                        updates.push(path, stage(n, item));
                    }
                }
            }
        }
    }
    if !opts.dry_run {
        let mut checked = LockedIndex::after_preflight(ctx, snapshot)?.check(ctx, updates)?;
        if exact {
            checked.prime(ctx, &right.cache)?;
        }
        checked.publish(ctx)?;
    }
    Ok(ExitStatus::Success)
}

/// Prime TREE from the input itself: no leaf probes, object writes or second
/// walk. Rebuilding from the index would also lose explicit empty subtrees.
pub(super) fn unpack<H: HashKind>(
    store: &impl ReadTrees<H>,
    root: Option<Id<H>>,
    emit: impl FnMut(&[u8], Item<H>) -> Result<()>,
) -> Result<Vec<u8>> {
    unpack_except(store, root, emit, |_, _| Ok(false))
}

/// Omitted subtrees do not contribute to the returned cache tree. Only
/// callers interested in the remaining leaves may prune directories.
pub(super) fn unpack_except<H: HashKind>(
    store: &impl ReadTrees<H>,
    root: Option<Id<H>>,
    mut emit: impl FnMut(&[u8], Item<H>) -> Result<()>,
    mut omit: impl FnMut(&[u8], Id<H>) -> Result<bool>,
) -> Result<Vec<u8>> {
    let Some(root) = root else {
        let mut payload = Vec::new();
        let empty = fori_core::hash_object::<H>(fori_core::ObjectKind::Tree, b"")?;
        fori_index::CacheTree { name: b"", valid: Some((0, empty)), children: Vec::new() }.encode(&mut payload)?;
        return Ok(payload);
    };
    let mut scratch = Walk::default();
    let (_, result) = scratch.directory(store, root, b"", &mut emit, &mut omit, 0)?;
    Ok(result)
}

#[derive(Default)]
struct Walk {
    path: Vec<u8>,
    buffers: Vec<Vec<u8>>,
}

impl Walk {
    fn directory<H: HashKind>(
        &mut self,
        store: &impl ReadTrees<H>,
        id: Id<H>,
        name: &[u8],
        emit: &mut impl FnMut(&[u8], Item<H>) -> Result<()>,
        omit: &mut impl FnMut(&[u8], Id<H>) -> Result<bool>,
        depth: u8,
    ) -> Result<(usize, Vec<u8>)> {
        if depth >= 128 {
            return Err(Error::unsupported("tree nesting exceeds 128 levels"));
        }
        let mut raw = self.buffers.pop().unwrap_or_default();
        raw.clear();
        store.read_tree(id, &mut raw)?;
        let mut children = Vec::new();
        let mut count = 0usize;
        let prefix = self.path.len();
        for entry in TreeIter::<H>::new(&raw) {
            let entry = entry?;
            self.path.truncate(prefix);
            self.path.extend_from_slice(entry.name);
            let n = if entry.item.mode == DIRECTORY {
                self.path.push(b'/');
                if omit(&self.path, entry.item.id)? {
                    continue;
                }
                let (n, child) = self.directory(store, entry.item.id, entry.name, emit, omit, depth + 1)?;
                children.push((entry.name, child));
                n
            } else {
                let path = RepoPath::new(&self.path)?;
                if entry.item.mode == 0o120000 {
                    path.check_symlink(cfg!(target_os = "macos"), true)?;
                }
                emit(path.as_bytes(), entry.item)?;
                1
            };
            count = count.checked_add(n).ok_or_else(|| Error::corrupt("tree entry count"))?;
        }
        let mut payload = self.buffers.pop().unwrap_or_default();
        payload.clear();
        payload.extend_from_slice(name);
        payload.push(0);
        writeln!(payload, "{count} {}", children.len()).map_err(|_| Error::invalid("cache tree header"))?;
        payload.extend_from_slice(id.as_bytes());
        children.sort_unstable_by_key(|(key, _)| (key.len(), *key));
        for (_, child) in children {
            payload.extend_from_slice(&child);
            self.buffers.push(child);
        }
        self.buffers.push(raw);
        Ok((count, payload))
    }
}

fn remove_until<'a, H: HashKind>(
    cursor: &mut Cursor<'a, H>,
    current: &mut Option<Entry<'a, H>>,
    end: Option<&[u8]>,
    updates: &mut Updates<H>,
    merge: bool,
) -> Result<()> {
    while let Some(entry) = current.filter(|entry| end.is_none_or(|path| entry.path < path)) {
        if entry.stage != 0 && merge {
            return Err(Error::invalid("you need to resolve your current index first"));
        }
        // A previous client may have populated the index with a relaxed
        // path policy. The index splicer checks even deletion names.
        if RepoPath::new(entry.path).is_err() {
            return Err(Error::unsupported("read-tree removing nonportable index path"));
        }
        updates.push(entry.path, Action::Remove);
        while current.is_some_and(|e| e.path == entry.path) {
            *current = cursor.advance()?;
        }
    }
    Ok(())
}
