//! Branch transition: decide under index.lock, write files, publish index,
//! create/reset a branch if needed, then move HEAD and finish branch state.
use crate::{
    Context, ExitStatus, checkout_index,
    effects::{
        index::{Action, LockedIndex, Updates},
        refs,
    },
    restore::Leaves,
    revision,
    stage::Store,
};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, RepoPath, Result, Sha1, Sha256, hash_object};
use fori_diff::Item;
use fori_index::Comparison;
use fori_odb::ObjectStore;
use fori_refs::{Edit, Expected, Follow, RefName, RefStore, Resolved};
use fori_work::checkout::{Change, Decision, Disk, Mode, PathState, Refusal, Trees, Worktree, plan};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

#[derive(Default)]
struct Options<'a> {
    name: Option<&'a [u8]>,
    create: Option<&'a [u8]>,
    replace: bool,
    discard: bool,
    detach: bool,
    quiet: bool,
    checkout: bool,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    parse(ctx, args, false)
}

pub(crate) fn checkout(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    if let Some(pos) = args.iter().position(|arg| arg == "--") {
        let (before, rest) = args.split_at(pos);
        if let Some((_, paths)) = rest.split_first()
            && !paths.is_empty()
        {
            return crate::restore::checkout_paths(ctx, before, paths);
        }
    }
    parse(ctx, args, true)
}

fn parse(ctx: &mut Context<'_>, args: &[OsString], checkout: bool) -> Result<ExitStatus> {
    let mut opts = Options { checkout, ..Options::default() };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            b"--" if args.len() == 0 => break,
            b"--quiet" | b"-q" => opts.quiet = true,
            b"--detach" | b"-d" => opts.detach = true,
            b"--force" | b"-f" | b"--discard-changes" => opts.discard = true,
            b"-qf" | b"-fq" => {
                opts.discard = true;
                opts.quiet = true;
            }
            b"-c" | b"-C" | b"-qc" | b"-qC" | b"--create" | b"--force-create" if !checkout => {
                if opts.create.is_some() {
                    return Ok(ExitStatus::Usage);
                }
                opts.quiet |= arg.as_bytes().starts_with(b"-q");
                opts.replace = arg.as_bytes().ends_with(b"C") || arg == "--force-create";
                let Some(branch) = args.next() else { return Ok(ExitStatus::Usage) };
                opts.create = Some(branch.as_bytes());
            }
            b"-b" | b"-B" | b"-qb" | b"-qB" if checkout => {
                if opts.create.is_some() {
                    return Ok(ExitStatus::Usage);
                }
                opts.quiet |= arg.as_bytes().starts_with(b"-q");
                opts.replace = arg.as_bytes().ends_with(b"B");
                let Some(branch) = args.next() else { return Ok(ExitStatus::Usage) };
                opts.create = Some(branch.as_bytes());
            }
            name if name.starts_with(b"-") && name != b"-" => return Err(Error::unsupported("branch checkout option")),
            name if opts.name.is_none() => opts.name = Some(name),
            _ => return Err(Error::unsupported("checkout paths")),
        }
    }
    if opts.detach && opts.create.is_some() {
        return Err(Error::invalid("cannot create a branch in detached mode"));
    }
    if opts.name.is_none() && opts.create.is_none() && !opts.detach {
        return Err(Error::invalid("missing branch or commit argument"));
    }
    let config = &ctx.repo.config;
    if config.boolean("core.sparsecheckout", false)? || config.boolean("submodule.recurse", false)? {
        return Err(Error::unsupported("sparse or recursive branch checkout"));
    }
    for file in [
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "rebase-apply",
        "rebase-merge",
        "sequencer",
        "BISECT_LOG",
        "MERGE_AUTOSTASH",
        "MERGE_MSG",
        "SQUASH_MSG",
    ] {
        if ctx.repo.layout.git_dir.join(file).try_exists().map_err(|e| Error::io("inspect operation", file, e))? {
            return Err(Error::unsupported("checkout during another operation"));
        }
    }
    let hooks = fori_repo::Hooks::new(&ctx.repo)?;
    if hooks.find("post-checkout").is_some() || hooks.configured("post-checkout")?.next().is_some() {
        return Err(Error::unsupported("post-checkout hook"));
    }
    match ctx.repo.layout.format {
        Format::Sha1 => apply::<Sha1>(ctx, opts),
        Format::Sha256 => apply::<Sha256>(ctx, opts),
    }
}

