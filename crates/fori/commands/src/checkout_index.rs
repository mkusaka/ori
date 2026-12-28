//! Copy selected index entries to disk. No lock is taken without -u.
use crate::{
    Context, ExitStatus,
    effects::index::{Action, LockedIndex, Updates},
    stage::Snapshot,
};
use fori_core::{Error, Format, HashKind, ObjectKind, RepoPath, Result, Sha1, Sha256};
use fori_diff::Item;
use fori_index::{Comparison, StatData};
use fori_odb::{Batch, Body};
use fori_work::{
    SnapshotAttributes,
    checkout::{Decision, Disk, Mode, PathState, Plan, Smudge, Trees, Worktree, plan},
};
use std::{borrow::Cow, ffi::OsString, os::unix::ffi::OsStrExt};

#[derive(Default)]
struct Options<'a> {
    all: bool,
    force: bool,
    quiet: bool,
    update: bool,
    existing: bool,
    stage: u8,
    paths: Vec<&'a [u8]>,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = Options::default();
    let mut literal = false;
    for arg in args {
        let arg = arg.as_bytes();
        match arg {
            _ if literal => opts.paths.push(arg),
            b"--" => literal = true,
            b"--all" => opts.all = true,
            b"--force" => opts.force = true,
            b"--quiet" => opts.quiet = true,
            b"--index" => opts.update = true,
            b"--no-create" => opts.existing = true,
            b"--stage=1" => opts.stage = 1,
            b"--stage=2" => opts.stage = 2,
            b"--stage=3" => opts.stage = 3,
            [b'-', flags @ ..] if !flags.is_empty() => {
                for flag in flags {
                    match flag {
                        b'a' => opts.all = true,
                        b'f' => opts.force = true,
                        b'u' => opts.update = true,
                        b'q' => opts.quiet = true,
                        b'n' => opts.existing = true,
                        _ => return Err(Error::unsupported("checkout-index option")),
                    }
                }
            }
            _ => opts.paths.push(arg),
        }
    }
    if opts.all && !opts.paths.is_empty() {
        return Err(Error::invalid("git checkout-index: don't mix '--all' and explicit filenames"));
    }
    if opts.stage != 0 && opts.update {
        return Err(Error::unsupported("checkout-index refresh of conflict stages"));
    }
    if ctx.repo.config.boolean("core.sparsecheckout", false)? {
        return Err(Error::unsupported("sparse checkout"));
    }
    match ctx.repo.layout.format {
        Format::Sha1 => checkout::<Sha1>(ctx, opts),
        Format::Sha256 => checkout::<Sha256>(ctx, opts),
    }
}

