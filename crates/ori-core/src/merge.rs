//! Ort-style tree merging and guarded work-tree application.
//!
//! The implementation works with byte paths and existing ori tree, diff,
//! index, revision, and file-merge machinery. It never shells out to Git.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use crate::diff::{Algorithm, DiffOptions, Whitespace};
use crate::index::{EntryFlags, Index, IndexEntry};
use crate::merge_file::{self, ConflictStyle, Favor};
use crate::object::typed::{Commit, Tree};
use crate::object::{GitObject, ObjectKind};
use crate::repo::Repository;
use crate::tree_diff::{self, ChangeKind, DiffChange, DiffEntry};
use crate::worktree::{
    WorktreeConversion, checkout_blob, entry_matches_worktree, os_bytes, prepare_worktree_path,
    remove_worktree_file, require_worktree, worktree_path,
};
use crate::{Error, ObjectId, Result};

/// Directory-rename policy for newly added paths below a renamed directory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DirectoryRenames {
    Disabled,
    Enabled,
    #[default]
    Conflicts,
}

/// Options supported by the ort-compatible two-tree merge engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeOptions {
    pub favor: Favor,
    pub conflict_style: ConflictStyle,
    pub marker_size: usize,
    pub rename_threshold: u8,
    pub rename_limit: usize,
    pub find_renames: bool,
    pub directory_renames: DirectoryRenames,
    pub renormalize: bool,
    pub allow_unrelated_histories: bool,
    pub diff: DiffOptions,
    /// Labels in ours, base, theirs order.
    pub labels: [Vec<u8>; 3],
}

impl Default for MergeOptions {
    fn default() -> Self {
        Self {
            favor: Favor::Normal,
            conflict_style: ConflictStyle::Merge,
            marker_size: 7,
            rename_threshold: 50,
            rename_limit: 0,
            find_renames: true,
            directory_renames: DirectoryRenames::Conflicts,
            renormalize: false,
            allow_unrelated_histories: false,
            diff: DiffOptions {
                algorithm: Algorithm::Histogram,
                ..DiffOptions::default()
            },
            labels: [b"HEAD".to_vec(), b"base".to_vec(), b"theirs".to_vec()],
        }
    }
}

impl MergeOptions {
    /// Apply one `-X`/`--strategy-option` value.
    pub fn apply_strategy_option(&mut self, option: &str) -> Result<()> {
        match option {
            "ours" => self.favor = Favor::Ours,
            "theirs" => self.favor = Favor::Theirs,
            "ignore-space-change" => self.diff.whitespace = Whitespace::IgnoreChange,
            "ignore-all-space" => self.diff.whitespace = Whitespace::IgnoreAll,
            "ignore-space-at-eol" => self.diff.whitespace = Whitespace::IgnoreSpaceAtEol,
            "ignore-cr-at-eol" => self.diff.whitespace = Whitespace::IgnoreCrAtEol,
            "renormalize" => self.renormalize = true,
            "no-renormalize" => self.renormalize = false,
            "no-renames" => self.find_renames = false,
            "find-renames" => self.find_renames = true,
            "histogram" => self.diff.algorithm = Algorithm::Histogram,
            "patience" => self.diff.algorithm = Algorithm::Patience,
            "diff-algorithm=histogram" => self.diff.algorithm = Algorithm::Histogram,
            "diff-algorithm=patience" => self.diff.algorithm = Algorithm::Patience,
            "diff-algorithm=minimal" => self.diff.algorithm = Algorithm::Minimal,
            "diff-algorithm=myers" => self.diff.algorithm = Algorithm::Myers,
            value
                if value.starts_with("find-renames=") || value.starts_with("rename-threshold=") =>
            {
                let threshold = value
                    .split_once('=')
                    .map(|(_, n)| n.trim_end_matches('%'))
                    .and_then(|n| n.parse::<u8>().ok())
                    .filter(|n| *n <= 100)
                    .ok_or_else(|| Error::fatal(format!("invalid rename threshold: {value}")))?;
                self.find_renames = true;
                self.rename_threshold = threshold;
            }
            _ => {
                return Err(Error::fatal(format!(
                    "unknown merge strategy option: {option}"
                )));
            }
        }
        Ok(())
    }
}

/// Stable conflict category. Messages are retained separately because Git's
/// human-readable text can mention several paths for one logical conflict.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConflictKind {
    Content,
    Binary,
    AddAdd,
    ModifyDelete,
    RenameRename,
    RenameDelete,
    Mode,
    FileDirectory,
    Submodule,
    DistinctTypes,
    DirectoryRename,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConflictDescription {
    pub kind: ConflictKind,
    pub paths: Vec<Vec<u8>>,
    pub message: Vec<u8>,
}

/// A printed merge message, kept as bytes for non-UTF-8 paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeMessage {
    pub kind: Vec<u8>,
    pub paths: Vec<Vec<u8>>,
    pub message: Vec<u8>,
}

/// A work-tree path and its intended merged contents. `None` removes a path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeUpdate {
    pub path: Vec<u8>,
    pub entry: Option<IndexEntry>,
    pub data: Option<Vec<u8>>,
}

/// Result data for both plumbing output and a real merge operation.
#[derive(Clone, Debug)]
pub struct MergeResult {
    pub tree: ObjectId,
    /// Stage-zero entries for clean paths and stages 1-3 for conflicts.
    pub index: Index,
    pub conflicted_index_stages: Vec<IndexEntry>,
    pub conflicts: Vec<ConflictDescription>,
    pub messages: Vec<MergeMessage>,
    /// Largest rename side skipped by the configured rename limit.
    pub rename_limit_exceeded: Option<usize>,
    pub worktree_updates: Vec<WorktreeUpdate>,
    /// The resulting tree, including conflict-marker blobs where applicable.
    pub merged_entries: BTreeMap<Vec<u8>, DiffEntry>,
}

impl MergeResult {
    pub fn is_clean(&self) -> bool {
        self.conflicts.is_empty()
    }
}

/// Merge two commit tips, recursively consolidating multiple best merge bases.
pub fn merge_commits(
    repo: &Repository,
    ours: ObjectId,
    theirs: ObjectId,
    options: &MergeOptions,
) -> Result<MergeResult> {
    let bases = crate::revision::merge_bases(repo, &[ours, theirs])?;
    let base_tree = match bases.as_slice() {
        [] if options.allow_unrelated_histories => empty_tree(repo)?,
        [] => return Err(Error::fatal("refusing to merge unrelated histories")),
        [base] => commit_tree(repo, *base)?,
        many => virtual_merge_base(repo, many, options, 0)?,
    };
    let mut effective_options = options.clone();
    if bases.len() == 1 {
        let base_name = bases[0].to_hex();
        effective_options.labels[1] = base_name.as_bytes()[..7.min(base_name.len())].to_vec();
    }
    let result = merge_tree_ids(
        repo,
        base_tree,
        commit_tree(repo, ours)?,
        commit_tree(repo, theirs)?,
        &effective_options,
    )?;
    Ok(result)
}

