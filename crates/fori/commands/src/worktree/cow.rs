//! Optional population from the current worktree. Verify candidates before publication.
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;

use crate::Context;
use crate::checkout_index::{self, Prepared};
use crate::effects::claim::{Claimed, rename_new_at};
use crate::stage::Snapshot;
use fori_core::{HashKind, RepoPath, Result};
use fori_diff::Item;
use fori_index::{Entry, StatData, Timestamp};
use fori_odb::ObjectStore;
use fori_work::checkout::{Plan, Worktree};
use rustix::{
    fd::{AsFd, OwnedFd},
    fs::{self, AtFlags, Mode, OFlags},
};
use std::{
    ffi::OsStr,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::Path,
};

fn open(parent: impl AsFd, name: &[u8], extra: OFlags) -> rustix::io::Result<OwnedFd> {
    fs::openat(
        parent,
        name,
        extra | OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
}

fn top(path: &[u8]) -> &[u8] {
    path.split(|&b| b == b'/').next().unwrap_or_default()
}

#[cfg(target_os = "linux")]
const MAX_SIZE: u32 = 8 * 1024 * 1024;

type Targets<'a, H> = [(RepoPath<'a>, Item<H>)];

fn indexed<'a, H: HashKind>(
    index: &'a Snapshot<H>,
    time: Timestamp,
    name: &[u8],
    files: &Targets<'_, H>,
) -> Option<Vec<Entry<'a, H>>> {
    let range = index.index.directory(name);
    if range.len() != files.len() {
        return None;
    }
    files
        .iter()
        .zip(range)
        .map(|((path, item), slot)| {
            let entry = index.index.entry(index.index.slot(slot)?).ok()?;
            (path.as_bytes() == entry.path
                && matches!(item.mode, 0o100644 | 0o100755)
                && entry.mode == item.mode
                && entry.id == item.id
                && !entry.flags.assume_valid
                && !entry.flags.skip_worktree
                && !entry.flags.intent_to_add
                && !entry.stat.is_racy(entry.mode, time, false))
            .then_some(entry)
        })
        .collect()
}

// The caller keeps the candidate descriptor open through the exclusive move.
fn move_candidate(
    sibling: impl AsFd,
    old: &[u8],
    expected: &fs::Stat,
    destination: impl AsFd,
    new: &[u8],
) -> Option<()> {
    let found = fs::statat(&sibling, old, AtFlags::SYMLINK_NOFOLLOW).ok()?;
    if (expected.st_dev, expected.st_ino) != (found.st_dev, found.st_ino) {
        return None;
    }
    #[cfg(target_os = "macos")]
    if (expected.st_ctime, expected.st_ctime_nsec) != (found.st_ctime, found.st_ctime_nsec) {
        return None;
    }
    rename_new_at(sibling, Path::new(OsStr::from_bytes(old)), destination, Path::new(OsStr::from_bytes(new))).ok()
}

fn copy<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    plan: &Plan<'_, H>,
    (source, private): (&fori_repo::Repository, &Claimed),
) -> Option<Vec<StatData>> {
    // shortcut: only lowercase ASCII paths; expand when folded aliases are supported.
    if plan.files.iter().any(|(path, _)| path.as_bytes().iter().any(|b| !b.is_ascii() || b.is_ascii_uppercase())) {
        return None;
    }
    let src = |path: &Path| {
        open(fori_core::open_parent_nofollow(path.parent()?).ok()?, path.file_name()?.as_bytes(), OFlags::DIRECTORY)
            .ok()
    };
    let source_dir = src(source.layout.worktree.as_deref()?)?;
    let destination = src(ctx.root().ok()?)?;
    let parent = fs::fstat(&destination).ok()?;
    if parent.st_dev != fs::fstat(&source_dir).ok()?.st_dev {
        return None;
    }
    let index = Snapshot::<H>::read(&source.layout.index_file).ok()?;
    let time = index.metadata.as_ref()?;
    let time = Timestamp { sec: time.mtime().try_into().ok()?, nsec: time.mtime_nsec().try_into().ok()? };
    if index.index.conflicts().len() != 0 {
        return None;
    }
    let mut stats = vec![StatData::default(); plan.files.len()];
    #[cfg(target_os = "macos")]
    {
        let _ = objects;
        let sibling = private.checkout().ok()?;
        macos::Cloner::new(ctx, parent)?.populate(
            (&source_dir, &destination, sibling.directory_handle().ok()?),
            (&index, time),
            &plan.files,
            &mut stats,
        );
    }
    #[cfg(target_os = "linux")]
    {
        let mut cloner = linux::Cloner::new(ctx, objects, parent)?;
        let mut sibling = None;
        let mut remaining = stats.as_mut_slice();
        for files in plan.files.chunk_by(|(a, _), (b, _)| top(a.as_bytes()) == top(b.as_bytes())) {
            let written = remaining.split_off_mut(..files.len())?;
            let first = files[0].0.as_bytes();
            let name = top(first);
            if first == name {
                continue;
            }
            let Some(entries) = indexed(&index, time, name, files) else { continue };
            let Ok(from) = open(&source_dir, name, OFlags::DIRECTORY) else { continue };
            if sibling.is_none() {
                sibling = private.checkout().ok();
            }
            let Some(fd) = sibling.as_ref().and_then(|dir| dir.directory_handle().ok()) else { break };
            let clone = cloner.copy(&from, fd, name, &entries, written);
            if !index.unchanged(&source.layout.index_file)
                || clone
                    .and_then(|pin| {
                        let expected = fs::fstat(&pin).ok()?;
                        move_candidate(fd, name, &expected, &destination, name)
                    })
                    .is_none()
            {
                written.fill(StatData::default());
            }
        }
    }
    stats.iter().any(|stat| *stat != StatData::default()).then_some(stats)
}

pub(crate) fn materialize<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    mut prepared: Prepared<H>,
    tree: &Worktree,
    plan: &Plan<'_, H>,
    source: (&fori_repo::Repository, &Claimed),
) -> Result<Vec<StatData>> {
    let Some(mut stats) = copy(ctx, prepared.store(objects), plan, source) else {
        return checkout_index::materialize(ctx, objects, prepared, tree, plan);
    };
    let ordinary =
        plan.files.iter().zip(&stats).filter_map(|(file, stat)| (*stat == StatData::default()).then_some(*file));
    let groups = ordinary.clone().map(|(path, _)| top(path.as_bytes())).collect::<std::collections::HashSet<_>>();
    let rest = Plan {
        files: ordinary.collect(),
        directories: plan.directories.iter().copied().filter(|path| groups.contains(top(path.as_bytes()))).collect(),
        removals: Vec::new(),
        expected: Vec::new(),
        prune_only: Vec::new(),
        edits: Vec::new(),
    };
    prepared.omit_clones(&stats);
    if !rest.files.is_empty() {
        let written = checkout_index::materialize(ctx, objects, prepared, tree, &rest)?;
        for (stat, fresh) in stats.iter_mut().filter(|stat| **stat == StatData::default()).zip(written) {
            *stat = fresh;
        }
    }
    Ok(stats)
}