fn previous<H: HashKind>(store: &dyn RefStore<H>) -> Result<Vec<u8>> {
    let log = store.reflog(RefName::new(b"HEAD")?)?;
    for item in log.entries().rev() {
        if let Some(tail) = item.message.strip_prefix(b"checkout: moving from ")
            && let Some(name) = tail.split(|b| *b == b' ').next().filter(|s| !s.is_empty())
        {
            return Ok(name.to_vec());
        }
    }
    Err(Error::invalid("no previous branch"))
}

struct Destination<H: HashKind> {
    id: Id<H>,
    branch: Option<Vec<u8>>,
    label: Vec<u8>,
    start: Vec<u8>,
    existing: Option<Id<H>>,
}

fn resolve<H: HashKind>(
    ctx: &Context<'_>,
    store: &dyn RefStore<H>,
    opts: &Options<'_>,
    old: &Resolved<H>,
) -> Result<Destination<H>> {
    let start = match opts.name {
        Some(b"-") => previous(store)?,
        name => name.unwrap_or(b"HEAD").to_vec(),
    };
    let label = opts.create.unwrap_or(&start).to_vec();
    if label.is_empty() || label.starts_with(b"-") || (label == b"HEAD" && opts.create.is_some()) {
        return Err(Error::invalid("invalid branch name"));
    }
    let full = [b"refs/heads/".as_slice(), &label].concat();
    let existing = if opts.detach {
        None
    } else if let Ok(name) = RefName::new(&full) {
        store.resolve(name)?.id
    } else {
        None
    };
    let branch = if opts.create.is_some() {
        RefName::new(&full)?;
        if existing.is_some() && !opts.replace {
            return Err(Error::invalid(format!("a branch named '{}' already exists", String::from_utf8_lossy(&label))));
        }
        Some(full)
    } else if existing.is_some() {
        Some(full)
    } else if opts.detach || opts.checkout {
        None
    } else {
        return Err(Error::invalid(format!("invalid reference: {}", String::from_utf8_lossy(&label))));
    };
    if let Some(name) = branch.as_deref().filter(|name| *name != old.name) {
        crate::worktree::check_branch(ctx, store, name)?;
    }
    let id = match (opts.create, existing) {
        (None, Some(id)) => id,
        _ => revision::resolve::<H>(ctx, &start)?.id,
    };
    Ok(Destination { id, branch, label, start, existing })
}