/// Merge commits for cherry-pick/revert/rebase. The selected parent-to-commit
/// change is applied to `head`; a merge commit uses its first parent unless a
/// caller selects another mainline parent.
pub fn pick_commit(
    repo: &Repository,
    head: ObjectId,
    commit: ObjectId,
    mainline: Option<usize>,
    options: &MergeOptions,
) -> Result<MergeResult> {
    let picked = crate::revision::read_commit(repo, commit)?;
    if picked.parents.len() > 1 && mainline.is_none() {
        return Err(Error::fatal("commit is a merge but no -m option was given"));
    }
    let parent_number = mainline.unwrap_or(1);
    let parent = if picked.parents.is_empty() && parent_number == 1 {
        None
    } else {
        Some(
            *picked
                .parents
                .get(parent_number.saturating_sub(1))
                .ok_or_else(|| {
                    Error::fatal("commit does not have the requested mainline parent")
                })?,
        )
    };
    let mut options = options.clone();
    options.labels[0] = b"HEAD".to_vec();
    options.labels[1] = parent.map_or_else(
        || b"empty tree".to_vec(),
        |parent| parent.to_hex().into_bytes(),
    );
    options.labels[2] = commit.to_hex().into_bytes();
    let base_tree = if let Some(parent) = parent {
        commit_tree(repo, parent)?
    } else {
        empty_tree(repo)?
    };
    merge_tree_ids(
        repo,
        base_tree,
        commit_tree(repo, head)?,
        commit_tree(repo, commit)?,
        &options,
    )
}

/// Reverse a commit's change and apply it to `head`, as used by sequenced
/// revert. A merge commit requires an explicit mainline parent.
pub fn revert_commit(
    repo: &Repository,
    head: ObjectId,
    commit: ObjectId,
    mainline: Option<usize>,
    options: &MergeOptions,
) -> Result<MergeResult> {
    let reverted = crate::revision::read_commit(repo, commit)?;
    let parent_number = mainline.unwrap_or(1);
    if reverted.parents.len() > 1 && mainline.is_none() {
        return Err(Error::fatal("commit is a merge but no -m option was given"));
    }
    let parent = reverted
        .parents
        .get(parent_number.saturating_sub(1))
        .copied()
        .ok_or_else(|| Error::fatal("commit does not have the requested mainline parent"))?;
    let mut options = options.clone();
    options.labels[0] = b"HEAD".to_vec();
    options.labels[1] = commit.to_hex().into_bytes();
    options.labels[2] = parent.to_hex().into_bytes();
    merge_tree_ids(
        repo,
        commit_tree(repo, commit)?,
        commit_tree(repo, head)?,
        commit_tree(repo, parent)?,
        &options,
    )
}

/// Merge explicit tree object ids.
pub fn merge_tree_ids(
    repo: &Repository,
    base_tree: ObjectId,
    ours_tree: ObjectId,
    theirs_tree: ObjectId,
    options: &MergeOptions,
) -> Result<MergeResult> {
    let base = tree_snapshot(repo, base_tree)?;
    let ours = tree_snapshot(repo, ours_tree)?;
    let theirs = tree_snapshot(repo, theirs_tree)?;
    merge_snapshots(repo, &base, &ours, &theirs, options)
}

pub fn virtual_merge_base(
    repo: &Repository,
    bases: &[ObjectId],
    options: &MergeOptions,
    depth: usize,
) -> Result<ObjectId> {
    if depth > 32 {
        return Err(Error::fatal("recursive merge base depth limit exceeded"));
    }
    let mut iter = bases.iter();
    let first = iter
        .next()
        .copied()
        .ok_or_else(|| Error::fatal("missing merge base"))?;
    let mut tree = commit_tree(repo, first)?;
    for next in iter {
        let next_tree = commit_tree(repo, *next)?;
        let common = crate::revision::merge_bases(repo, &[first, *next])?;
        let ancestor = match common.as_slice() {
            [] => empty_tree(repo)?,
            [one] => commit_tree(repo, *one)?,
            many => virtual_merge_base(repo, many, options, depth + 1)?,
        };
        tree = merge_tree_ids(repo, ancestor, tree, next_tree, options)?.tree;
    }
    Ok(tree)
}

