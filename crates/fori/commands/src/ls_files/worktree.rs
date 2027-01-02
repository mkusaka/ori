use super::Output;
use crate::{Context, revision, stage::Snapshot, working};
use fori_core::{Error, HashKind, Id, ObjectKind, Result, hash_object};
use fori_index::Comparison;
use fori_work::{Cleaner, Observation, ObservedRead, Selection, Untracked, scan_pages};
use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Change {
    Clean,
    Materialized,
    Missing,
    Modified,
}

pub(crate) fn gitlink<H: HashKind>(
    parent: &fori_repo::Repository,
    overrides: &[std::ffi::OsString],
    path: &[u8],
) -> Result<Option<Id<H>>> {
    let root = parent.layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing worktree"))?;
    let cwd = root.join(OsStr::from_bytes(path));
    let git = cwd.join(".git");
    if !git.try_exists().map_err(|e| Error::io("inspect submodule", &cwd, e))? {
        return Ok(None);
    }
    let repo = fori_repo::Repository::discover_child(&cwd, overrides)?;
    if repo.layout.format != parent.layout.format {
        return Err(Error::unsupported("submodule layout"));
    }
    Ok(revision::head::<H>(&repo.layout)?.id)
}

pub(super) fn excludes<H: HashKind>(
    ctx: &Context<'_>,
    opts: &super::Options,
    base: &Snapshot<H>,
    store: &fori_odb::ObjectStore<H>,
) -> Result<fori_repo::Ignore> {
    let mut excludes = if opts.exclude {
        fori_repo::Ignore::open(&ctx.repo)?
    } else {
        fori_repo::Ignore::new(ctx.repo.config.boolean("core.ignorecase", false)?)
    };
    for file in &opts.exclude_files {
        let path = ctx.cwd.join(file);
        let data = std::fs::read(&path).map_err(|e| Error::io("read exclude file", &path, e))?;
        if opts.exclude && data.split(|&c| c == b'\n').any(|line| line.starts_with(b"!")) {
            return Err(Error::unsupported("negated exclude file together with standard excludes"));
        }
        excludes.push(b"", path, &data);
    }
    if opts.per_directory.is_some() || opts.exclude && (opts.others || opts.ignored) {
        let mut data = Vec::new();
        let mut cleaner = crate::cleaner(&ctx.repo, &base.index)?;
        for slot in base.index.slots() {
            let path = base.index.path(slot)?;
            let Some(prefix) = path.strip_suffix(b".gitignore") else { continue };
            if !prefix.is_empty() && !prefix.ends_with(b"/") {
                continue;
            }
            let entry = base.index.entry(slot)?;
            if entry.flags.skip_worktree && entry.mode & 0o170000 == 0o100000 && cleaner.stat(path)?.is_none() {
                if store.read(&entry.id, &mut data)? != ObjectKind::Blob {
                    return Err(Error::corrupt("expected ignore blob"));
                }
                excludes.push(prefix.strip_suffix(b"/").unwrap_or(prefix), OsStr::from_bytes(path).into(), &data);
            }
        }
    }
    if !opts.excludes.is_empty() {
        let patterns = opts.excludes.iter().map(|p| p.as_bytes()).collect::<Vec<_>>().join(&b'\n');
        excludes.command_line(&patterns);
    }
    Ok(excludes)
}