fn apply<H: HashKind>(ctx: &mut Context<'_>, opts: Options<'_>) -> Result<ExitStatus> {
    let store = refs::store::<H>(ctx)?;
    let old = store.resolve(RefName::new(b"HEAD")?)?;
    let target = resolve(ctx, &*store, &opts, &old)?;
    let objects = ctx.objects::<H>()?;
    if objects.header(&target.id)?.0 != ObjectKind::Commit {
        return Err(Error::invalid("not a commit"));
    }
    let mut scratch = Vec::new();
    let from = old.id.map(|id| revision::tree(&objects, id, &mut scratch)).transpose()?;
    let to = revision::tree(&objects, target.id, &mut scratch)?;
    let committer = ctx.repo.config.committer()?;
    refs::log_policy(ctx)?;
    let operation = if opts.discard { Operation::Discard } else { Operation::Switch };
    if !transition(ctx, &objects, from, to, operation, opts.create.is_none())? {
        return Ok(ExitStatus::Failure);
    }
    let old_hex = old.id.unwrap_or_else(Id::null).hex();
    let old_label = old.name.strip_prefix(b"refs/heads/").unwrap_or(old_hex.as_bytes());
    if opts.create.is_some() {
        let name = RefName::new(target.branch.as_deref().ok_or_else(|| Error::invalid("missing branch name"))?)?;
        let reason = if target.existing.is_some() { b"branch: Reset to ".as_slice() } else { b"branch: Created from " };
        let message = [reason, &target.start].concat();
        let edit = Edit {
            name,
            expected: target.existing.map_or(Expected::Missing, Expected::Id),
            change: fori_refs::Change::Set(target.id),
            follow: Follow::NoDeref,
            message: &message,
        };
        refs::publish_as(ctx, &*store, &[edit], &committer)?;
    }
    let message = [b"checkout: moving from ".as_slice(), old_label, b" to ", &target.label].concat();
    let change = match &target.branch {
        Some(name) => fori_refs::Change::Symbolic(RefName::new(name)?),
        None => fori_refs::Change::Set(target.id),
    };
    let edit = Edit {
        name: RefName::new(b"HEAD")?,
        expected: Expected::Any,
        change,
        follow: Follow::NoDeref,
        message: &message,
    };
    refs::publish_as(ctx, &*store, &[edit], &committer)?;
    clear_state(ctx, &*store, &committer)?;
    if !opts.quiet {
        let label = String::from_utf8_lossy(&target.label);
        if target.branch.is_none() {
            eprintln!("HEAD is now at {}", target.id.hex().as_str());
        } else if opts.create.is_some() && target.existing.is_none() {
            eprintln!("Switched to a new branch '{label}'");
        } else if old_label == target.label {
            eprintln!("Already on '{label}'");
        } else {
            eprintln!("Switched to branch '{label}'");
        }
    }
    Ok(ExitStatus::Success)
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Operation {
    Switch,
    Discard,
    Keep,
    Merge,
}

pub(super) fn clear_state<H: HashKind>(ctx: &Context<'_>, store: &dyn RefStore<H>, committer: &[u8]) -> Result<()> {
    // sequencer_post_commit_cleanup and remove_merge_branch_state each
    // issue a deletion, even when AUTO_MERGE is missing.
    refs::cleanup_auto_merge(ctx, store, committer)?;
    for file in ["MERGE_LABELS", "MERGE_RR"] {
        let _ = std::fs::remove_file(ctx.repo.layout.git_dir.join(file));
    }
    refs::cleanup_auto_merge(ctx, store, committer)
}

pub(super) fn transition<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    from: Option<Id<H>>,
    to: Id<H>,
    operation: Operation,
    force_write: bool,
) -> Result<bool> {
    let discard = operation == Operation::Discard;
    let work = Worktree::open(ctx.root()?, &ctx.repo.config)?;
    let lock = LockedIndex::<H>::take(ctx)?;
    let base = lock.base();
    if base.index.conflicts().len() > 0 {
        return Err(Error::unsupported("unmerged checkout"));
    }
    let old = Leaves::read(&Store(objects), from)?;
    let target = Leaves::read(&Store(objects), Some(to))?;
    let mode = if discard { Mode::Discard } else { Mode::Protect { overwrite_ignored: true } };
    let policy = ctx.repo.policies()?.stat;
    let mut cleaner = fori_work::Cleaner::with_blobs(&ctx.repo, &base.index, |id, buf| {
        if objects.read(id, buf)? != ObjectKind::Blob {
            return Err(Error::corrupt("expected blob"));
        }
        Ok(())
    })?;
    let empty = hash_object::<H>(ObjectKind::Blob, b"")?;
    let mut data = Vec::new();
    let mut slots = base.index.slots();
    let mut current = slots.next();
    let mut cached = current.map(|slot| base.index.entry(slot)).transpose()?;
    let (mut left, mut right) = (0usize, 0usize);
    let mut paths = Vec::new();
    let mut prime = true;
    let mut rules = None;
    let mut updates = Updates::for_image(base);
    loop {
        let before = old.get(left)?;
        let after = target.get(right)?;
        let Some(path) = [before.map(|e| e.0), after.map(|e| e.0), cached.map(|e| e.path)].into_iter().flatten().min()
        else {
            break;
        };
        let prior = before.filter(|e| e.0 == path).map(|e| e.1);
        let next = after.filter(|e| e.0 == path).map(|e| e.1);
        if prior.is_some() {
            left = left.saturating_add(1);
        }
        if next.is_some() {
            right = right.saturating_add(1);
        }
        let entry = cached.filter(|e| e.path == path);
        let position = current;
        if let Some(entry) = entry {
            if entry.flags.skip_worktree || entry.flags.intent_to_add || entry.flags.assume_valid {
                return Err(Error::unsupported("checkout special index flags"));
            }
            current = slots.next();
            cached = current.map(|slot| base.index.entry(slot)).transpose()?;
        }
        let trees = if discard || operation == Operation::Merge {
            Trees::One
        } else {
            Trees::Two { old: prior, initial: base.metadata.is_none() }
        };
        let index = entry.map(|e| Item { id: e.id, mode: e.mode });
        let mut state = PathState { path: RepoPath::new(path)?, trees, index, target: next, disk: Disk::Missing };
        if !discard && matches!(state.decide(Mode::IndexOnly), Ok(Change::Keep)) {
            if operation == Operation::Keep && index != next {
                // reset --keep follows the two-tree checkout with an index-only reset.
                updates.push(
                    path,
                    match next {
                        Some(item) => Action::Stage(0, item.id, item.mode, Default::default(), Default::default()),
                        None => Action::Remove,
                    },
                );
            } else {
                prime &= index == next;
            }
            continue;
        }
        if !below_removal(path, &paths)
            && let Some(file) = work.stat(state.path)?
        {
            state.disk = if entry.is_none() && next.is_some() && file.mode & 0o170000 == 0o040000 {
                let mut cursor = base.index.cursor();
                if work.vacant_after(state.path, |leaf| cursor.get(leaf, 0).is_ok_and(|e| e.is_some()))? {
                    Disk::VacatedDirectory
                } else {
                    Disk::Untracked
                }
            } else if let Some(e) = entry {
                let comparison = e.stat.compare(e.mode, &file.stat, file.mode, policy, e.id == empty, false);
                match comparison {
                    Comparison::Clean if !e.stat.is_racy(e.mode, base.timestamp(), policy.nanoseconds) => Disk::Clean,
                    Comparison::Clean | Comparison::CheckContent if !discard => {
                        data.clear();
                        cleaner.read(path, &file, &mut data)?;
                        updates.compared(position.ok_or_else(|| Error::corrupt("missing checkout slot"))?);
                        if hash_object::<H>(ObjectKind::Blob, &data)? == e.id { Disk::Clean } else { Disk::Modified }
                    }
                    _ => Disk::Modified,
                }
            } else if discard {
                Disk::Untracked
            } else {
                let global = match &rules {
                    Some(global) => global,
                    None => rules.insert(fori_repo::Ignore::open(&ctx.repo)?),
                };
                if work.ignored(global, state.path, file.mode & 0o170000 == 0o040000)? {
                    Disk::Ignored
                } else {
                    Disk::Untracked
                }
            };
        }
        paths.push(state);
    }
    let plan = match plan(paths, mode)? {
        Decision::Ready(plan) => plan,
        Decision::Refused(reasons) => {
            report(&reasons);
            return Ok(false);
        }
    };
    let stats = checkout_index::materialize(ctx, objects, base, Some(to), &work, &plan)?;
    // Switching to an existing branch writes even an unchanged index. A
    // branch created from HEAD can instead keep the old image untouched.
    updates.force_write = force_write;
    updates.updated_workdir = true;
    updates.discard_undo = base.index.extension(b"REUC").is_some();
    let mut stats = stats.into_iter();
    for (path, change) in plan.edits {
        let action = match change {
            Change::Replace(None) => Action::Remove,
            Change::Replace(Some(item)) => Action::Stage(
                0,
                item.id,
                item.mode,
                stats.next().ok_or_else(|| Error::invalid("missing written stat"))?,
                Default::default(),
            ),
            _ => return Err(Error::invalid("unexpected switch conflict")),
        };
        updates.push(path.as_bytes(), action);
    }
    let mut checked = lock.check(ctx, updates)?;
    if prime {
        checked.prime(ctx, &target.cache)?;
    }
    checked.publish(ctx)?;
    Ok(true)
}