fn merge_snapshots(
    repo: &Repository,
    base: &BTreeMap<Vec<u8>, DiffEntry>,
    ours: &BTreeMap<Vec<u8>, DiffEntry>,
    theirs: &BTreeMap<Vec<u8>, DiffEntry>,
    options: &MergeOptions,
) -> Result<MergeResult> {
    let mut our_changes = tree_diff::compare(base, ours);
    let mut their_changes = tree_diff::compare(base, theirs);
    if options.find_renames {
        tree_diff::detect_renames(
            &mut our_changes,
            options.rename_threshold,
            false,
            false,
            options.rename_limit,
        );
        tree_diff::detect_renames(
            &mut their_changes,
            options.rename_threshold,
            false,
            false,
            options.rename_limit,
        );
    }
    let rename_limit_exceeded = if options.rename_limit == 0 {
        None
    } else {
        [&our_changes, &their_changes]
            .into_iter()
            .map(|changes| {
                let deleted = changes
                    .iter()
                    .filter(|change| change.kind == ChangeKind::Deleted)
                    .count();
                let added = changes
                    .iter()
                    .filter(|change| change.kind == ChangeKind::Added)
                    .count();
                deleted.max(added)
            })
            .filter(|count| *count > options.rename_limit)
            .max()
    };
    let our_renames = rename_map(&our_changes);
    let their_renames = rename_map(&their_changes);
    let our_dirs = directory_renames(&our_changes);
    let their_dirs = directory_renames(&their_changes);

    let mut auto = BTreeMap::<Vec<u8>, DiffEntry>::new();
    let mut stages = Vec::<IndexEntry>::new();
    let mut conflicts = Vec::new();
    let mut messages = Vec::new();
    let mut handled_ours = BTreeSet::<Vec<u8>>::new();
    let mut handled_theirs = BTreeSet::<Vec<u8>>::new();
    let mut collided_rename_sources = BTreeSet::<Vec<u8>>::new();
    for (our_source, our_dest) in &our_renames {
        for (their_source, their_dest) in &their_renames {
            if our_source == their_source || our_dest != their_dest {
                continue;
            }
            let (Some(our_entry), Some(their_entry)) = (ours.get(our_dest), theirs.get(their_dest))
            else {
                continue;
            };
            collided_rename_sources.insert(our_source.clone());
            collided_rename_sources.insert(their_source.clone());
            handled_ours.insert(our_dest.clone());
            handled_theirs.insert(their_dest.clone());
            if equivalent(our_entry, their_entry) {
                auto.insert(our_dest.clone(), our_entry.clone());
                continue;
            }
            let merged = merge_file::merge_file(
                &our_entry.data,
                b"",
                &their_entry.data,
                &merge_file::MergeOptions {
                    style: options.conflict_style,
                    favor: options.favor,
                    marker_size: options.marker_size,
                    labels: options.labels.clone(),
                    diff: options.diff.clone(),
                },
            )?;
            auto.insert(
                our_dest.clone(),
                make_blob_entry(repo, our_dest, our_entry.mode, merged.content)?,
            );
            stages.push(to_index_entry(our_entry, 2));
            stages.push(to_index_entry(their_entry, 3));
            let message = format!(
                "CONFLICT (rename/rename): both sides renamed files to {}.",
                display(our_dest)
            )
            .into_bytes();
            conflicts.push(ConflictDescription {
                kind: ConflictKind::AddAdd,
                paths: vec![our_dest.clone()],
                message: message.clone(),
            });
            messages.push(MergeMessage {
                kind: b"CONFLICT (rename/rename)".to_vec(),
                paths: vec![our_dest.clone()],
                message,
            });
        }
    }
    let mut all_base_paths = base.keys().cloned().collect::<Vec<_>>();
    all_base_paths.sort();

    for base_path in &all_base_paths {
        if collided_rename_sources.contains(base_path) {
            continue;
        }
        let base_entry = &base[base_path];
        let our_path = our_renames
            .get(base_path)
            .cloned()
            .unwrap_or_else(|| base_path.clone());
        let their_path = their_renames
            .get(base_path)
            .cloned()
            .unwrap_or_else(|| base_path.clone());
        let our_entry = ours
            .get(&our_path)
            .filter(|_| our_path == *base_path || our_renames.contains_key(base_path));
        let their_entry = theirs
            .get(&their_path)
            .filter(|_| their_path == *base_path || their_renames.contains_key(base_path));
        if our_entry.is_some() {
            handled_ours.insert(our_path.clone());
        }
        if their_entry.is_some() {
            handled_theirs.insert(their_path.clone());
        }

        if let (Some(our_renamed), Some(their_renamed)) = (our_entry, their_entry)
            && our_renames.contains_key(base_path)
            && their_renames.contains_key(base_path)
            && our_path != their_path
        {
            let mut paths = vec![base_path.clone(), our_path.clone(), their_path.clone()];
            paths.sort();
            paths.dedup();
            let message = format!(
                "CONFLICT (rename/rename): {0} renamed to {1} in {2} and to {3} in {4}.",
                display(base_path),
                display(&our_path),
                display(&options.labels[0]),
                display(&their_path),
                display(&options.labels[2])
            )
            .into_bytes();
            add_conflict_stages(
                &mut stages,
                base_entry,
                Some(our_renamed),
                Some(their_renamed),
                &our_path,
                &their_path,
                base_path,
            );
            conflicts.push(ConflictDescription {
                kind: ConflictKind::RenameRename,
                paths: paths.clone(),
                message: message.clone(),
            });
            messages.push(MergeMessage {
                kind: b"CONFLICT (rename/rename)".to_vec(),
                paths,
                message,
            });
            // Both renamed paths remain in the merged tree so each side can
            // be resolved independently, matching ort's rename/rename index.
            auto.insert(our_path.clone(), our_renamed.clone());
            auto.insert(their_path.clone(), their_renamed.clone());
            continue;
        }

        let output_path = if our_path != *base_path {
            our_path.clone()
        } else {
            their_path.clone()
        };
        match (our_entry, their_entry) {
            (None, None) => {}
            (Some(o), None) => {
                if our_path != *base_path {
                    let message = rename_delete_message(
                        base_path,
                        &our_path,
                        &options.labels[0],
                        &options.labels[2],
                    );
                    add_conflict_stages(
                        &mut stages,
                        base_entry,
                        Some(o),
                        None,
                        &our_path,
                        &their_path,
                        &our_path,
                    );
                    conflicts.push(ConflictDescription {
                        kind: ConflictKind::RenameDelete,
                        paths: vec![base_path.clone(), our_path.clone()],
                        message: message.clone(),
                    });
                    messages.push(MergeMessage {
                        kind: b"CONFLICT (rename/delete)".to_vec(),
                        paths: vec![base_path.clone(), our_path.clone()],
                        message,
                    });
                    auto.insert(our_path.clone(), o.clone());
                } else if equivalent(o, base_entry) {
                    // The other side deleted an unchanged file.
                } else {
                    let message =
                        modify_delete_message(base_path, &options.labels[2], &options.labels[0]);
                    add_conflict_stages(
                        &mut stages,
                        base_entry,
                        Some(o),
                        None,
                        &our_path,
                        &their_path,
                        base_path,
                    );
                    conflicts.push(ConflictDescription {
                        kind: ConflictKind::ModifyDelete,
                        paths: vec![base_path.clone()],
                        message: message.clone(),
                    });
                    messages.push(MergeMessage {
                        kind: b"CONFLICT (modify/delete)".to_vec(),
                        paths: vec![base_path.clone()],
                        message,
                    });
                    auto.insert(our_path.clone(), o.clone());
                }
            }
            (None, Some(t)) => {
                if their_path != *base_path {
                    let message = rename_delete_message(
                        base_path,
                        &their_path,
                        &options.labels[2],
                        &options.labels[0],
                    );
                    add_conflict_stages(
                        &mut stages,
                        base_entry,
                        None,
                        Some(t),
                        &our_path,
                        &their_path,
                        &their_path,
                    );
                    conflicts.push(ConflictDescription {
                        kind: ConflictKind::RenameDelete,
                        paths: vec![base_path.clone(), their_path.clone()],
                        message: message.clone(),
                    });
                    messages.push(MergeMessage {
                        kind: b"CONFLICT (rename/delete)".to_vec(),
                        paths: vec![base_path.clone(), their_path.clone()],
                        message,
                    });
                    auto.insert(their_path.clone(), t.clone());
                } else if equivalent(t, base_entry) {
                    // The current side deleted an unchanged file.
                } else {
                    let message =
                        modify_delete_message(base_path, &options.labels[0], &options.labels[2]);
                    add_conflict_stages(
                        &mut stages,
                        base_entry,
                        None,
                        Some(t),
                        &our_path,
                        &their_path,
                        base_path,
                    );
                    conflicts.push(ConflictDescription {
                        kind: ConflictKind::ModifyDelete,
                        paths: vec![base_path.clone()],
                        message: message.clone(),
                    });
                    messages.push(MergeMessage {
                        kind: b"CONFLICT (modify/delete)".to_vec(),
                        paths: vec![base_path.clone()],
                        message,
                    });
                    auto.insert(their_path.clone(), t.clone());
                }
            }
            (Some(o), Some(t)) => {
                if (o.mode & 0o170000) != (t.mode & 0o170000)
                    && o.mode & 0o170000 != 0o160000
                    && t.mode & 0o170000 != 0o160000
                {
                    let theirs_path =
                        [output_path.as_slice(), b"~", options.labels[2].as_slice()].concat();
                    auto.insert(output_path.clone(), repath(o, &output_path));
                    auto.insert(theirs_path.clone(), repath(t, &theirs_path));
                    push_stage(&mut stages, base_entry, 1, &theirs_path);
                    push_stage(&mut stages, o, 2, &output_path);
                    push_stage(&mut stages, t, 3, &theirs_path);
                    let message = format!("CONFLICT (distinct types): {} had different types on each side; renamed one of them so each can be recorded somewhere.", display(&output_path)).into_bytes();
                    conflicts.push(ConflictDescription {
                        kind: ConflictKind::DistinctTypes,
                        paths: vec![output_path.clone(), theirs_path.clone()],
                        message: message.clone(),
                    });
                    messages.push(MergeMessage {
                        kind: b"CONFLICT (distinct types)".to_vec(),
                        paths: vec![output_path, theirs_path],
                        message,
                    });
                    continue;
                }
                let (merged, conflict_kind, content_conflicts, auto_merge) =
                    merge_entries(repo, base_entry, o, t, &output_path, options)?;
                if auto_merge {
                    messages.push(MergeMessage {
                        kind: b"Auto-merging".to_vec(),
                        paths: vec![output_path.clone()],
                        message: [b"Auto-merging ".as_slice(), output_path.as_slice()].concat(),
                    });
                }
                auto.insert(output_path.clone(), merged);
                if let Some(kind) = conflict_kind {
                    if kind == ConflictKind::Submodule {
                        let failed = format!(
                            "Failed to merge submodule {} (not checked out)",
                            display(&output_path)
                        )
                        .into_bytes();
                        messages.push(MergeMessage {
                            kind: b"Failed to merge submodule".to_vec(),
                            paths: vec![output_path.clone()],
                            message: failed,
                        });
                    }
                    if kind == ConflictKind::Binary {
                        let warning = format!(
                            "warning: Cannot merge binary files: {} ({} vs. {})",
                            display(&output_path),
                            display(&options.labels[0]),
                            display(&options.labels[2])
                        )
                        .into_bytes();
                        messages.push(MergeMessage {
                            kind: b"warning".to_vec(),
                            paths: vec![output_path.clone()],
                            message: warning,
                        });
                        messages.push(MergeMessage {
                            kind: b"Auto-merging".to_vec(),
                            paths: vec![output_path.clone()],
                            message: [b"Auto-merging ".as_slice(), output_path.as_slice()].concat(),
                        });
                    }
                    let description_kind = if kind == ConflictKind::Binary {
                        ConflictKind::Content
                    } else {
                        kind.clone()
                    };
                    let message = conflict_message(&description_kind, &output_path);
                    add_conflict_stages(
                        &mut stages,
                        base_entry,
                        Some(o),
                        Some(t),
                        &our_path,
                        &their_path,
                        base_path,
                    );
                    conflicts.push(ConflictDescription {
                        kind: description_kind.clone(),
                        paths: vec![output_path.clone()],
                        message: message.clone(),
                    });
                    messages.push(MergeMessage {
                        kind: conflict_kind_token(&description_kind).to_vec(),
                        paths: vec![output_path.clone()],
                        message,
                    });
                } else if content_conflicts > 0 {
                    let message = conflict_message(&ConflictKind::Content, &output_path);
                    add_conflict_stages(
                        &mut stages,
                        base_entry,
                        Some(o),
                        Some(t),
                        &our_path,
                        &their_path,
                        base_path,
                    );
                    conflicts.push(ConflictDescription {
                        kind: ConflictKind::Content,
                        paths: vec![output_path.clone()],
                        message: message.clone(),
                    });
                    messages.push(MergeMessage {
                        kind: b"CONFLICT (content)".to_vec(),
                        paths: vec![output_path.clone()],
                        message,
                    });
                }
            }
        }
    }

    // Include true additions and directory-rename candidates. Paths already
    // paired to a base entry are not additions even when renamed.
    let mut additions = BTreeSet::new();
    additions.extend(
        ours.keys()
            .filter(|path| !handled_ours.contains(*path) && !base.contains_key(*path))
            .cloned(),
    );
    additions.extend(
        theirs
            .keys()
            .filter(|path| !handled_theirs.contains(*path) && !base.contains_key(*path))
            .cloned(),
    );
    for path in additions {
        let mut op = path.clone();
        let mut tp = path.clone();
        if options.directory_renames != DirectoryRenames::Disabled {
            if let Some(moved) = rewrite_directory(&path, &their_dirs) {
                op = moved;
            }
            if let Some(moved) = rewrite_directory(&path, &our_dirs) {
                tp = moved;
            }
        }
        if options.directory_renames == DirectoryRenames::Conflicts && (op != path || tp != path) {
            let (moved, added, stage, renamed_side, added_side) = if tp != path {
                (
                    tp.clone(),
                    theirs.get(&path),
                    3,
                    b"ours".as_slice(),
                    b"theirs".as_slice(),
                )
            } else {
                (
                    op.clone(),
                    ours.get(&path),
                    2,
                    b"theirs".as_slice(),
                    b"ours".as_slice(),
                )
            };
            if let Some(entry) = added {
                auto.insert(moved.clone(), repath(entry, &moved));
                push_stage(&mut stages, entry, stage, &moved);
                let message = format!(
                    "CONFLICT (file location): {} added in {} inside a directory that was renamed in {}, suggesting it should perhaps be moved to {}.",
                    display(&path), display(added_side), display(renamed_side), display(&moved)
                ).into_bytes();
                conflicts.push(ConflictDescription {
                    kind: ConflictKind::DirectoryRename,
                    paths: vec![path.clone(), moved.clone()],
                    message: message.clone(),
                });
                messages.push(MergeMessage {
                    kind: b"CONFLICT (file location)".to_vec(),
                    paths: vec![path, moved],
                    message,
                });
                continue;
            }
        }
        let o = ours.get(&path).or_else(|| ours.get(&op));
        let t = theirs.get(&path).or_else(|| theirs.get(&tp));
        if let (Some(o), Some(t)) = (o, t) {
            let out_path = if op != path {
                op.clone()
            } else if tp != path {
                tp.clone()
            } else {
                path.clone()
            };
            if equivalent(o, t) {
                auto.insert(out_path, o.clone());
            } else {
                let binary = o.data.contains(&0) || t.data.contains(&0);
                let (merged, has_conflict) = if binary {
                    let chosen = if options.favor == Favor::Theirs { t } else { o };
                    (repath(chosen, &out_path), options.favor == Favor::Normal)
                } else {
                    let merged = merge_file::merge_file(
                        &o.data,
                        b"",
                        &t.data,
                        &merge_file::MergeOptions {
                            style: options.conflict_style,
                            favor: options.favor,
                            marker_size: options.marker_size,
                            labels: options.labels.clone(),
                            diff: options.diff.clone(),
                        },
                    )?;
                    (
                        make_blob_entry(repo, &out_path, o.mode, merged.content)?,
                        merged.conflicts > 0,
                    )
                };
                if binary {
                    let warning = format!(
                        "warning: Cannot merge binary files: {} ({} vs. {})",
                        display(&out_path),
                        display(&options.labels[0]),
                        display(&options.labels[2])
                    )
                    .into_bytes();
                    messages.push(MergeMessage {
                        kind: b"warning".to_vec(),
                        paths: vec![out_path.clone()],
                        message: warning,
                    });
                }
                messages.push(MergeMessage {
                    kind: b"Auto-merging".to_vec(),
                    paths: vec![out_path.clone()],
                    message: [b"Auto-merging ".as_slice(), out_path.as_slice()].concat(),
                });
                auto.insert(out_path.clone(), merged);
                if has_conflict {
                    push_stage(&mut stages, o, 2, &out_path);
                    push_stage(&mut stages, t, 3, &out_path);
                    let message = format!(
                        "CONFLICT (add/add): Merge conflict in {}",
                        display(&out_path)
                    )
                    .into_bytes();
                    conflicts.push(ConflictDescription {
                        kind: ConflictKind::AddAdd,
                        paths: vec![out_path.clone()],
                        message: message.clone(),
                    });
                    messages.push(MergeMessage {
                        kind: b"CONFLICT (add/add)".to_vec(),
                        paths: vec![out_path.clone()],
                        message,
                    });
                }
            }
        } else if let Some(entry) = o {
            auto.insert(op.clone(), repath(entry, &op));
            if op != path {
                let message = format!("Path updated: {} added in {} inside a directory that was renamed in {}; moving it to {}.", display(&path), display(&options.labels[0]), display(&options.labels[2]), display(&op)).into_bytes();
                messages.push(MergeMessage {
                    kind: b"Path updated".to_vec(),
                    paths: vec![path.clone(), op.clone()],
                    message,
                });
            }
        } else if let Some(entry) = t {
            auto.insert(tp.clone(), repath(entry, &tp));
            if tp != path {
                let message = format!("Path updated: {} added in {} inside a directory that was renamed in {}; moving it to {}.", display(&path), display(&options.labels[2]), display(&options.labels[0]), display(&tp)).into_bytes();
                messages.push(MergeMessage {
                    kind: b"Path updated".to_vec(),
                    paths: vec![path.clone(), tp.clone()],
                    message,
                });
            }
        }
    }

    detect_file_directory_conflicts(
        &mut auto,
        &mut stages,
        &mut conflicts,
        &mut messages,
        ours,
        theirs,
        options,
    );
    let tree = write_tree(repo, &auto)?;
    let mut index = Index::new(2, repo.hash)?;
    for entry in auto.values() {
        if conflicts
            .iter()
            .any(|conflict| conflict.paths.iter().any(|path| path == &entry.path))
        {
            continue;
        }
        let _ = index.insert(to_index_entry(entry, 0));
    }
    stages.sort_by(|a, b| a.path.cmp(&b.path).then(a.stage().cmp(&b.stage())));
    for entry in &stages {
        index.insert(entry.clone())?;
    }
    let conflicted_index_stages = stages;
    let current = ours;
    let mut update_paths = BTreeSet::new();
    update_paths.extend(current.keys().cloned());
    update_paths.extend(auto.keys().cloned());
    let worktree_updates = update_paths
        .into_iter()
        .filter_map(|path| {
            let old = current.get(&path);
            let new = auto.get(&path);
            (!same_entry_identity(old, new)).then(|| WorktreeUpdate {
                path: path.clone(),
                entry: new.map(|e| to_index_entry(e, 0)),
                data: new.map(|e| e.data.clone()),
            })
        })
        .collect();
    Ok(MergeResult {
        tree,
        index,
        conflicted_index_stages,
        conflicts,
        messages,
        rename_limit_exceeded,
        worktree_updates,
        merged_entries: auto,
    })
}

