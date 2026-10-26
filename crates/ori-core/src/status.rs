//! Working-tree status calculation. Presentation is left to the CLI layer.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::{Config, is_true};
use crate::ignore::IgnoreOptions;
use crate::index::IndexEntry;
use crate::repo::Repository;
use crate::walk::{DirectoryMode, EntryKind, WalkOptions, WorktreeIgnoreFiles, walk_worktree};
use crate::worktree::{
    entry_matches_worktree_with_conversion_and_index_mtime, os_bytes, worktree_path,
};
use crate::{ObjectId, Result};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IgnoredMode {
    #[default]
    None,
    Matching,
    Traditional,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusItem {
    pub path: Vec<u8>,
    pub original_path: Option<Vec<u8>>,
    pub index_status: char,
    pub worktree_status: char,
    pub ignored: bool,
    pub untracked: bool,
    pub head_mode: u32,
    pub index_mode: u32,
    pub worktree_mode: u32,
    pub head_oid: Option<ObjectId>,
    pub index_oid: Option<ObjectId>,
    pub stages: [Option<IndexEntry>; 3],
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StatusSnapshot {
    pub branch: Option<String>,
    pub head_oid: Option<ObjectId>,
    pub items: Vec<StatusItem>,
}

impl Repository {
    /// Calculate HEAD/index/worktree changes, plus untracked and optionally
    /// ignored paths. `untracked` accepts `no`, `normal`, or `all`.
    pub fn status_snapshot(&self, untracked: &str, show_ignored: bool) -> Result<StatusSnapshot> {
        self.status_snapshot_with_mode(
            untracked,
            if show_ignored {
                IgnoredMode::Traditional
            } else {
                IgnoredMode::None
            },
            |_, _| {},
        )
    }

    /// Calculate status while forwarding unreadable-directory warnings to the
    /// presentation layer.
    pub fn status_snapshot_with_warning<W>(
        &self,
        untracked: &str,
        show_ignored: bool,
        on_unreadable: W,
    ) -> Result<StatusSnapshot>
    where
        W: FnMut(&[u8], &std::io::Error),
    {
        self.status_snapshot_with_mode(
            untracked,
            if show_ignored {
                IgnoredMode::Traditional
            } else {
                IgnoredMode::None
            },
            on_unreadable,
        )
    }

    pub fn status_snapshot_with_mode<W>(
        &self,
        untracked: &str,
        ignored_mode: IgnoredMode,
        on_unreadable: W,
    ) -> Result<StatusSnapshot>
    where
        W: FnMut(&[u8], &std::io::Error),
    {
        let root = self
            .worktree
            .as_deref()
            .ok_or("this operation must be run in a work tree")?;
        let mut index = self.read_index()?;
        let index_mtime = fs::metadata(self.index_path())
            .ok()
            .and_then(|metadata| metadata.modified().ok());
        index.entries = self.expand_sparse_index_entries(&index)?;
        let head_oid = self.resolve_ref("HEAD").ok();
        let branch = crate::commit::head_branch(self);
        let head_entries = if head_oid.is_some() {
            self.read_tree_entries("HEAD").unwrap_or_default()
        } else {
            Vec::new()
        };
        let head: BTreeMap<Vec<u8>, IndexEntry> = head_entries
            .into_iter()
            .map(|entry| (entry.path.clone(), entry))
            .collect();
        let file_mode = Config::read_all(Some(self))?
            .value("core.filemode")
            .map(is_true)
            .unwrap_or(true);
        let mut staged: BTreeMap<Vec<u8>, char> = BTreeMap::new();
        let mut unstaged: BTreeMap<Vec<u8>, char> = BTreeMap::new();
        let mut items = BTreeMap::<Vec<u8>, StatusItem>::new();
        let mut stage_groups = BTreeMap::<Vec<u8>, [Option<IndexEntry>; 3]>::new();

        for entry in &index.entries {
            if entry.stage() > 0 {
                if (1..=3).contains(&entry.stage()) {
                    stage_groups
                        .entry(entry.path.clone())
                        .or_insert([None, None, None])[(entry.stage() - 1) as usize] =
                        Some(entry.clone());
                }
                continue;
            }
            if entry.flags.intent_to_add {
                continue;
            }
            let old = head.get(&entry.path);
            let code = match old {
                None => 'A',
                Some(old)
                    if old.oid != entry.oid
                        || canonical_mode(old.mode, file_mode)
                            != canonical_mode(entry.mode, file_mode) =>
                {
                    if file_type(old.mode) != file_type(entry.mode) {
                        'T'
                    } else {
                        'M'
                    }
                }
                _ => ' ',
            };
            if code != ' ' {
                staged.insert(entry.path.clone(), code);
            }
        }
        for (path, old) in &head {
            if index.find(path, 0).is_none() && !stage_groups.contains_key(path) {
                staged.insert(path.clone(), 'D');
            }
            let _ = old;
        }

        let symlinks = Config::read_all(Some(self))?
            .value("core.symlinks")
            .map(is_true)
            .unwrap_or(true);
        let mut tracked = BTreeSet::new();
        for entry in &index.entries {
            tracked.insert(entry.path.clone());
            if entry.stage() != 0 || entry.flags.skip_worktree || entry.flags.assume_valid {
                continue;
            }
            let path = worktree_path(root, &entry.path);
            let code = if entry.flags.intent_to_add {
                if fs::symlink_metadata(&path).is_err() {
                    'D'
                } else {
                    'A'
                }
            } else if entry.mode & 0o170000 == 0o160000 {
                submodule_worktree_status(entry, &path, untracked != "no")?
            } else if fs::symlink_metadata(&path).is_err() {
                'D'
            } else if !entry_matches_worktree_with_conversion_and_index_mtime(
                self,
                entry,
                &path,
                &entry.path,
                file_mode,
                symlinks,
                index_mtime,
            )? {
                let mode = fs::symlink_metadata(&path)
                    .ok()
                    .map(|m| {
                        if m.file_type().is_symlink() {
                            0o120000
                        } else {
                            0o100000
                        }
                    })
                    .unwrap_or(0);
                if mode != 0 && file_type(entry.mode) != file_type(mode) {
                    'T'
                } else {
                    'M'
                }
            } else {
                ' '
            };
            if code != ' ' {
                unstaged.insert(entry.path.clone(), code);
            }
        }

        for path in staged.keys().chain(unstaged.keys()) {
            let head_entry = head.get(path);
            let index_entry = index
                .find(path, 0)
                .filter(|entry| !entry.flags.intent_to_add);
            let stat_entry = index.find(path, 0);
            items.insert(
                path.clone(),
                StatusItem {
                    path: path.clone(),
                    original_path: None,
                    index_status: staged.get(path).copied().unwrap_or(' '),
                    worktree_status: unstaged.get(path).copied().unwrap_or(' '),
                    ignored: false,
                    untracked: false,
                    head_mode: head_entry.map_or(0, |e| e.mode),
                    index_mode: index_entry.map_or(0, |e| e.mode),
                    worktree_mode: worktree_mode(root, path, stat_entry),
                    head_oid: head_entry.map(|e| e.oid),
                    index_oid: index_entry.map(|e| e.oid),
                    stages: [None, None, None],
                },
            );
        }
        for (path, stages) in stage_groups {
            let present = stages.iter().filter(|entry| entry.is_some()).count();
            let (x, y) = if present == 1 {
                ('D', 'U')
            } else if stages[0].is_none() {
                ('A', 'A')
            } else {
                ('U', 'U')
            };
            let work_mode = worktree_mode(root, &path, None);
            items.insert(
                path.clone(),
                StatusItem {
                    path,
                    original_path: None,
                    index_status: x,
                    worktree_status: y,
                    ignored: false,
                    untracked: false,
                    head_mode: stages[0].as_ref().map_or(0, |e| e.mode),
                    index_mode: stages[1]
                        .as_ref()
                        .or(stages[2].as_ref())
                        .map_or(0, |e| e.mode),
                    worktree_mode: work_mode,
                    head_oid: stages[0].as_ref().map(|e| e.oid),
                    index_oid: stages[1].as_ref().or(stages[2].as_ref()).map(|e| e.oid),
                    stages,
                },
            );
        }

        if untracked != "no" || ignored_mode != IgnoredMode::None {
            let config = Config::read_all(Some(self))?;
            let excludes = config.value("core.excludesfile").map(expand_home);
            let ignore = IgnoreOptions {
                git_dir: b".git".to_vec(),
                core_excludes_file: excludes.as_ref().map(|p| os_bytes(p.as_os_str()).to_vec()),
                command_line_patterns: Vec::new(),
            };
            let provider = WorktreeIgnoreFiles::new(root);
            let config = Config::read_all(Some(self))?;
            let walked = walk_worktree(
                root,
                &index.entries,
                Some(&provider),
                Some(&ignore),
                WalkOptions {
                    ignore_case: config
                        .value("core.ignorecase")
                        .map(is_true)
                        .unwrap_or(false),
                    prune_ignored_directories: true,
                    directory_mode: match (untracked == "normal", ignored_mode) {
                        (true, IgnoredMode::Traditional) => {
                            DirectoryMode::UntrackedAndIgnoredTraditional
                        }
                        (true, IgnoredMode::Matching) => DirectoryMode::UntrackedAndIgnored,
                        (true, IgnoredMode::None) => DirectoryMode::Untracked,
                        (false, IgnoredMode::Traditional) => DirectoryMode::Ignored,
                        (false, IgnoredMode::Matching) => DirectoryMode::Ignored,
                        (false, IgnoredMode::None) => DirectoryMode::None,
                    },
                    skip_git_entries: true,
                    current_git_dir: Some(&self.git_dir),
                    include_empty_directories: false,
                    measure_ignored_directory_contents: false,
                },
                on_unreadable,
            )?;
            for entry in walked {
                if entry.tracked
                    || tracked.contains(&entry.path)
                    || (entry.kind == EntryKind::Directory
                        && entry.ignored
                        && entry.contains_tracked)
                {
                    continue;
                }
                let is_directory = matches!(entry.kind, EntryKind::Directory | EntryKind::Gitlink);
                let is_collapsed_untracked = untracked == "normal" && entry.untracked;
                let is_collapsed_ignored = ignored_mode == IgnoredMode::Traditional
                    && untracked == "normal"
                    && entry.kind == EntryKind::Directory
                    && !entry.ignored
                    && !entry.contains_tracked
                    && !entry.contains_untracked
                    && entry.contains_ignored;
                let ignored_entry = entry.ignored || is_collapsed_ignored;
                if entry.kind == EntryKind::Directory && !ignored_entry && !is_collapsed_untracked {
                    continue;
                }
                if ignored_entry && ignored_mode == IgnoredMode::None {
                    continue;
                }
                if !ignored_entry && untracked == "no" {
                    continue;
                }
                let mut path = entry.path;
                if is_directory {
                    path.push(b'/');
                }
                items.entry(path.clone()).or_insert(StatusItem {
                    path,
                    original_path: None,
                    index_status: if ignored_entry { '!' } else { '?' },
                    worktree_status: if ignored_entry { '!' } else { '?' },
                    ignored: ignored_entry,
                    untracked: !ignored_entry,
                    head_mode: 0,
                    index_mode: 0,
                    worktree_mode: 0,
                    head_oid: None,
                    index_oid: None,
                    stages: [None, None, None],
                });
            }
        }
        Ok(StatusSnapshot {
            branch,
            head_oid,
            items: items.into_values().collect(),
        })
    }
}

fn file_type(mode: u32) -> u32 {
    mode & 0o170000
}
fn submodule_worktree_status(
    entry: &IndexEntry,
    path: &std::path::Path,
    include_untracked: bool,
) -> Result<char> {
    if fs::symlink_metadata(path).is_err() {
        return Ok('D');
    }
    let Ok(submodule) = Repository::open_worktree(path) else {
        return Ok(' ');
    };
    if submodule
        .resolve_ref("HEAD")
        .is_ok_and(|head| head != entry.oid)
    {
        return Ok('M');
    }
    let snapshot =
        submodule.status_snapshot(if include_untracked { "all" } else { "no" }, false)?;
    if include_untracked && snapshot.items.iter().any(|item| item.untracked) {
        Ok('?')
    } else if snapshot
        .items
        .iter()
        .any(|item| item.index_status != ' ' || item.worktree_status != ' ')
    {
        Ok('m')
    } else {
        Ok(' ')
    }
}

fn canonical_mode(mode: u32, file_mode: bool) -> u32 {
    if !file_mode && file_type(mode) == 0o100000 {
        0o100000
    } else {
        mode
    }
}
fn worktree_mode(root: &Path, path: &[u8], index_entry: Option<&IndexEntry>) -> u32 {
    if let Some(entry) = index_entry
        && (entry.flags.skip_worktree || entry.mode & 0o170000 == 0o160000)
    {
        return entry.mode;
    }
    let absolute = worktree_path(root, path);
    fs::symlink_metadata(absolute)
        .ok()
        .map(|meta| {
            if meta.file_type().is_symlink() {
                0o120000
            } else if meta.is_dir() {
                0o040000
            } else {
                index_entry.map_or(0o100644, |entry| entry.mode)
            }
        })
        .unwrap_or(0)
}
fn expand_home(path: &str) -> PathBuf {
    if let Some(home) = std::env::var_os("HOME") {
        if path == "~" {
            return PathBuf::from(home);
        }
        if let Some(rest) = path.strip_prefix("~/") {
            return PathBuf::from(home).join(rest);
        }
    }
    Path::new(path).to_path_buf()
}