pub(super) fn observe<H: HashKind, F: FnMut(&Id<H>, &mut Vec<u8>) -> Result<()>>(
    ctx: &Context<'_>,
    base: &Snapshot<H>,
    output: &mut Output<'_, H, F>,
    rules: &fori_repo::Ignore,
) -> Result<Vec<Change>> {
    let opts = output.opts;
    let mut dirty = Vec::new();
    if opts.others || opts.killed {
        let listing = fori_work::Listing {
            ignored: opts.ignored.then_some(fori_work::Ignored::Listed),
            directory: opts.directory,
            include_empty: !opts.no_empty_directory,
            paths: (!opts.paths.is_empty()).then_some(&output.paths),
        };
        let leading = output.paths.leading_directory();
        // The display walk uses only rows under the literal common prefix.
        // On a folding filesystem the directory may exist under another spelling.
        let mut prune = !opts.killed
            && !leading.is_empty()
            && !base.index.has_sparse_directories()
            && base.index.directory(leading).is_empty();
        if prune {
            let mut cursor = base.index.cursor();
            for end in memchr::memchr_iter(b'/', leading) {
                if cursor.get(&leading[..end], 0)?.is_some() {
                    prune = false;
                    break;
                }
            }
        }
        let empty;
        let index = if prune {
            empty = fori_index::Image::empty();
            &empty
        } else {
            &base.index
        };
        let scan = fori_work::scan_listing(
            &ctx.repo,
            index,
            rules.clone(),
            opts.exclude || opts.per_directory.is_some(),
            listing,
        )?;
        if opts.others {
            for path in scan.untracked.iter() {
                output.other(path, b"? ")?;
            }
        }
        if opts.killed {
            let mut cursor = base.index.cursor();
            for path in scan.untracked.iter() {
                let mut killed = false;
                for slash in memchr::memchr_iter(b'/', path) {
                    if cursor.get(&path[..slash], 0)?.is_some() {
                        killed = true;
                        break;
                    }
                }
                if !killed {
                    let below = base.index.directory(path);
                    let entry = |i| {
                        let slot = base.index.slot(i).ok_or_else(|| Error::corrupt("missing index entry"))?;
                        base.index.entry(slot)
                    };
                    for i in below.clone() {
                        if entry(i)?.stage == 0 {
                            killed = true;
                            break;
                        }
                    }
                    if killed {
                        for i in (0..below.start).rev() {
                            let previous = entry(i)?;
                            if !previous.path.starts_with(path) {
                                break;
                            }
                            if previous.stage == 0 {
                                return Err(Error::unsupported(
                                    "ls-files killed paths with an intervening index entry",
                                ));
                            }
                        }
                    }
                }
                if killed {
                    output.other(path, b"K ")?;
                }
            }
        }
    }
    let sparse = ctx.repo.layout.worktree.is_some()
        && ctx.repo.config.boolean("core.sparsecheckout", false)?
        && !ctx.repo.config.boolean("sparse.expectfilesoutsideofpatterns", false)?;
    if !(opts.deleted || opts.modified || sparse && opts.cached && (opts.tags || opts.valid)) {
        return Ok(dirty);
    }
    dirty.resize(base.index.len(), Change::Clean);
    let policy = working::policy(ctx)?;
    let mut cleaner = None;
    let timestamp = base.timestamp();
    let mut data = Vec::new();
    let empty = hash_object::<H>(ObjectKind::Blob, b"")?;
    let plan = fori_work::ScanPlan::paths(&ctx.repo, &base.index, &output.paths)?;
    let slots;
    let selection = if plan.active() {
        slots = base.index.slots().filter(|&s| plan.selected(s)).collect::<Vec<_>>();
        Selection::Slots(&slots)
    } else {
        Selection::All(Untracked::No)
    };
    scan_pages(&ctx.repo, &base.index, selection, |page| {
        for (slot, observation) in page.tracked() {
            let entry = base.index.entry(slot)?;
            if entry.flags.skip_worktree && (!sparse || !matches!(observation, Observation::Present(_)))
                || !output.selected(entry.path, super::Candidate::Probe(entry.mode == 0o160000))?
            {
                continue;
            }
            let change = dirty.get_mut(slot.index()).ok_or_else(|| Error::corrupt("missing scan slot"))?;
            let Observation::Present(file) = observation else {
                *change = Change::Missing;
                continue;
            };
            if entry.flags.skip_worktree {
                *change = Change::Materialized;
            }
            if !opts.modified || entry.flags.assume_valid {
                continue;
            }
            let sub = entry.mode == 0o160000
                && file.mode & 0o170000 == 0o040000
                && gitlink::<H>(&ctx.repo, &ctx.overrides, entry.path)?.is_some_and(|head| head != entry.id);
            let comparison = entry.stat.compare(entry.mode, &file.stat, file.mode, policy, entry.id == empty, sub);
            let modified = match comparison {
                _ if entry.flags.intent_to_add => true,
                Comparison::Clean if !entry.stat.is_racy(entry.mode, timestamp, policy.nanoseconds) => false,
                Comparison::ModeChanged | Comparison::TypeChanged => true,
                Comparison::DataChanged if entry.stat.size != 0 || entry.mode == 0o160000 => true,
                _ => {
                    let cleaner = match &mut cleaner {
                        Some(cleaner) => cleaner,
                        None => {
                            let mut reader = output.store.reader();
                            cleaner.insert(Cleaner::with_blobs(&ctx.repo, &base.index, move |id, buf| {
                                if reader.read(id, buf)? != ObjectKind::Blob {
                                    return Err(Error::corrupt("expected blob"));
                                }
                                Ok(())
                            })?)
                        }
                    };
                    match cleaner.read_observed(entry.path, &file, &mut data)? {
                        ObservedRead::Content(read) => {
                            working::mode(&read.stat, Some(entry.mode), policy)? != entry.mode
                                || hash_object::<H>(ObjectKind::Blob, &data)? != entry.id
                        }
                        ObservedRead::Changed(_) => true,
                        // The lstat already succeeded; Git's content check treats a later read failure as modified.
                        ObservedRead::Missing => true,
                    }
                }
            };
            if modified {
                *change = Change::Modified;
            }
        }
        Ok(())
    })?;
    Ok(dirty)
}