fn merge_entries(
    repo: &Repository,
    base: &DiffEntry,
    ours: &DiffEntry,
    theirs: &DiffEntry,
    path: &[u8],
    options: &MergeOptions,
) -> Result<(DiffEntry, Option<ConflictKind>, usize, bool)> {
    if equivalent(ours, theirs) {
        return Ok((repath(ours, path), None, 0, false));
    }
    if equivalent(ours, base) {
        return Ok((repath(theirs, path), None, 0, false));
    }
    if equivalent(theirs, base) {
        return Ok((repath(ours, path), None, 0, false));
    }
    if ours.mode & 0o170000 == 0o160000
        || theirs.mode & 0o170000 == 0o160000
        || base.mode & 0o170000 == 0o160000
    {
        if ours.mode == theirs.mode && ours.oid == theirs.oid {
            return Ok((repath(ours, path), None, 0, false));
        }
        if ours.mode == 0o160000 && theirs.mode == 0o160000 {
            if crate::revision::reachable_commits(repo, &[theirs.oid], false)
                .is_ok_and(|commits| commits.contains_key(&ours.oid))
            {
                return Ok((repath(theirs, path), None, 0, false));
            }
            if crate::revision::reachable_commits(repo, &[ours.oid], false)
                .is_ok_and(|commits| commits.contains_key(&theirs.oid))
            {
                return Ok((repath(ours, path), None, 0, false));
            }
        }
        let chosen = if options.favor == Favor::Theirs {
            theirs
        } else {
            ours
        };
        return Ok((
            repath(chosen, path),
            Some(ConflictKind::Submodule),
            0,
            false,
        ));
    }
    if (ours.mode & 0o170000) != (theirs.mode & 0o170000)
        || (ours.mode & 0o170000) != (base.mode & 0o170000)
            && (theirs.mode & 0o170000) != (base.mode & 0o170000)
    {
        let chosen = if options.favor == Favor::Theirs {
            theirs
        } else {
            ours
        };
        return Ok((repath(chosen, path), Some(ConflictKind::Mode), 0, false));
    }
    if ours.mode != theirs.mode && ours.mode != base.mode && theirs.mode != base.mode {
        let chosen = if options.favor == Favor::Theirs {
            theirs
        } else {
            ours
        };
        return Ok((repath(chosen, path), Some(ConflictKind::Mode), 0, false));
    }
    let mode = if ours.mode == base.mode {
        theirs.mode
    } else {
        ours.mode
    };
    let mut data = [
        ours.data.as_slice(),
        base.data.as_slice(),
        theirs.data.as_slice(),
    ]
    .map(<[u8]>::to_vec);
    if options.renormalize {
        data[0] = repo.convert_worktree_content(path, &data[0], WorktreeConversion::Clean)?;
        data[1] = repo.convert_worktree_content(path, &data[1], WorktreeConversion::Clean)?;
        data[2] = repo.convert_worktree_content(path, &data[2], WorktreeConversion::Clean)?;
    }
    if data.iter().any(|bytes| bytes.contains(&0)) {
        let chosen = match options.favor {
            Favor::Theirs => theirs,
            _ => ours,
        };
        return Ok((repath(chosen, path), Some(ConflictKind::Binary), 0, false));
    }
    let merge_attribute = repo.worktree_attribute(path, b"merge")?;
    let favor = if options.favor == Favor::Normal
        && matches!(merge_attribute, crate::attributes::AttributeValue::Value(value) if value == b"union")
    {
        Favor::Union
    } else {
        options.favor
    };
    let result = merge_file::merge_file(
        &data[0],
        &data[1],
        &data[2],
        &merge_file::MergeOptions {
            style: options.conflict_style,
            favor,
            marker_size: options.marker_size,
            labels: options.labels.clone(),
            diff: options.diff.clone(),
        },
    )?;
    let object = GitObject {
        kind: ObjectKind::Blob,
        data: result.content.clone(),
    };
    let oid = repo.write_object(&object)?;
    Ok((
        DiffEntry {
            path: path.to_vec(),
            mode,
            oid,
            data: result.content,
        },
        None,
        result.conflicts,
        true,
    ))
}

