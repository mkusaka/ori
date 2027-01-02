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
use std::{
    ffi::{OsStr, OsString},
    io::Write,
    os::unix::ffi::OsStrExt,
};

#[derive(Default)]
struct Options<'a> {
    recurse: bool,
    tree: Option<&'a [u8]>,
    prefix: Option<&'a [u8]>,
    earlier: Vec<&'a [u8]>,
    update: bool,
    aggressive: bool,
    verify_worktree: bool,
    merge: bool,
    reset: bool,
    dry_run: bool,
    preserve_staged: bool,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = Options::default();
    let mut recurse = ctx.repo.config.boolean("submodule.recurse", false)?;
    let mut empty = false;
    let mut index_only = false;
    let mut skip_sparse = false;
    let mut trivial = false;
    let mut verbose = false;
    let mut literal = false;
    const LONG: &[&[u8]] = &[
        b"--aggressive",
        b"--debug-unpack",
        b"--dry-run",
        b"--empty",
        b"--exclude-per-directory",
        b"--index-output",
        b"--no-sparse-checkout",
        b"--prefix",
        b"--quiet",
        b"--recurse-submodules",
        b"--reset",
        b"--trivial",
        b"--verbose",
    ];
    let mut args = args.iter().map(|arg| arg.as_bytes());
    while let Some(arg) = args.next() {
        if !literal && arg.starts_with(b"-") {
            let (name, value) = crate::options::long_spelling(arg, LONG)?;
            match name {
                b"--prefix" => {
                    opts.prefix =
                        Some(value.or_else(|| args.next()).ok_or_else(|| Error::invalid("missing read-tree prefix"))?);
                }
                _ if value.is_some() && arg != b"--exclude-per-directory=.gitignore" => {
                    return Err(Error::unsupported("read-tree option value"));
                }
                b"--" | b"--end-of-options" => literal = true,
                b"--empty" | b"--no-empty" => empty = name == b"--empty",
                b"--quiet" | b"--no-quiet" | b"-q" => (),
                flags if flags.len() > 2 && flags[1..].iter().all(|b| matches!(b, b'm' | b'i' | b'u' | b'n')) => {
                    opts.merge |= flags.contains(&b'm');
                    index_only |= flags.contains(&b'i');
                    opts.update |= flags.contains(&b'u');
                    opts.dry_run |= flags.contains(&b'n');
                }
                b"--no-sparse-checkout" => skip_sparse = true,
                b"--sparse-checkout" => skip_sparse = false,
                b"--trivial" | b"--no-trivial" => trivial = name == b"--trivial",
                b"--verbose" | b"--no-verbose" | b"-v" => verbose = name != b"--no-verbose",
                b"--no-recurse-submodules" => recurse = false,
                b"--recurse-submodules" => recurse = true,
                b"--reset" | b"--no-reset" => opts.reset = name == b"--reset",
                b"-i" => index_only = true,
                b"-m" => opts.merge = true,
                b"--aggressive" | b"--no-aggressive" => opts.aggressive = name == b"--aggressive",
                b"-u" => opts.update = true,
                // Ignored files are already replaceable under -u.
                b"--exclude-per-directory" if opts.update && value == Some(b".gitignore") => (),
                b"--dry-run" | b"--no-dry-run" | b"-n" => opts.dry_run = name != b"--no-dry-run",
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
    let sparse = (opts.update || skip_sparse) && ctx.repo.config.boolean("core.sparsecheckout", false)?;
    if skip_sparse && sparse
        || trivial && (opts.merge || opts.reset) && opts.earlier.len() >= 2
        || verbose && opts.update
    {
        return Err(Error::unsupported("read-tree worktree options"));
    }
    if opts.prefix.is_some() {
        if opts.merge || opts.reset || opts.recurse || !opts.earlier.is_empty() {
            return Err(Error::unsupported("read-tree prefix combination"));
        }
        opts.merge = true;
    }
    if opts.update && (index_only || !(opts.merge || opts.reset)) {
        return Err(Error::invalid("invalid read-tree -u combination"));
    }
    if opts.earlier.len() > 7 {
        return Err(Error::unsupported("read-tree combination"));
    }
    if opts.update
        && (opts.dry_run && opts.recurse
            || sparse && opts.recurse
            || (opts.earlier.len() > 1 || opts.reset && !opts.earlier.is_empty()) && opts.recurse)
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
        Format::Sha1 => command::<Sha1>(ctx, opts),
        Format::Sha256 => command::<Sha256>(ctx, opts),
    }
}

fn command<H: HashKind>(ctx: &Context<'_>, opts: Options<'_>) -> Result<ExitStatus> {
    if !opts.update || opts.prefix.is_some() || !opts.earlier.is_empty() {
        return apply::<H>(ctx, opts, None);
    }
    // A peer can stage files while the target tree is being read. Do not
    // adopt that newer index as the clean input of a one-tree merge.
    let layout = &ctx.repo.layout;
    let target = opts.tree.ok_or_else(|| Error::invalid("missing checkout tree"))?;
    let head = (target == b"HEAD").then(|| revision::head::<H>(layout)).transpose()?;
    let index = crate::stage::Snapshot::<H>::read(&layout.index_file)?
        .pin(&layout.index_file)
        .ok_or_else(|| Error::invalid(crate::effects::index::STALE_PLAN))?;
    let verify = || {
        index.check(&layout.index_file)?;
        if let Some(head) = &head {
            let current = revision::head::<H>(layout)?;
            if head.id != current.id || head.name != current.name {
                return Err(Error::invalid("HEAD changed during read-tree"));
            }
        }
        Ok(())
    };
    apply::<H>(ctx, opts, Some(&verify))
}

/// One-tree `-u -m` for callers that observed the checkout before running callbacks.
pub(crate) fn guarded_update(ctx: &Context<'_>, target: &OsStr, verify: &dyn Fn() -> Result<()>) -> Result<ExitStatus> {
    let recurse = ctx.repo.config.boolean("submodule.recurse", false)?;
    if recurse && ctx.repo.config.boolean("core.sparsecheckout", false)? {
        return Err(Error::unsupported("read-tree worktree options"));
    }
    let opts = Options {
        tree: Some(target.as_bytes()),
        update: true,
        merge: true,
        recurse,
        preserve_staged: true,
        ..Options::default()
    };
    match ctx.repo.layout.format {
        Format::Sha1 => apply::<Sha1>(ctx, opts, Some(verify)),
        Format::Sha256 => apply::<Sha256>(ctx, opts, Some(verify)),
    }
}

fn apply<H: HashKind>(
    ctx: &Context<'_>,
    opts: Options<'_>,
    verify: Option<&dyn Fn() -> Result<()>>,
) -> Result<ExitStatus> {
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
    let tree = |name: &[u8]| revision::tree(&objects, revision::resolve::<H>(ctx, name)?.id, &mut Vec::new());
    let root = opts.tree.map(tree).transpose()?;
    let empty = fori_core::hash_object::<H>(fori_core::ObjectKind::Tree, b"")?;
    let mut earlier =
        opts.earlier.iter().map(|name| tree(name).map(|id| (id != empty).then_some(id))).collect::<Result<Vec<_>>>()?;
    if let Some(prefix) = opts.prefix
        && !(opts.update && config.boolean("core.sparsecheckout", false)? && config.boolean("index.sparse", false)?)
    {
        return prefix_update(
            ctx,
            &objects,
            root.ok_or_else(|| Error::invalid("missing checkout tree"))?,
            prefix,
            hfs,
            &opts,
        );
    }
    if opts.update {
        use crate::switch::{Operation, unpack_transition};
        let op = if opts.reset {
            Operation::UnpackReset
        } else if earlier.is_empty() && config.boolean("core.sparsecheckout", false)? {
            if opts.preserve_staged { Operation::Reapply } else { Operation::UnpackSparseUpdate }
        } else if earlier.is_empty() {
            Operation::UnpackOne
        } else {
            Operation::UnpackTwo
        };
        let to = root.ok_or_else(|| Error::invalid("missing checkout tree"))?;
        if !opts.reset
            && (!opts.dry_run || earlier.is_empty())
            && config.boolean("core.sparsecheckout", false)?
            && config.boolean("index.sparse", false)?
        {
            return sparse_update(ctx, &objects, &earlier, to, &opts, verify);
        }
        if earlier.len() > 1 || !earlier.is_empty() && (opts.reset || config.boolean("core.sparsecheckout", false)?) {
            let ours = earlier.pop().flatten();
            return multi(ctx, &objects, &earlier, ours, root.filter(|id| *id != empty), &opts);
        }
        let from = earlier.pop().flatten();
        let applied = unpack_transition(ctx, &objects, from, to, op, (opts.recurse, opts.dry_run), verify)?;
        return if applied { Ok(ExitStatus::Success) } else { Ok(ExitStatus::Fatal) };
    }
    let root = root.filter(|id| *id != empty);
    let plain = !opts.merge && !opts.reset;
    if !plain && !earlier.is_empty() {
        let ours = earlier.pop().flatten();
        return multi(ctx, &objects, &earlier, ours, root, &opts);
    }
    if opts.verify_worktree {
        return multi(ctx, &objects, &[], None, root, &opts);
    }
    let store = Store(&objects).materialize(ctx)?;
    let snapshot = crate::stage::Snapshot::<H>::read_for_replacement(&ctx.repo.layout.index_file, plain)?;
    let snapshot = if snapshot.index.has_sparse_directories() && (plain || opts.reset) {
        crate::sparse_checkout::expand_snapshot(ctx, snapshot)?.0
    } else {
        snapshot
    };
    let base = &snapshot;
    // Those extensions can depend on which old paths survived.
    let replace = plain
        && !opts.dry_run
        && base.index.shared_base().is_none()
        && [b"sdir", b"FSMN", b"UNTR"].into_iter().all(|tag| base.index.extension(tag).is_none())
        && ctx.repo.untracked_policy()?.setting != fori_repo::UntrackedPolicy::Write;
    let mut updates = Updates::for_image(base);
    let mut cursor = base.index.cursor();
    let mut current = if replace { None } else { cursor.advance()? };
    let mut stage = |path: &[u8], item: Item<H>| {
        let checked = RepoPath::checked(path, hfs, ntfs)?;
        if item.mode == 0o120000 {
            checked.check_symlink(hfs, ntfs)?;
        }
        if replace {
            updates.push(path, Action::Stage(0, item.id, item.mode, StatData::default(), Default::default()));
            return Ok(());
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
    };
    let payload = if earlier.is_empty() {
        Some(unpack(&store, root, &mut stage)?)
    } else {
        let mut entries = std::collections::BTreeMap::new();
        let mut directories = std::collections::BTreeSet::new();
        for tree in earlier.into_iter().chain([root]) {
            unpack_except(
                &store,
                tree,
                |path, item| {
                    entries.insert(path.to_vec(), item);
                    Ok(())
                },
                |path, _| {
                    directories
                        .insert(path.strip_suffix(b"/").ok_or_else(|| Error::corrupt("unpack directory"))?.to_vec());
                    Ok(false)
                },
            )?;
        }
        // A later tree supplies an exact duplicate; a directory in any tree
        // supplies the children instead of a competing file at that name.
        for (path, item) in entries {
            if !directories.contains(&path) {
                stage(&path, item)?;
            }
        }
        None
    };
    if !replace {
        remove_until(&mut cursor, &mut current, None, &mut updates, opts.merge)?;
    }
    updates.force_write = true;
    updates.discard_undo = true;
    updates.updated_workdir = true;
    // Plain read-tree removes every old entry or stages its replacement
    // with zero stat data. Git only checks raciness on the output entries.
    updates.replace_stats = plain;
    updates.replace_all = replace;
    if !opts.dry_run {
        if !updates.replace_stats && !base.index.racy().is_empty() && ctx.repo.layout.worktree.is_some() {
            let mut cleaner = crate::cleaner(&ctx.repo, &base.index)?;
            crate::effects::index::preflight_racy(base, &mut cleaner)?;
        }
        let payload = if let Some(payload) = payload {
            payload
        } else {
            let image = updates.project(ctx, &snapshot)?;
            crate::switch::repair_cache(&Store(&objects), &image.splice(&[], &Default::default())?, None)?
        };
        let mut checked = LockedIndex::after_preflight(ctx, snapshot)?.check(ctx, updates)?;
        checked.prime(ctx, &payload)?;
        checked.publish(ctx)?;
    }
    Ok(ExitStatus::Success)
}

// A bind merge keeps the old index, including staged changes, rather than
// switching to the incoming tree. Only plan additions under an unused prefix.
fn prefix_update<H: HashKind>(
    ctx: &Context<'_>,
    objects: &fori_odb::ObjectStore<H>,
    root: Id<H>,
    prefix: &[u8],
    hfs: bool,
    opts: &Options<'_>,
) -> Result<ExitStatus> {
    use crate::checkout_index;
    use fori_work::checkout::{Decision, Disk, Mode, PathState, Trees, Worktree, plan};
    if prefix.starts_with(b"/") {
        return Err(Error::invalid("read-tree prefix cannot start with '/'"));
    }
    let prefix = prefix.strip_suffix(b"/").unwrap_or(prefix);
    let path = (!prefix.is_empty()).then(|| RepoPath::checked(prefix, hfs, true)).transpose()?;
    let snapshot = crate::stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    // With a sparse index Git stores each directory below the prefix that
    // is outside the cone as excluded.
    let excludes = (!opts.update && snapshot.index.extension(b"sdir").is_some())
        .then(|| crate::sparse_checkout::Rules::open(ctx))
        .transpose()?
        .flatten();
    let snapshot = if !opts.update { crate::sparse_checkout::expand_snapshot(ctx, snapshot)?.0 } else { snapshot };
    if path.is_none() && (opts.update || !snapshot.index.is_empty()) {
        return Err(Error::unsupported("read-tree empty prefix with existing destinations"));
    }
    if !opts.update && opts.verify_worktree {
        ctx.root()?;
    }
    if opts.update {
        if ctx.repo.config.boolean("core.sparsecheckout", false)? {
            crate::merge::preflight::sparse_merge(ctx, &snapshot.index)?;
        } else {
            crate::merge::preflight::checked_index(ctx, &snapshot.index, false)?;
        }
    }
    if !ctx.repo.layout.prefix.is_empty()
        || snapshot.index.extension(b"sdir").is_some()
        || snapshot.index.conflicts().len() != 0
        || !snapshot.index.directory(prefix).is_empty()
    {
        return Err(Error::unsupported("occupied or unsafe read-tree prefix"));
    }
    let mut cursor = snapshot.index.cursor();
    for end in
        prefix.iter().enumerate().filter_map(|(i, &b)| (b == b'/').then_some(i)).chain(path.map(|_| prefix.len()))
    {
        if cursor.get(&prefix[..end], 0)?.is_some() {
            return Err(Error::unsupported("tracked read-tree prefix"));
        }
    }
    let refreshed =
        if opts.update && !opts.dry_run { checkout_index::promised(ctx, objects, || Ok(vec![root]))? } else { None };
    let objects = refreshed.as_ref().unwrap_or(objects);
    let trees = Store(objects).materialize(ctx)?;
    if !trees.can_skip_subtrees() {
        return Err(Error::unsupported("prefixed read-tree with replacements"));
    }
    let mut rows = crate::restore::Leaves::default();
    let mut prefixed = prefix.to_vec();
    if path.is_some() {
        prefixed.push(b'/');
    }
    let base_len = prefixed.len();
    unpack(&trees, Some(root), |name, item| {
        if opts.update
            && (!matches!(item.mode, 0o100644 | 0o100755)
                || name.rsplit(|&b| b == b'/').next() == Some(b".gitattributes"))
        {
            return Err(Error::unsupported("unsafe prefixed read-tree entry"));
        }
        prefixed.truncate(base_len);
        prefixed.extend_from_slice(name);
        let path = RepoPath::checked(&prefixed, hfs, true)?;
        if item.mode == 0o120000 {
            path.check_symlink(hfs, true)?;
        }
        rows.push(&prefixed, item);
        Ok(())
    })?;
    if !opts.update {
        if !opts.dry_run {
            let mut updates = Updates::for_image(&snapshot);
            updates.force_write = true;
            updates.discard_undo = true;
            for i in 0.. {
                let Some((name, item)) = rows.get(i)? else { break };
                let skip_worktree = excludes.as_ref().is_some_and(|rules| {
                    name.get(base_len..).is_some_and(|tail| tail.contains(&b'/')) && !rules.includes(name)
                });
                let flags = fori_index::Flags { skip_worktree, ..Default::default() };
                updates.push(name, Action::Stage(0, item.id, item.mode, Default::default(), flags));
            }
            if !snapshot.index.racy().is_empty() && ctx.repo.layout.worktree.is_some() {
                let mut cleaner = crate::cleaner(&ctx.repo, &snapshot.index)?;
                crate::effects::index::preflight_racy(&snapshot, &mut cleaner)?;
            }
            let projected = updates.project(ctx, &snapshot)?;
            let cache =
                crate::switch::repair_cache(&Store(objects), &projected.splice(&[], &Default::default())?, None)?;
            let mut checked = LockedIndex::after_preflight(ctx, snapshot)?.check(ctx, updates)?;
            checked.prime(ctx, &cache)?;
            checked.publish(ctx)?;
        }
        return Ok(ExitStatus::Success);
    }
    let path = path.ok_or_else(|| Error::invalid("missing read-tree working prefix"))?;
    let work = Worktree::open(ctx.root()?, &ctx.repo.config)?;
    // Failed publication can leave empty parent directories. Reuse them,
    // but never delete a file or directory to make room for an addition.
    if work.blocker(path)?.is_some() {
        return Err(Error::unsupported("occupied read-tree prefix"));
    }
    let present = work.stat(path)?;
    if present.is_some_and(|file| file.mode & 0o170000 != DIRECTORY)
        || present.is_some() && !work.vacant_after(path, |_| false)?
    {
        return Err(Error::unsupported("occupied read-tree prefix"));
    }
    let sparse = crate::sparse_checkout::Rules::snapshot(&ctx.repo)?;
    let patterns = sparse.as_ref().map(|(_, data)| data.as_slice());
    let excluded = |name: &[u8]| sparse.as_ref().is_some_and(|(rules, _)| !rules.includes(name));
    let mut paths = Vec::new();
    let mut rows_len = 0;
    for i in 0.. {
        let Some((name, item)) = rows.get(i)? else { break };
        rows_len += 1;
        if !excluded(name) {
            let path = RepoPath::checked(name, hfs, true)?;
            paths.push(PathState { path, trees: Trees::One, index: None, target: Some(item), disk: Disk::Missing });
        }
    }
    let Decision::Ready(plan) = plan(paths, Mode::Protect { overwrite_ignored: false })? else {
        return Err(Error::unsupported("unsafe prefixed read-tree addition"));
    };
    crate::effects::index::check_checkout(ctx, &plan)?;
    if opts.dry_run {
        return Ok(ExitStatus::Success);
    }
    let mut attrs = fori_work::Cleaner::prefix_attributes(
        &ctx.repo,
        &snapshot.index,
        checkout_index::blobs(objects, "expected attribute blob"),
        path,
    )?;
    let mut prepared = checkout_index::prepare_with_attributes(
        ctx,
        objects,
        &snapshot,
        None,
        &plan,
        checkout_index::Rules::Prefix(&mut attrs),
    )?;
    if !snapshot.index.racy().is_empty() {
        let mut cleaner = crate::cleaner(&ctx.repo, &snapshot.index)?;
        crate::effects::index::preflight_racy(&snapshot, &mut cleaner)?;
    }
    let cache = crate::switch::checkout_cache(&Store(objects), &snapshot.index, &plan, None)?;
    let blobs = checkout_index::promised(ctx, objects, || Ok(plan.files.iter().map(|(_, item)| item.id).collect()))?;
    let objects = blobs.as_ref().unwrap_or(objects);
    prepared.check_blobs(objects, &plan)?;
    let lock = LockedIndex::reserve(ctx, &snapshot)?;
    prepared.prefilter(ctx, &snapshot, &plan, |id, data| crate::merge::read_blob(objects, id, data))?;
    let cleanup = prepared.cleanup_for_unpack(&snapshot, &plan);
    verify_rules(ctx, patterns)?;
    if work.stat(path)? != present {
        return Err(Error::invalid("read-tree prefix changed during preflight"));
    }
    if present.is_some() {
        for (name, _) in &plan.files {
            if work.stat(*name)?.is_some() {
                return Err(Error::unsupported("obstructed prefixed read-tree entry"));
            }
        }
    }
    let stats = checkout_index::materialize(ctx, objects, prepared, &work, &plan)?;
    let mut updates = Updates::for_image(&snapshot);
    updates.force_write = true;
    updates.updated_workdir = true;
    updates.discard_undo = true;
    for ((name, item), &stat) in plan.files.iter().zip(&stats) {
        updates.push(name.as_bytes(), Action::Stage(0, item.id, item.mode, stat, Default::default()));
    }
    for i in 0.. {
        let Some((name, item)) = rows.get(i)? else { break };
        if excluded(name) {
            let flags = fori_index::Flags { skip_worktree: true, ..Default::default() };
            updates.push(name, Action::Stage(0, item.id, item.mode, Default::default(), flags));
        }
    }
    // The plan's cache tree does not count the excluded rows.
    let cache = if plan.files.len() == rows_len {
        cache
    } else {
        let image = updates.project(ctx, &snapshot)?;
        crate::switch::repair_cache(&Store(objects), &image.splice(&[], &Default::default())?, None)?
    };
    (|| {
        verify_rules(ctx, patterns)?;
        if !snapshot.unchanged(&ctx.repo.layout.index_file) {
            return Err(Error::invalid(crate::effects::index::STALE_PLAN));
        }
        let mut checked = lock.bind(snapshot)?.check(ctx, updates)?;
        checked.prime(ctx, &cache)?;
        checked.publish(ctx)
    })()
    .inspect_err(|_| cleanup(ctx, &work, &stats))?;
    Ok(ExitStatus::Success)
}

pub(super) fn verify_rules(ctx: &Context<'_>, patterns: Option<&[u8]>) -> Result<()> {
    let repo = crate::sparse_checkout::current_repo(ctx)?;
    if repo.config.boolean("core.sparsecheckout", false)? != patterns.is_some() {
        return Err(Error::invalid("sparse settings changed during read-tree"));
    }
    if patterns.is_none() {
        return Ok(());
    }
    for key in ["core.sparsecheckoutcone", "index.sparse"] {
        if repo.config.boolean(key, false)? != ctx.repo.config.boolean(key, false)? {
            return Err(Error::invalid("sparse settings changed during read-tree"));
        }
    }
    crate::sparse_checkout::verify_patterns(ctx, patterns, "read-tree")
}

// Only combine disjoint changes. read-tree must not resolve a content conflict
// like a porcelain merge would, or write any objects before checking the index.
fn sparse_update<H: HashKind>(
    ctx: &Context<'_>,
    objects: &fori_odb::ObjectStore<H>,
    earlier: &[Option<Id<H>>],
    theirs: Id<H>,
    opts: &Options<'_>,
    verify: Option<&dyn Fn() -> Result<()>>,
) -> Result<ExitStatus> {
    let prefix = opts.prefix;
    use crate::merge::preflight;
    use fori_work::checkout::{Decision, Disk, Mode, PathState, Trees, Worktree, plan};
    let head =
        revision::head::<H>(&ctx.repo.layout)?.id.ok_or_else(|| Error::unsupported("unborn sparse read-tree"))?;
    let ours = revision::tree(objects, head, &mut Vec::new())?;
    if earlier.is_empty() && prefix.is_none() && ours == theirs {
        // A one-tree merge reapplies patterns to explicit paths without recollapsing them.
        let applied = crate::switch::unpack_transition(
            ctx,
            objects,
            None,
            theirs,
            crate::switch::Operation::Reapply,
            (false, opts.dry_run),
            verify,
        )?;
        return Ok(if applied { ExitStatus::Success } else { ExitStatus::Fatal });
    }
    let mut snapshot = crate::stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    if let Some(verify) = verify {
        verify()?;
    }
    let (rules, patterns) =
        snapshot.sparse_rules_with_patterns(ctx)?.ok_or_else(|| Error::unsupported("read-tree without sparse rows"))?;
    preflight::sparse_merge(ctx, &snapshot.index)?;
    if snapshot.index.conflicts().len() != 0 {
        return Err(Error::unsupported("unmerged sparse read-tree index"));
    }
    let base = match earlier {
        [] => ours,
        [Some(base)] => *base,
        [Some(base), Some(left)] if *left == ours => *base,
        _ => return Err(Error::unsupported("sparse read-tree with non-HEAD side")),
    };
    let trees = Store(objects).materialize(ctx)?;
    if !trees.can_skip_subtrees() || !fori_diff::merge::staged_paths(&trees, ours, &snapshot.index)?.is_empty() {
        return Err(Error::unsupported("sparse read-tree with replacements or staged changes"));
    }
    let work = Worktree::open(ctx.root()?, &ctx.repo.config)?;
    for slot in snapshot.index.slots() {
        let e = snapshot.index.entry(slot)?;
        let name = e.path.strip_suffix(b"/").unwrap_or(e.path);
        if e.flags.skip_worktree == rules.includes_entry(e.path, e.mode == 0o160000)
            || e.flags.skip_worktree && work.stat(RepoPath::new(name)?)?.is_some()
        {
            return Err(Error::unsupported("materialized or stale sparse read-tree entry"));
        }
    }
    let incoming = theirs;
    let theirs = if prefix.is_some() { ours } else { theirs };
    let mut local = std::collections::BTreeSet::new();
    fori_diff::tree_to_tree(&trees, Some(base), Some(ours), |c| {
        local.insert(c.path.to_vec());
        Ok(())
    })?;
    fori_diff::tree_to_tree(&trees, Some(base), Some(theirs), |c| {
        if local.contains(c.path)
            || c.after.is_none_or(|e| e.mode & 0o170000 != 0o100000)
            || c.before.is_some_and(|e| e.mode & 0o170000 != 0o100000 || rules.includes(c.path))
            || c.path.rsplit(|b| *b == b'/').next() == Some(b".gitattributes")
        {
            return Err(Error::unsupported("overlapping or destructive sparse read-tree"));
        }
        Ok(())
    })?;
    let merged = crate::merge::replay_trees(&ctx.repo, objects, &snapshot.index, ours)?(
        [base, ours, theirs],
        &fori_diff::merge::Options { renames: None, ..Default::default() },
        &Default::default(),
    )?;
    if !merged.plan.clean() || !merged.plan.blobs.is_empty() {
        return Err(Error::unsupported("sparse read-tree conflict"));
    }
    let proposed = preflight::Proposed { trees: &trees, plan: Some(&merged.plan) };
    let mut rows = std::collections::BTreeMap::new();
    let mut dirs = Vec::new();
    unpack_except(
        &proposed,
        Some(merged.root),
        |path, item| {
            if !rules.includes(path) {
                return Err(Error::unsupported("sparse read-tree explicit excluded path"));
            }
            rows.insert(path.to_vec(), item);
            Ok(())
        },
        |dir, id| {
            if rules.descend(dir) {
                return Ok(false);
            }
            let name = dir.strip_suffix(b"/").ok_or_else(|| Error::corrupt("sparse directory"))?;
            if work.stat(RepoPath::new(name)?)?.is_some() {
                return Err(Error::unsupported("populated read-tree directory"));
            }
            dirs.push((dir.to_vec(), Item { mode: DIRECTORY, id }));
            Ok(true)
        },
    )?;
    rows.extend(dirs);
    if let Some(prefix) = prefix {
        let prefix = prefix.strip_suffix(b"/").unwrap_or(prefix);
        RepoPath::new(prefix)?;
        if !ctx.repo.layout.prefix.is_empty()
            || !rules.covers_subtree(prefix)
            || work.stat(RepoPath::new(prefix)?)?.is_some()
            || !snapshot.index.directory(prefix).is_empty()
        {
            return Err(Error::unsupported("occupied or excluded read-tree prefix"));
        }
        unpack(&trees, Some(incoming), |path, item| {
            let name = [prefix, b"/", path].concat();
            if item.mode & 0o170000 != 0o100000
                || !rules.includes(&name)
                || path.ends_with(b".gitattributes")
                || rows.insert(name, item).is_some()
            {
                return Err(Error::unsupported("unsafe prefixed read-tree entry"));
            }
            Ok(())
        })?;
    }
    let mut writer = snapshot.index.sparse_writer(true)?;
    let mut cursor = snapshot.index.cursor();
    let mut paths = Vec::new();
    for (name, &item) in &rows {
        let prior = cursor.get(name, 0)?;
        if item.mode != DIRECTORY && prior.is_none() {
            let path = RepoPath::new(name)?;
            if work.blocker(path)?.is_some() || work.stat(path)?.is_some() {
                return Err(Error::unsupported("obstructed sparse read-tree addition"));
            }
            if objects.header(&item.id)?.0 != fori_core::ObjectKind::Blob {
                return Err(Error::corrupt("invalid read-tree blob"));
            }
            paths.push(PathState { path, trees: Trees::One, index: None, target: Some(item), disk: Disk::Missing });
        }
        writer.push(Entry {
            path: name,
            mode: item.mode,
            id: item.id,
            stage: 0,
            flags: fori_index::Flags { skip_worktree: item.mode == DIRECTORY, ..Default::default() },
            stat: prior.filter(|e| e.id == item.id).map(|e| e.stat).unwrap_or_default(),
        })?;
    }
    let Decision::Ready(plan) = plan(paths, Mode::Protect { overwrite_ignored: false })? else {
        return Err(Error::unsupported("unsafe sparse read-tree addition"));
    };
    crate::effects::index::check_checkout(ctx, &plan)?;
    if opts.dry_run {
        return Ok(ExitStatus::Success);
    }
    let prepared = crate::checkout_index::prepare_paths(ctx, objects, &snapshot, None, &plan, true)?;
    if prepared.has_filters() {
        return Err(Error::unsupported("filtered sparse read-tree"));
    }
    let mut pending = crate::apply::SparseTrees::new(objects);
    for (id, bytes) in &merged.plan.trees {
        if pending.leaf(fori_core::ObjectKind::Tree, bytes)? != *id {
            return Err(Error::corrupt("sparse read-tree object"));
        }
    }
    let image = fori_index::Image::<H>::open(writer.finish(None, false)?, snapshot.timestamp(), false)?;
    let splice = image.splice(&[], &Default::default())?.discard_tree();
    let (root, payload) = fori_diff::trees_for_splice(&pending, &splice)?;
    if prefix.is_none() && root != merged.root {
        return Err(Error::corrupt("sparse read-tree projection"));
    }
    let mut bytes = Vec::new();
    splice.write(Some(&payload), &mut bytes)?;
    let lock = LockedIndex::reserve(ctx, &snapshot)?;
    let check_index = crate::checkout_index::index_guard(&snapshot);
    let cleanup = prepared.cleanup_for_unpack(&snapshot, &plan);
    snapshot.index = fori_index::Image::open(bytes, snapshot.timestamp(), false)?;
    let mut updates = Updates::for_image(&snapshot);
    updates.force_write = true;
    updates.updated_workdir = true;
    updates.discard_undo = true;
    for (path, item) in &plan.files {
        updates.push(path.as_bytes(), Action::Stage(0, item.id, item.mode, Default::default(), Default::default()));
    }
    let mut written = Vec::new();
    let checked = lock.bind(snapshot)?.check(ctx, updates)?;
    checked
        .publish_sparse(ctx, None, || {
            verify_rules(ctx, Some(&patterns))?;
            if let Some(verify) = verify {
                verify()?;
            }
            written = crate::checkout_index::materialize(ctx, objects, prepared, &work, &plan)?;
            verify_rules(ctx, Some(&patterns))?;
            if let Some(verify) = verify {
                verify()?;
            }
            check_index(ctx)?;
            pending.commit()?;
            Ok(plan.files.iter().zip(&written).map(|((p, _), &s)| (p.as_bytes().to_vec(), s)).collect())
        })
        .inspect_err(|_| cleanup(ctx, &work, &written))?;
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
    objects: &fori_odb::ObjectStore<H>,
    ancestors: &[Option<Id<H>>],
    ours: Option<Id<H>>,
    theirs: Option<Id<H>>,
    opts: &Options<'_>,
) -> Result<ExitStatus> {
    use crate::{checkout_index, restore::Leaves, stage::Snapshot};
    use fori_work::checkout::{Change, Decision, Disk, Mode, PathState, Trees, Worktree, plan};
    let store = &Store(objects).materialize(ctx)?;
    let snapshot = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let snapshot =
        if opts.dry_run || !opts.update { crate::sparse_checkout::expand_snapshot(ctx, snapshot)?.0 } else { snapshot };
    if snapshot.index.conflicts().len() != 0 && !opts.reset {
        return Err(Error::invalid("you need to resolve your current index first"));
    }
    let mut entry_names = Vec::new();
    // The lock consumes the snapshot. Keep names of conflict rows that might
    // need removal even when none of the input trees mentions them.
    for slot in snapshot.index.conflicts() {
        let name = snapshot.index.entry(slot)?.path;
        if entry_names.last().is_none_or(|prev: &Vec<u8>| prev.as_slice() != name) {
            entry_names.push(name.to_vec());
        }
    }
    let mut paths = Vec::new();
    let mut observed = std::collections::BTreeMap::new();
    let mut sparse = None;
    let work = if opts.update {
        if !store.can_skip_subtrees() || snapshot.index.extension(b"sdir").is_some() {
            return Err(Error::unsupported("read-tree update with replacements or collapsed entries"));
        }
        sparse = crate::sparse_checkout::Rules::snapshot(&ctx.repo)?;
        Some(Worktree::open(ctx.root()?, &ctx.repo.config)?)
    } else {
        None
    };
    let mut verifier = if opts.verify_worktree || opts.update {
        if opts.recurse {
            return Err(Error::unsupported("recursive read-tree verification"));
        }
        Some((crate::cleaner(&ctx.repo, &snapshot.index)?, crate::effects::index::policy(ctx)?))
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
    let mut rows = std::collections::BTreeSet::new();
    let mut ignore = None;
    let hfs = ctx.repo.config.boolean("core.protecthfs", cfg!(target_os = "macos"))?;
    let common = ancestors.iter().map(|&tree| Leaves::read(store, tree)).collect::<Result<Vec<_>>>()?;
    let left = Leaves::read(store, ours)?;
    let right = Leaves::read(store, theirs)?;
    let mut at = vec![0usize; common.len()];
    let (mut j, mut k) = (0, 0);
    loop {
        let a = common.iter().zip(&at).map(|(tree, &i)| tree.get(i)).collect::<Result<Vec<_>>>()?;
        let (b, c) = (left.get(j)?, right.get(k)?);
        let Some(path) = a.iter().copied().chain([b, c]).flatten().map(|e| e.0).chain(entry.map(|e| e.path)).min()
        else {
            break;
        };
        let take = |e: Option<(&[u8], Item<H>)>, n: &mut usize| {
            e.filter(|e| e.0 == path).map(|e| {
                *n = n.saturating_add(1);
                e.1
            })
        };
        let bases: Vec<_> = a.iter().zip(&mut at).map(|(&e, i)| take(e, i)).collect();
        let old = take(b, &mut j);
        let target = take(c, &mut k);
        let cached = entry.filter(|e| e.path == path);
        while entry.is_some_and(|e| e.path == path) {
            entry = cursor.advance()?;
        }
        let conflicted = cached.is_some_and(|e| e.stage != 0);
        let excluded = sparse.as_ref().is_some_and(|(rules, _)| !rules.includes(path));
        if cached.is_some_and(|e| e.flags.intent_to_add || opts.update && e.flags.skip_worktree != excluded) {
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
        let first = bases.iter().copied().flatten().next();
        let aggressive = opts.aggressive;
        // Several ancestors: a side is unchanged when any of them has it.
        // An ancestor with a file or directory in the way of this path differs
        // from a side that merely lacks it.
        let mut absent = false;
        if bases.len() > 1 || first.is_none() {
            for ((tree, &e), (item, &i)) in common.iter().zip(&a).zip(bases.iter().zip(&at)) {
                absent |= item.is_none() && !directory(tree, e, i)?;
            }
        }
        let has = |side: Option<Item<H>>| if side.is_some() { bases.contains(&side) } else { absent };
        let ours_match = old != target && has(old);
        let theirs_match = old != target && has(target);
        let base = if bases.len() < 2 {
            first
        } else if target.is_some() && ours_match && !theirs_match {
            old
        } else if old.is_some() && theirs_match && !ours_match {
            target
        } else if old.is_none() && target.is_none() && bases.contains(&None) {
            None
        } else if aggressive && target.is_none() && ours_match {
            old
        } else if aggressive && old.is_none() && theirs_match {
            target
        } else {
            first
        };
        // Both sides are old versions: neither wins and no ancestor is kept.
        let both_old =
            bases.len() > 1 && ours_match && theirs_match && !(aggressive && (old.is_none() || target.is_none()));
        let trees = if !ancestors.is_empty() {
            Trees::Three {
                base,
                ours: old,
                ours_directory: old.is_none() && target.is_some() && directory(&left, b, j)?,
                theirs_directory: target.is_none() && old.is_some() && directory(&right, c, k)?,
                aggressive,
            }
        } else if opts.earlier.is_empty() {
            Trees::One
        } else {
            Trees::Two { old, initial: snapshot.metadata.is_none() }
        };
        let state = PathState { path: RepoPath::checked(path, hfs, true)?, trees, index, target, disk: Disk::Missing };
        if bases.iter().copied().chain([old, target]).flatten().any(|item| item.mode == 0o120000) {
            state.path.check_symlink(hfs, true)?;
        }
        // Without -u a replaced entry keeps its skip bit, and Git reads no
        // file for an entry that has it.
        let skipped = !opts.update && cached.is_some_and(|e| e.stage == 0 && e.flags.skip_worktree);
        let stage = |n, item: Item<H>| {
            let skip_worktree = excluded || skipped && n == 0;
            Action::Stage(
                n,
                item.id,
                item.mode,
                StatData::default(),
                fori_index::Flags { skip_worktree, ..Default::default() },
            )
        };
        // One side alone is an addition only where no ancestor has a file or
        // directory in its way.
        let in_the_way = !bases.is_empty() && first.is_none() && !absent && old.is_none() != target.is_none();
        let decision = if conflicted {
            Ok(Change::Replace(target))
        } else if both_old || in_the_way {
            if index.is_none() || index == old {
                Ok(Change::Conflict { base: None, ours: old, theirs: target })
            } else {
                Err(())
            }
        } else {
            state.decide(Mode::IndexOnly).map_err(drop).map(|change| match change {
                Change::Conflict { ours, theirs, .. } => Change::Conflict { base: first, ours, theirs },
                other => other,
            })
        };
        let change = match decision {
            Ok(change) => change,
            Err(_) if opts.update => {
                eprintln!(
                    "error: Entry '{}' would be overwritten by merge. Cannot merge.",
                    String::from_utf8_lossy(path)
                );
                return Ok(ExitStatus::Fatal);
            }
            Err(_) => {
                return Err(Error::invalid(format!(
                    "Entry '{}' would be overwritten by merge",
                    String::from_utf8_lossy(path)
                )));
            }
        };
        if let Some(work) = &work
            && !matches!(change, Change::Keep)
        {
            if !matches!(change, Change::Conflict { .. })
                && ([base, old, target, index].into_iter().flatten().any(|e| e.mode == 0o160000)
                    || path.rsplit(|&b| b == b'/').next() == Some(b".gitattributes")
                    || work.blocker(state.path)?.is_some())
            {
                return Err(Error::unsupported("special or obstructed read-tree update"));
            }
            if excluded && (matches!(change, Change::Conflict { .. }) || work.stat(state.path)?.is_some()) {
                return Err(Error::unsupported("conflicted or populated excluded read-tree entry"));
            }
        }
        // A two-tree update also refuses to "remove" an untracked file that
        // only the old tree still names, even though nothing would be written.
        if let Some(work) = &work
            && !opts.reset
            && matches!(trees, Trees::Two { old: Some(_), .. })
            && index.is_none()
            && target.is_none()
            && !crate::switch::below_removal(path, &paths)
        {
            let blocker = work.blocker(state.path)?;
            let candidate = blocker.unwrap_or(state.path);
            if work.stat(candidate)?.is_some_and(|file| file.mode & 0o170000 != 0o040000) {
                crate::switch::report_untracked_removal(candidate);
                return Ok(ExitStatus::Fatal);
            }
        }
        let mut disk = Disk::Missing;
        // Without -u Git checks replaced entries, but never checks for
        // untracked obstructions: no working files will be written.
        if let (Some((cleaner, policy)), Some(e)) = (&mut verifier, cached)
            && !excluded
            && !skipped
            && !matches!(change, Change::Keep)
        {
            if e.flags.assume_valid || e.mode == 0o160000 {
                return Err(Error::unsupported("read-tree special worktree entry"));
            }
            if let Some(file) = cleaner.stat(path)? {
                if opts.reset && file.mode & 0o170000 != 0o100000 {
                    return Err(Error::unsupported("obstructed read-tree reset"));
                }
                if opts.update && matches!(change, Change::Replace(_)) {
                    disk = if conflicted { Disk::Modified } else { Disk::Clean };
                    observed.insert(path.to_vec(), file);
                }
                let status = e.stat.compare(e.mode, &file.stat, file.mode, *policy, e.id == empty, false);
                // Unlike a refresh, verify_uptodate rejects even a pure
                // stat change. Only a racy match needs a content check.
                let mut clean = status == fori_index::Comparison::Clean;
                if !opts.reset && clean && e.stat.is_racy(e.mode, snapshot.timestamp(), policy.nanoseconds) {
                    if cleaner.would_convert(path)? {
                        return Err(Error::unsupported("read-tree racy conversion"));
                    }
                    contents.clear();
                    cleaner.read(path, &file, &mut contents)?;
                    clean = fori_core::hash_object::<H>(fori_core::ObjectKind::Blob, &contents)? == e.id;
                }
                if !opts.reset && !clean {
                    eprintln!("error: Entry '{}' not uptodate. Cannot merge.", String::from_utf8_lossy(path));
                    return Ok(ExitStatus::Fatal);
                }
            }
        }
        if let Some(work) = &work
            && !excluded
            && let Change::Replace(next) = change
        {
            // Borrow the name from a tree, not the snapshot consumed by the index lock.
            let name = a
                .iter()
                .copied()
                .chain([b, c])
                .flatten()
                .find(|e| e.0 == path)
                .map(|e| e.0)
                .or_else(|| {
                    entry_names
                        .binary_search_by(|name| name.as_slice().cmp(path))
                        .ok()
                        .and_then(|i| entry_names.get(i))
                        .map(Vec::as_slice)
                })
                .ok_or_else(|| Error::invalid("missing read-tree path"))?;
            let path = RepoPath::new(name)?;
            // Gone on our side, in the result and in the index: an untracked
            // file of that name is neither written nor removed.
            let unrelated = index.is_none() && next.is_none() && old.is_none();
            if !unrelated
                && index.is_none()
                && let Some(file) = work.stat(path)?
            {
                // As in Git, -u may replace a file that the ignore rules name.
                let expendable = !opts.reset && matches!(file.mode & 0o170000, 0o100000 | 0o120000) && {
                    let global = match &ignore {
                        Some(global) => global,
                        None => ignore.insert(fori_repo::Ignore::open(&ctx.repo)?),
                    };
                    work.ignored(global, path, false)?
                };
                if !expendable && (!opts.reset || file.mode & 0o170000 != 0o100000) {
                    crate::switch::report_untracked(name, false);
                    return Ok(ExitStatus::Fatal);
                }
                disk = Disk::Clean;
                observed.insert(name.to_vec(), file);
            }
            if !unrelated {
                paths.push(PathState { path, trees: Trees::One, index, target: next, disk });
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
                        // As in Git, the later entry of one stage replaces a
                        // file that is in the way of its directory.
                        for (end, _) in path.iter().enumerate().filter(|(_, b)| **b == b'/') {
                            let parent = path.get(..end).unwrap_or_default();
                            if rows.remove(&(parent.to_vec(), n)) {
                                updates.retract(parent, n);
                            }
                        }
                        rows.insert((path.to_vec(), n));
                        updates.push(path, stage(n, item));
                    }
                }
            }
        }
    }
    if let Some(mut work) = work {
        let mode = if opts.reset { Mode::Discard } else { Mode::Protect { overwrite_ignored: false } };
        let Decision::Ready(mut plan) = plan(paths, mode)? else {
            return Err(Error::unsupported("unsafe read-tree checkout"));
        };
        for name in &plan.removals {
            let stat = observed.get(name.as_bytes()).ok_or_else(|| Error::invalid("unverified read-tree removal"))?;
            plan.expected.push(Some(*stat));
        }
        crate::effects::index::check_checkout(ctx, &plan)?;
        if opts.dry_run {
            return Ok(ExitStatus::Success);
        }
        let blobs =
            checkout_index::promised(ctx, objects, || Ok(plan.files.iter().map(|(_, item)| item.id).collect()))?;
        let objects = blobs.as_ref().unwrap_or(objects);
        let prepared = checkout_index::prepare_resolved(ctx, objects, &snapshot, None, &plan, true)?;
        if prepared.has_filters() {
            return Err(Error::unsupported("filtered multi-tree checkout"));
        }
        prepared.check_blobs(objects, &plan)?;
        let cleanup = prepared.cleanup_for_unpack(&snapshot, &plan);
        let check_index = checkout_index::index_guard(&snapshot);
        let patterns = sparse.as_ref().map(|(_, data)| data.as_slice());
        let clean = !updates.discard_tree;
        drop(verifier);
        let mut snapshot = snapshot;
        let lock = LockedIndex::reserve(ctx, &snapshot)?;
        if clean {
            // Repair TREE from the complete result, including paths omitted from the worktree.
            let projected = updates.project(ctx, &snapshot)?;
            let splice = projected.splice(&[], &Default::default())?;
            let cache = crate::switch::repair_cache(&Store(objects), &splice, None)?;
            let mut bytes = Vec::new();
            splice.write(Some(&cache), &mut bytes)?;
            snapshot.index = fori_index::Image::open(bytes, snapshot.timestamp(), false)?;
            updates = Updates::for_image(&snapshot);
            updates.force_write = true;
            updates.updated_workdir = true;
            for (path, item) in &plan.files {
                updates.push(
                    path.as_bytes(),
                    Action::Stage(0, item.id, item.mode, Default::default(), Default::default()),
                );
            }
        }
        let checked = lock.bind(snapshot)?.check(ctx, updates)?;
        if !plan.removals.is_empty() {
            crate::restore::save_inputs(ctx, &mut work, &plan)?;
        }
        let mut written = Vec::new();
        let edit = || {
            verify_rules(ctx, patterns)?;
            for (name, _) in &plan.files {
                if !observed.contains_key(name.as_bytes()) && work.stat(*name)?.is_some() {
                    return Err(Error::invalid("read-tree destination changed during preflight"));
                }
            }
            written = checkout_index::materialize(ctx, objects, prepared, &work, &plan)?;
            verify_rules(ctx, patterns)?;
            check_index(ctx)?;
            Ok(plan.files.iter().zip(&written).map(|((p, _), &s)| (p.as_bytes().to_vec(), s)).collect())
        };
        let result = if clean { checked.publish_sparse(ctx, None, edit) } else { checked.publish_paths(ctx, edit) }
            .inspect_err(|_| cleanup(ctx, &work, &written));
        crate::restore::finish_inputs(&mut work, true, result)?;
    } else if !opts.dry_run {
        drop(verifier);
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