fn checkout<H: HashKind>(ctx: &Context<'_>, opts: Options<'_>) -> Result<ExitStatus> {
    let tree = Worktree::open(ctx.root()?, &ctx.repo.config)?;
    let lock = opts.update.then(|| LockedIndex::<H>::take(ctx)).transpose()?;
    let snapshot;
    let base = if let Some(held) = &lock {
        held.base()
    } else {
        snapshot = Snapshot::read(&ctx.repo.layout.index_file)?;
        &snapshot
    };
    let mut entries = Vec::new();
    let mut status = ExitStatus::Success;
    let prefix = ctx.repo.layout.prefix.as_slice();
    if opts.all {
        for slot in base.index.slots() {
            let entry = base.index.entry(slot)?;
            if entry.stage == opts.stage && entry.path.starts_with(prefix) && !entry.flags.skip_worktree {
                entries.push(entry);
            }
        }
    } else {
        let mut cursor = base.index.cursor();
        for name in opts.paths {
            let path = [prefix, name].concat();
            RepoPath::new(&path)?;
            if let Some(entry) = cursor.get(&path, opts.stage)? {
                entries.push(entry);
            } else {
                if !opts.quiet {
                    eprintln!("git checkout-index: {} is not in the cache", String::from_utf8_lossy(name));
                }
                status = ExitStatus::Failure;
            }
        }
        entries.sort_unstable_by_key(|entry| entry.path);
        entries.dedup_by_key(|entry| entry.path);
    }
    let policy = ctx.repo.policies()?.stat;
    let store = ctx.objects::<H>()?;
    let mut cleaner =
        fori_work::Cleaner::with_blobs(&ctx.repo, &base.index, |id, data| match store.read(id, data)? {
            ObjectKind::Blob => Ok(()),
            _ => Err(Error::corrupt("expected attribute blob")),
        })?;
    let empty = fori_core::hash_object::<H>(ObjectKind::Blob, b"")?;
    let mut data = Vec::new();
    let mut paths = Vec::new();
    for entry in entries {
        let path = RepoPath::new(entry.path)?;
        let disk = match tree.stat(path)? {
            None if opts.existing => continue,
            None => Disk::Missing,
            Some(actual) => {
                if entry.stat.compare(entry.mode, &actual.stat, actual.mode, policy, entry.id == empty, false)
                    == Comparison::Clean
                {
                    if !entry.stat.is_racy(entry.mode, base.timestamp(), policy.nanoseconds) {
                        continue;
                    }
                    data.clear();
                    cleaner.read(entry.path, &actual, &mut data)?;
                    if fori_core::hash_object::<H>(ObjectKind::Blob, &data)? == entry.id {
                        continue;
                    }
                }
                if !opts.force {
                    if !opts.quiet {
                        eprintln!("{} already exists, no checkout", String::from_utf8_lossy(entry.path));
                    }
                    status = ExitStatus::Failure;
                    continue;
                }
                Disk::Modified
            }
        };
        let target = Some(Item { id: entry.id, mode: entry.mode });
        paths.push(PathState { path, trees: Trees::One, index: target, target, disk });
    }
    let Decision::Ready(plan) = plan(paths, Mode::Discard)? else {
        return Err(Error::invalid("checkout-index refused"));
    };
    let stats = materialize(ctx, &store, base, &tree, &plan)?;
    if opts.update {
        let mut updates = Updates::for_image(base);
        for ((path, _), stat) in plan.files.iter().zip(stats) {
            updates.push(path.as_bytes(), Action::Refresh(stat));
        }
        if let Some(held) = lock {
            held.check(ctx, updates)?.publish(ctx)?;
        }
    }
    Ok(status)
}

fn materialize<H: HashKind>(
    ctx: &Context<'_>,
    store: &fori_odb::ObjectStore<H>,
    base: &Snapshot<H>,
    tree: &Worktree,
    plan: &Plan<'_, H>,
) -> Result<Vec<StatData>> {
    let mut reader = store.reader();
    let config = &ctx.repo.policies()?.conversion;
    let mut attrs = SnapshotAttributes::from_index(&ctx.repo, &base.index, |id, buf| reader.read(id, buf))?;
    let mut recipes = Vec::with_capacity(plan.files.len());
    for (path, item) in &plan.files {
        let recipe = if item.mode & 0o170000 == 0o100000 {
            Smudge::select(&attrs.query(path.as_bytes(), false)?, config)?
        } else {
            None
        };
        recipes.push(recipe);
    }
    let mut recipes = recipes.into_iter();
    let mut page = Batch::new(8 * 1024 * 1024);
    let mut ids = Vec::new();
    let mut scratch = Vec::new();
    tree.execute_pages(plan, |files, writer| {
        ids.clear();
        ids.extend(files.iter().filter(|(_, item)| item.mode != 0o160000).map(|(_, item)| item.id));
        let mut objects = reader.read_into(&ids, &mut page);
        let mut bodies = Vec::with_capacity(files.len());
        for (_, item) in files {
            let mut data = if item.mode == 0o160000 {
                Cow::Borrowed(b"".as_slice())
            } else {
                match objects.next().ok_or_else(|| Error::corrupt("checkout batch"))?? {
                    Body::Bytes(ObjectKind::Blob, bytes) => Cow::Borrowed(bytes),
                    Body::Stream(id) => {
                        let mut data = Vec::new();
                        if reader.read(&id, &mut data)? != ObjectKind::Blob {
                            return Err(Error::corrupt("expected blob"));
                        }
                        Cow::Owned(data)
                    }
                    _ => return Err(Error::corrupt("expected blob")),
                }
            };
            if let Some((recipe, crlf)) = recipes.next().ok_or_else(|| Error::invalid("missing checkout recipe"))? {
                recipe.apply(item.id, data.to_mut(), &mut scratch, crlf)?;
            }
            bodies.push(data);
        }
        writer.write(&bodies)
    })
}