fn tree_snapshot(repo: &Repository, tree: ObjectId) -> Result<BTreeMap<Vec<u8>, DiffEntry>> {
    let object = repo.read_object(&tree)?;
    let tree_id = if object.kind == ObjectKind::Commit {
        Commit::parse(&object.data, repo.hash)?.tree
    } else if object.kind == ObjectKind::Tree {
        tree
    } else {
        return Err(Error::fatal("expected a tree"));
    };
    let mut snapshot = BTreeMap::new();
    flatten_tree(repo, tree_id, &mut Vec::new(), &mut snapshot, 0)?;
    Ok(snapshot)
}

fn flatten_tree(
    repo: &Repository,
    tree_id: ObjectId,
    prefix: &mut Vec<u8>,
    snapshot: &mut BTreeMap<Vec<u8>, DiffEntry>,
    depth: usize,
) -> Result<()> {
    if depth > 128 {
        return Err(Error::fatal("tree nesting too deep"));
    }
    let object = repo.read_object(&tree_id)?;
    if object.kind != ObjectKind::Tree {
        return Err(Error::fatal("not a tree object"));
    }
    for entry in Tree::parse(&object.data, repo.hash)?.entries {
        let old_len = prefix.len();
        if !prefix.is_empty() {
            prefix.push(b'/');
        }
        prefix.extend_from_slice(&entry.name);
        if entry.mode & 0o170000 == 0o040000 {
            flatten_tree(repo, entry.oid, prefix, snapshot, depth + 1)?;
        } else {
            let data = if entry.mode & 0o170000 == 0o160000 {
                entry.oid.to_hex().into_bytes()
            } else {
                let blob = repo.read_object(&entry.oid)?;
                if blob.kind != ObjectKind::Blob {
                    return Err(Error::fatal("tree entry is not a blob"));
                }
                blob.data
            };
            snapshot.insert(
                prefix.clone(),
                DiffEntry {
                    path: prefix.clone(),
                    mode: entry.mode,
                    oid: entry.oid,
                    data,
                },
            );
        }
        prefix.truncate(old_len);
    }
    Ok(())
}

