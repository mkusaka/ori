use super::{
    Command, Output,
    queue::{Queue, name},
};
use crate::{stage, working};
use fori_core::{Error, HashKind, Id, ObjectKind, Result, hash_object};
use fori_diff::{Change, Intent, Item, staged};
use fori_index::{Comparison, StatOptions};
use fori_repo::Repository;
use fori_work::{Cleaner, Observation, Selection, Untracked, scan_pages};

// The tree/index walk omits unchanged paths. Merge its exceptions with the
// ordered tracked slots, retaining tree-only deletions between slots.
pub(super) fn compare<H: HashKind>(
    output: &mut Output<'_, H>,
    repo: &Repository,
    overrides: &[std::ffi::OsString],
    policy: StatOptions,
    command: Command,
    tree: Option<Id<H>>,
) -> Result<()> {
    let base = crate::ls_files::snapshot(repo)?;
    let watch = crate::monitor::query(repo, &base)?;
    if watch.reuse && tree.is_none() {
        return Ok(());
    }
    let mut delta = Queue::default();
    let empty_tree = tree.is_some() && tree == Some(hash_object(ObjectKind::Tree, b"")?);
    if tree.is_some() && !empty_tree {
        staged(&stage::Store(output.store), tree, &base.index, Intent::Show, |c| {
            delta.add(c, false);
            Ok(())
        })?;
    }
    let mut changes = delta.pairs.iter().peekable();
    let mut reader = output.store.reader();
    let mut cleaner = Cleaner::with_blobs(repo, &base.index, |id, buf| {
        if reader.read(id, buf)? != ObjectKind::Blob {
            return Err(Error::corrupt("expected blob"));
        }
        Ok(())
    })?;
    let mut bytes = Vec::new();
    let mut conflict = Vec::new();
    let empty = hash_object::<H>(ObjectKind::Blob, b"")?;
    scan_pages(repo, &base.index, Selection::All(Untracked::No), |page| {
        for (slot, obs) in page.tracked() {
            let e = base.index.entry(slot)?;
            let path = e.path;
            let mut before = (!empty_tree && !e.flags.intent_to_add).then_some(Item { mode: e.mode, id: e.id });
            while let Some(p) = changes.peek() {
                let key = name(&delta.paths, p.path.clone())?;
                if key > path {
                    break;
                }
                let old = (p.old.mode != 0).then_some(p.old);
                changes.next();
                if key == path {
                    before = old;
                    break;
                }
                output.push(Change { before: old, after: None, path: key, unmerged: false })?;
            }
            if !output.paths.matches(path, None)? {
                continue;
            }
            if e.stage != 0 {
                let first = conflict != path;
                if first {
                    conflict.clear();
                    conflict.extend_from_slice(path);
                }
                if tree.is_none() {
                    if first {
                        let after = match obs {
                            Observation::Present(f) => {
                                Some(Item { mode: working::mode(&f, Some(e.mode), policy)?, id: Id::null() })
                            }
                            Observation::Missing => None,
                        };
                        output.push(Change { path, before: None, after, unmerged: true })?;
                    }
                    if command == Command::Diff || e.stage != 2 {
                        continue;
                    }
                } else if !first {
                    continue;
                }
            }
            let mut unknown = false;
            let after = if e.flags.skip_worktree || e.flags.assume_valid {
                Some(Item { mode: e.mode, id: e.id })
            } else if let Observation::Present(f) = obs {
                let cmp = e.stat.compare(e.mode, &f.stat, f.mode, policy, e.id == empty, false);
                let clean = e.stage == 0
                    && !e.flags.intent_to_add
                    && cmp == Comparison::Clean
                    && !e.stat.is_racy(e.mode, base.timestamp(), policy.nanoseconds);
                if clean {
                    Some(Item { mode: e.mode, id: e.id })
                } else if f.mode & 0o170000 == 0o040000 {
                    match crate::ls_files::gitlink::<H>(repo, overrides, path)? {
                        Some(id) => {
                            unknown = e.mode != 0o160000 || e.id != id;
                            Some(Item { mode: 0o160000, id })
                        }
                        None if e.mode == 0o160000 => Some(Item { mode: e.mode, id: e.id }),
                        None => None,
                    }
                } else {
                    let mode = working::mode(&f, Some(e.mode), policy)?;
                    if !output.opts.bodies()
                        && (e.stage != 0
                            || (before.is_some_and(|old| old.id == e.id)
                                && !e.flags.intent_to_add
                                && (matches!(cmp, Comparison::ModeChanged | Comparison::TypeChanged)
                                    || cmp == Comparison::DataChanged && e.stat.size != 0)))
                    {
                        output.selected(
                            Change { path, before, after: Some(Item { mode, id: Id::null() }), unmerged: false },
                            true,
                        )?;
                        continue;
                    }
                    bytes.clear();
                    cleaner.read(path, &f, &mut bytes)?;
                    let id = hash_object::<H>(ObjectKind::Blob, &bytes)?;
                    unknown = (id != e.id || mode != e.mode || e.flags.intent_to_add)
                        && (command != Command::Diff || !e.flags.intent_to_add);
                    if before != Some(Item { mode, id })
                        && (output.opts.bodies() || output.opts.detection != super::Detection::Off)
                    {
                        output.queue.remember(id, &bytes);
                    }
                    Some(Item { mode, id })
                }
            } else {
                None
            };
            if before != after {
                output.selected(Change { path, before, after, unmerged: false }, unknown)?;
            }
        }
        Ok(())
    })?;
    for p in changes {
        output.push(Change {
            path: name(&delta.paths, p.path.clone())?,
            before: Some(p.old),
            after: None,
            unmerged: false,
        })?;
    }
    Ok(())
}