fn below_removal<H: HashKind>(name: &[u8], earlier: &[PathState<'_, H>]) -> bool {
    name.iter().enumerate().filter(|(_, byte)| **byte == b'/').any(|(i, _)| {
        let Some(parent) = name.get(..i) else { return false };
        earlier
            .binary_search_by(|s| s.path.as_bytes().cmp(parent))
            .ok()
            .and_then(|pos| earlier.get(pos))
            .is_some_and(|s| s.index.is_some() && s.target.is_none())
    })
}

fn report(reasons: &[(RepoPath<'_>, Refusal)]) {
    for untracked in [false, true] {
        let mut items = reasons.iter().filter(|(_, reason)| (*reason == Refusal::Untracked) == untracked).peekable();
        if items.peek().is_none() {
            continue;
        }
        if untracked {
            eprintln!("error: The following untracked working tree files would be overwritten by checkout:");
        } else {
            eprintln!("error: Your local changes to the following files would be overwritten by checkout:");
        }
        for (path, _) in items {
            eprintln!("\t{}", String::from_utf8_lossy(path.as_bytes()));
        }
        if untracked {
            eprintln!("Please move or remove them before you switch branches.");
        } else {
            eprintln!("Please commit your changes or stash them before you switch branches.");
        }
    }
    eprintln!("Aborting");
}