fn commit_tree(repo: &Repository, commit: ObjectId) -> Result<ObjectId> {
    Ok(crate::revision::read_commit(repo, commit)?.tree)
}

pub fn empty_tree(repo: &Repository) -> Result<ObjectId> {
    repo.write_object(&GitObject {
        kind: ObjectKind::Tree,
        data: Vec::new(),
    })
}

fn write_tree(repo: &Repository, entries: &BTreeMap<Vec<u8>, DiffEntry>) -> Result<ObjectId> {
    let mut index = Index::new(2, repo.hash)?;
    for entry in entries.values() {
        index
            .insert(to_index_entry(entry, 0))
            .map_err(|_| Error::fatal("file/directory conflict in merged tree"))?;
    }
    repo.write_tree_from_index(&index, false)
}

fn to_index_entry(entry: &DiffEntry, stage: u8) -> IndexEntry {
    IndexEntry {
        ctime_seconds: 0,
        ctime_nanoseconds: 0,
        mtime_seconds: 0,
        mtime_nanoseconds: 0,
        dev: 0,
        ino: 0,
        mode: entry.mode,
        uid: 0,
        gid: 0,
        size: if stage == 0 {
            entry.data.len().min(u32::MAX as usize) as u32
        } else {
            0
        },
        oid: entry.oid,
        flags: EntryFlags {
            stage,
            ..EntryFlags::default()
        },
        path: entry.path.clone(),
    }
}

fn push_stage(stages: &mut Vec<IndexEntry>, entry: &DiffEntry, stage: u8, path: &[u8]) {
    let mut e = to_index_entry(entry, stage);
    e.path = path.to_vec();
    stages.push(e);
}

fn add_conflict_stages(
    stages: &mut Vec<IndexEntry>,
    base: &DiffEntry,
    ours: Option<&DiffEntry>,
    theirs: Option<&DiffEntry>,
    our_path: &[u8],
    their_path: &[u8],
    base_path: &[u8],
) {
    push_stage(stages, base, 1, base_path);
    if let Some(entry) = ours {
        push_stage(stages, entry, 2, our_path);
    }
    if let Some(entry) = theirs {
        push_stage(stages, entry, 3, their_path);
    }
}

fn equivalent(left: &DiffEntry, right: &DiffEntry) -> bool {
    left.mode == right.mode && left.data == right.data
}
fn repath(entry: &DiffEntry, path: &[u8]) -> DiffEntry {
    let mut out = entry.clone();
    out.path = path.to_vec();
    out
}
fn make_blob_entry(repo: &Repository, path: &[u8], mode: u32, data: Vec<u8>) -> Result<DiffEntry> {
    let oid = repo.write_object(&GitObject {
        kind: ObjectKind::Blob,
        data: data.clone(),
    })?;
    Ok(DiffEntry {
        path: path.to_vec(),
        mode,
        oid,
        data,
    })
}

fn rename_map(changes: &[DiffChange]) -> BTreeMap<Vec<u8>, Vec<u8>> {
    changes
        .iter()
        .filter_map(|change| {
            (change.kind == ChangeKind::Renamed)
                .then(|| {
                    Some((
                        change.old.as_ref()?.path.clone(),
                        change.new.as_ref()?.path.clone(),
                    ))
                })
                .flatten()
        })
        .collect()
}

fn directory_renames(changes: &[DiffChange]) -> BTreeMap<Vec<u8>, Vec<u8>> {
    let mut counts = BTreeMap::<(Vec<u8>, Vec<u8>), usize>::new();
    for change in changes.iter().filter(|c| c.kind == ChangeKind::Renamed) {
        let (Some(old), Some(new)) = (&change.old, &change.new) else {
            continue;
        };
        let (Some(old_dir), Some(new_dir)) = (parent_path(&old.path), parent_path(&new.path))
        else {
            continue;
        };
        if old_dir != new_dir {
            *counts.entry((old_dir, new_dir)).or_default() += 1;
        }
    }
    let mut winners = BTreeMap::<Vec<u8>, (Vec<u8>, usize)>::new();
    for ((from, to), count) in counts {
        if winners.get(&from).is_none_or(|(_, best)| count > *best) {
            winners.insert(from, (to, count));
        }
    }
    winners
        .into_iter()
        .map(|(from, (to, _))| (from, to))
        .collect()
}

fn parent_path(path: &[u8]) -> Option<Vec<u8>> {
    path.iter()
        .rposition(|b| *b == b'/')
        .map(|at| path[..at].to_vec())
}
fn rewrite_directory(path: &[u8], moves: &BTreeMap<Vec<u8>, Vec<u8>>) -> Option<Vec<u8>> {
    let parent = parent_path(path)?;
    let target = moves.get(&parent)?;
    let name = path.rsplit(|b| *b == b'/').next()?;
    Some([target.as_slice(), b"/", name].concat())
}

fn display(bytes: &[u8]) -> String {
    let needs_quote = bytes
        .iter()
        .any(|byte| *byte == b'"' || *byte == b'\\' || !(0x20..0x7f).contains(byte));
    let mut output = Vec::with_capacity(bytes.len());
    if needs_quote {
        output.push(b'"');
    }
    for byte in bytes {
        match byte {
            b'"' => output.extend_from_slice(b"\\\""),
            b'\\' => output.extend_from_slice(b"\\\\"),
            b'\n' => output.extend_from_slice(b"\\n"),
            b'\r' => output.extend_from_slice(b"\\r"),
            b'\t' => output.extend_from_slice(b"\\t"),
            0x07 => output.extend_from_slice(b"\\a"),
            0x08 => output.extend_from_slice(b"\\b"),
            0x0b => output.extend_from_slice(b"\\v"),
            0x0c => output.extend_from_slice(b"\\f"),
            byte if !(0x20..0x7f).contains(byte) => {
                output.extend_from_slice(format!("\\{:03o}", byte).as_bytes())
            }
            byte => output.push(*byte),
        }
    }
    if needs_quote {
        output.push(b'"');
    }
    String::from_utf8(output).expect("quoted output is ASCII")
}
fn conflict_kind_token(kind: &ConflictKind) -> &'static [u8] {
    match kind {
        ConflictKind::Content => b"CONFLICT (content)",
        ConflictKind::Binary => b"CONFLICT (binary)",
        ConflictKind::Mode => b"CONFLICT (file mode)",
        ConflictKind::Submodule => b"CONFLICT (submodule)",
        ConflictKind::FileDirectory => b"CONFLICT (file/directory)",
        ConflictKind::DistinctTypes => b"CONFLICT (distinct types)",
        ConflictKind::DirectoryRename => b"CONFLICT (directory rename)",
        _ => b"CONFLICT (content)",
    }
}
fn conflict_message(kind: &ConflictKind, path: &[u8]) -> Vec<u8> {
    match kind {
        ConflictKind::Content | ConflictKind::Binary => {
            format!("CONFLICT (content): Merge conflict in {}", display(path)).into_bytes()
        }
        ConflictKind::Mode => format!(
            "CONFLICT (file mode): File {} has a mode conflict",
            display(path)
        )
        .into_bytes(),
        ConflictKind::Submodule => {
            format!("CONFLICT (submodule): Merge conflict in {}", display(path)).into_bytes()
        }
        ConflictKind::FileDirectory => {
            format!("CONFLICT (file/directory): {}", display(path)).into_bytes()
        }
        ConflictKind::DistinctTypes => format!("CONFLICT (distinct types): {} had different types on each side; renamed one of them so each can be recorded somewhere.", display(path)).into_bytes(),
        ConflictKind::DirectoryRename => {
            format!("CONFLICT (directory rename): {}", display(path)).into_bytes()
        }
        _ => format!("CONFLICT: Merge conflict in {}", display(path)).into_bytes(),
    }
}
fn modify_delete_message(path: &[u8], deleted: &[u8], modified: &[u8]) -> Vec<u8> {
    format!("CONFLICT (modify/delete): {} deleted in {} and modified in {}.  Version {} of {} left in tree.", display(path), display(deleted), display(modified), display(modified), display(path)).into_bytes()
}
fn rename_delete_message(
    path: &[u8],
    renamed: &[u8],
    renamed_side: &[u8],
    deleted_side: &[u8],
) -> Vec<u8> {
    format!(
        "CONFLICT (rename/delete): {} renamed to {} in {}, but deleted in {}.",
        display(path),
        display(renamed),
        display(renamed_side),
        display(deleted_side)
    )
    .into_bytes()
}

fn detect_file_directory_conflicts(
    auto: &mut BTreeMap<Vec<u8>, DiffEntry>,
    stages: &mut Vec<IndexEntry>,
    conflicts: &mut Vec<ConflictDescription>,
    messages: &mut Vec<MergeMessage>,
    ours: &BTreeMap<Vec<u8>, DiffEntry>,
    theirs: &BTreeMap<Vec<u8>, DiffEntry>,
    options: &MergeOptions,
) {
    let paths = auto.keys().cloned().collect::<Vec<_>>();
    for path in paths {
        if auto.get(&path).is_none() {
            continue;
        }
        let child_prefix = [path.as_slice(), b"/"].concat();
        if auto
            .keys()
            .any(|candidate| candidate.starts_with(&child_prefix))
        {
            let entry = auto.remove(&path).unwrap();
            let (label, stage) = if ours.contains_key(&path) {
                (options.labels[0].as_slice(), 2)
            } else if theirs.contains_key(&path) {
                (options.labels[2].as_slice(), 3)
            } else {
                (options.labels[0].as_slice(), 2)
            };
            let moved = [path.as_slice(), b"~", label].concat();
            auto.insert(moved.clone(), repath(&entry, &moved));
            push_stage(stages, &entry, stage, &moved);
            let message = format!(
                "CONFLICT (file/directory): directory in the way of {} from {}; moving it to {} instead.",
                display(&path), display(label), display(&moved)
            ).into_bytes();
            conflicts.push(ConflictDescription {
                kind: ConflictKind::FileDirectory,
                paths: vec![path.clone(), moved.clone()],
                message: message.clone(),
            });
            messages.push(MergeMessage {
                kind: b"CONFLICT (file/directory)".to_vec(),
                paths: vec![path, moved],
                message,
            });
        }
    }
}

// Tree identity comes from mode and OID; gitlink data is a display string whose
// formatting differs between tree readers.
fn same_entry_identity(left: Option<&DiffEntry>, right: Option<&DiffEntry>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => left.mode == right.mode && left.oid == right.oid,
        _ => false,
    }
}

/// Recompute work-tree updates relative to the original checked-out tree after
/// folding several merge heads into one synthetic result.
pub fn reset_worktree_update_base(
    repo: &Repository,
    result: &mut MergeResult,
    current_tree: ObjectId,
) -> Result<()> {
    let current = tree_diff::tree_snapshot(repo, &current_tree.to_hex())?;
    let mut paths = BTreeSet::new();
    paths.extend(current.keys().cloned());
    paths.extend(result.merged_entries.keys().cloned());
    result.worktree_updates = paths
        .into_iter()
        .filter_map(|path| {
            let old = current.get(&path);
            let new = result.merged_entries.get(&path);
            (!same_entry_identity(old, new)).then(|| WorktreeUpdate {
                path,
                entry: new.map(|entry| to_index_entry(entry, 0)),
                data: new.map(|entry| entry.data.clone()),
            })
        })
        .collect();
    Ok(())
}

fn directory_will_be_cleared(
    directory: &std::path::Path,
    prefix: &[u8],
    index: &Index,
    updates: &BTreeMap<&[u8], &WorktreeUpdate>,
) -> Result<bool> {
    for item in fs::read_dir(directory)? {
        let item = item?;
        let path = item.path();
        let file_name = item.file_name();
        let name = os_bytes(&file_name);
        let mut child = prefix.to_vec();
        if !child.is_empty() {
            child.push(b'/');
        }
        child.extend_from_slice(name);
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.is_dir() && !metadata.file_type().is_symlink() {
            if !directory_will_be_cleared(&path, &child, index, updates)? {
                return Ok(false);
            }
            continue;
        }
        let tracked = index.entries.iter().any(|entry| entry.path == child);
        let scheduled_for_removal = updates
            .get(child.as_slice())
            .is_some_and(|update| update.entry.is_none());
        if !tracked || !scheduled_for_removal {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Safely apply a merge result to the current index and working tree. Dirty or
/// untracked obstructions are detected before the first path is changed.
pub fn apply_worktree_updates(repo: &Repository, result: &MergeResult) -> Result<()> {
    apply_worktree_updates_inner(repo, result, WorktreeUpdateMode::Safe)
}

/// Apply updates while discarding tracked worktree changes but preserving
/// untracked files that would otherwise be overwritten.
pub fn apply_worktree_updates_preserving_untracked(
    repo: &Repository,
    result: &MergeResult,
) -> Result<()> {
    apply_worktree_updates_inner(repo, result, WorktreeUpdateMode::PreserveUntracked)
}

/// Apply a merge result while discarding all worktree changes, as for a hard reset.
pub fn force_apply_worktree_updates(repo: &Repository, result: &MergeResult) -> Result<()> {
    apply_worktree_updates_inner(repo, result, WorktreeUpdateMode::Force)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WorktreeUpdateMode {
    Safe,
    PreserveUntracked,
    Force,
}

fn apply_worktree_updates_inner(
    repo: &Repository,
    result: &MergeResult,
    mode: WorktreeUpdateMode,
) -> Result<()> {
    let root = require_worktree(repo)?;
    let index_before = repo.read_index()?;
    let config = crate::config::Config::read_all(Some(repo))?;
    let filemode = config
        .value("core.filemode")
        .is_none_or(crate::config::is_true);
    let symlinks = config
        .value("core.symlinks")
        .is_none_or(crate::config::is_true);
    let updates_by_path = result
        .worktree_updates
        .iter()
        .map(|update| (update.path.as_slice(), update))
        .collect::<BTreeMap<_, _>>();
    let submodules = index_before
        .entries
        .iter()
        .filter(|entry| entry.stage() == 0 && entry.mode & 0o170000 == 0o160000)
        .map(|entry| entry.path.clone())
        .collect::<Vec<_>>();
    let inside_submodule = |path: &[u8]| {
        submodules.iter().any(|submodule| {
            path.len() > submodule.len()
                && path.starts_with(submodule)
                && path.get(submodule.len()) == Some(&b'/')
        })
    };
    if mode != WorktreeUpdateMode::Force {
        let mut blocked = Vec::new();
        for update in &result.worktree_updates {
            if inside_submodule(&update.path) {
                continue;
            }
            let full = worktree_path(root, &update.path);
            let cleared_parent_paths = updates_by_path
                .iter()
                .filter_map(|(path, parent)| {
                    let mut prefix = path.to_vec();
                    prefix.push(b'/');
                    (update.path.starts_with(&prefix) && parent.entry.is_none())
                        .then_some(worktree_path(root, path))
                })
                .collect::<BTreeSet<_>>();
            let tracked = index_before
                .find(&update.path, 0)
                .or_else(|| index_before.find(&update.path, 2))
                .or_else(|| index_before.find(&update.path, 3));
            // The parent update is validated independently. Once it is removed,
            // the current child path cannot obstruct the replacement tree.
            let blocked_by_removed_parent = cleared_parent_paths
                .iter()
                .any(|parent| full.starts_with(parent));
            let mut current = (!blocked_by_removed_parent).then_some(full.as_path());
            let mut obstructed = false;
            while let Some(path) = current {
                if path == root {
                    break;
                }
                match fs::symlink_metadata(path) {
                    Ok(metadata) if path == full => {
                        if let Some(entry) = tracked {
                            obstructed = match mode {
                                WorktreeUpdateMode::Safe => {
                                    !entry_matches_worktree(entry, &full, filemode, symlinks)?
                                }
                                WorktreeUpdateMode::PreserveUntracked
                                    if metadata.is_dir() && update.entry.is_some() =>
                                {
                                    !directory_will_be_cleared(
                                        &full,
                                        &update.path,
                                        &index_before,
                                        &updates_by_path,
                                    )?
                                }
                                WorktreeUpdateMode::PreserveUntracked => false,
                                WorktreeUpdateMode::Force => unreachable!(),
                            };
                        } else if metadata.is_dir() && update.entry.is_some() {
                            obstructed = !directory_will_be_cleared(
                                &full,
                                &update.path,
                                &index_before,
                                &updates_by_path,
                            )?;
                        } else {
                            obstructed = update.entry.is_some();
                        }
                    }
                    Ok(metadata) if !metadata.is_dir() => {
                        obstructed = !cleared_parent_paths.contains(path);
                    }
                    Ok(_) => {}
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                        ) => {}
                    Err(error) => return Err(error.into()),
                }
                if obstructed {
                    break;
                }
                current = path.parent();
            }
            if obstructed {
                blocked.push(update.path.clone());
            }
        }
        for entry in result
            .index
            .entries
            .iter()
            .filter(|entry| entry.stage() == 0)
        {
            if index_before.find(&entry.path, 0).is_some()
                || index_before.find(&entry.path, 1).is_some()
                || index_before.find(&entry.path, 2).is_some()
                || index_before.find(&entry.path, 3).is_some()
                || updates_by_path.contains_key(entry.path.as_slice())
            {
                continue;
            }
            let full = worktree_path(root, &entry.path);
            let Ok(metadata) = fs::symlink_metadata(&full) else {
                continue;
            };
            let obstructed = if metadata.is_dir() && !metadata.file_type().is_symlink() {
                !directory_will_be_cleared(&full, &entry.path, &index_before, &updates_by_path)?
            } else {
                true
            };
            if obstructed {
                blocked.push(entry.path.clone());
            }
        }
        if !blocked.is_empty() {
            blocked.sort();
            blocked.dedup();
            let mut message =
                b"error: Your local changes to the following files would be overwritten by merge:\n"
                    .to_vec();
            for path in blocked {
                message.extend_from_slice(b"\t");
                message.extend_from_slice(&path);
                message.push(b'\n');
            }
            message.extend_from_slice(
                b"Please commit your changes or stash them before you merge.\nAborting\n",
            );
            return Err(Error::Exit(
                1,
                String::from_utf8_lossy(&message).into_owned(),
            ));
        }
    }
    for update in &result.worktree_updates {
        if inside_submodule(&update.path) {
            continue;
        }
        let full = worktree_path(root, &update.path);
        match (&update.entry, &update.data) {
            (Some(entry), Some(data)) => {
                prepare_worktree_path(root, &full)?;
                let content =
                    repo.convert_worktree_content(&update.path, data, WorktreeConversion::Smudge)?;
                checkout_blob(&full, entry, &content, symlinks, true)?;
            }
            _ => match fs::symlink_metadata(&full) {
                Ok(meta) if meta.is_dir() => fs::remove_dir_all(full)?,
                Ok(_) => remove_worktree_file(root, &full)?,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                Err(error) => return Err(error.into()),
            },
        }
    }
    let mut merged_index = result.index.clone();
    merged_index.version = index_before.version;
    repo.write_index(&merged_index)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ort_strategy_options_and_validates_thresholds() {
        let mut options = MergeOptions::default();
        options.apply_strategy_option("ours").unwrap();
        options
            .apply_strategy_option("ignore-space-change")
            .unwrap();
        options
            .apply_strategy_option("diff-algorithm=patience")
            .unwrap();
        options.apply_strategy_option("find-renames=73%").unwrap();
        assert_eq!(options.favor, Favor::Ours);
        assert_eq!(options.diff.whitespace, Whitespace::IgnoreChange);
        assert_eq!(options.diff.algorithm, Algorithm::Patience);
        assert_eq!(options.rename_threshold, 73);
        assert!(options.apply_strategy_option("find-renames=101").is_err());
    }
}
