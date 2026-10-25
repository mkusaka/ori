//! Shared work-tree traversal and untracked/ignored path classification.
//!
//! The walker is deliberately presentation-free: callers choose the output
//! mode and receive byte paths with their filesystem kind and index/ignore
//! classification. Unreadable subdirectories are reported through the supplied
//! hook and do not abort traversal; failures opening the work-tree root remain
//! errors.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::Result;
use crate::ignore::{IgnoreFileProvider, IgnoreOptions, check_ignore};
use crate::index::IndexEntry;
use crate::refs::valid_refname;
use crate::repo::Repository;
use crate::worktree::{os_bytes, worktree_path};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Directory,
    Symlink,
    /// A nested repository or an index gitlink. Traversal never enters it.
    Gitlink,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WalkEntry {
    /// Repository-relative path, without a trailing slash.
    pub path: Vec<u8>,
    pub kind: EntryKind,
    /// An exact index entry (case-folded when `core.ignorecase` is enabled).
    pub tracked: bool,
    /// Not tracked and not ignored. For directories this means that the
    /// directory has at least one untracked descendant and no tracked one.
    pub untracked: bool,
    pub ignored: bool,
    pub contains_tracked: bool,
    pub contains_untracked: bool,
    pub contains_ignored: bool,
    pub contains_files: bool,
    /// True when the directory contains no file-like entries below it.
    pub empty: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DirectoryMode {
    #[default]
    None,
    Untracked,
    Ignored,
    UntrackedAndIgnored,
    IgnoredTraditional,
    UntrackedAndIgnoredTraditional,
}

impl DirectoryMode {
    fn collapses_untracked(self) -> bool {
        matches!(
            self,
            Self::Untracked | Self::UntrackedAndIgnored | Self::UntrackedAndIgnoredTraditional
        )
    }

    fn collapses_ignored(self) -> bool {
        matches!(
            self,
            Self::Ignored
                | Self::UntrackedAndIgnored
                | Self::IgnoredTraditional
                | Self::UntrackedAndIgnoredTraditional
        )
    }

    fn collapses_ignored_content(self) -> bool {
        matches!(
            self,
            Self::IgnoredTraditional | Self::UntrackedAndIgnoredTraditional
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WalkOptions<'a> {
    /// Treat index paths as case-insensitive, as configured by core.ignorecase.
    pub ignore_case: bool,
    /// Do not inspect the contents of ignored directories.
    pub prune_ignored_directories: bool,
    /// Git's directory reporting mode (`--directory`, status normal mode, etc.).
    pub directory_mode: DirectoryMode,
    /// Omit `.git` administrative entries at any depth.
    pub skip_git_entries: bool,
    /// The owning repository's git directory, so it is not mistaken for a
    /// nested repository when traversal starts above its work-tree root.
    pub current_git_dir: Option<&'a Path>,
    /// With directory collapsing enabled, keep empty directories. This is used
    /// by `ls-files --directory`; status never reports them.
    pub include_empty_directories: bool,
    /// Inspect ignored directory contents only to determine whether
    /// `--no-empty-directory` should suppress them.
    pub measure_ignored_directory_contents: bool,
}

#[derive(Default)]
struct Summary {
    contains_tracked: bool,
    contains_untracked: bool,
    contains_ignored: bool,
    contains_files: bool,
    unreadable: bool,
}

/// Walk a work tree once, classifying every visited entry against the index and
/// ignore rules. The ignore provider/options may be omitted for callers such
/// as directory-to-directory diff that only need filesystem kinds.
pub fn walk_worktree<W>(
    root: &Path,
    index: &[IndexEntry],
    ignore_files: Option<&dyn IgnoreFileProvider>,
    ignore_options: Option<&IgnoreOptions>,
    options: WalkOptions<'_>,
    mut on_unreadable: W,
) -> Result<Vec<WalkEntry>>
where
    W: FnMut(&[u8], &io::Error),
{
    let mut entries = Vec::new();
    walk_directory(
        root,
        root,
        &mut Vec::new(),
        index,
        ignore_files,
        ignore_options,
        options,
        &mut on_unreadable,
        &mut entries,
    )?;
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    if options.directory_mode != DirectoryMode::None {
        entries = collapse_worktree_entries(
            entries,
            options.directory_mode,
            options.include_empty_directories,
            |_| true,
        );
    }
    Ok(entries)
}

/// Collapse eligible directory entries using the same rules as the work-tree
/// walker. `include_directory` lets callers apply pathspec selection before
/// collapsing, so a wildcard selecting one file does not hide it beneath an
/// unrelated directory entry.
pub fn collapse_worktree_entries<F>(
    entries: Vec<WalkEntry>,
    mode: DirectoryMode,
    include_empty_directories: bool,
    mut include_directory: F,
) -> Vec<WalkEntry>
where
    F: FnMut(&[u8]) -> bool,
{
    collapse(
        entries,
        mode,
        include_empty_directories,
        &mut include_directory,
    )
}

#[allow(clippy::too_many_arguments)]
fn walk_directory<W>(
    root: &Path,
    directory: &Path,
    prefix: &mut Vec<u8>,
    index: &[IndexEntry],
    ignore_files: Option<&dyn IgnoreFileProvider>,
    ignore_options: Option<&IgnoreOptions>,
    options: WalkOptions<'_>,
    on_unreadable: &mut W,
    output: &mut Vec<WalkEntry>,
) -> Result<Summary>
where
    W: FnMut(&[u8], &io::Error),
{
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if directory != root => {
            on_unreadable(prefix, &error);
            return Ok(Summary {
                unreadable: true,
                ..Summary::default()
            });
        }
        Err(error) => return Err(error.into()),
    };
    let mut children = Vec::new();
    for entry in entries {
        children.push(entry?);
    }
    children.sort_by(|left, right| os_bytes(&left.file_name()).cmp(os_bytes(&right.file_name())));
    let mut summary = Summary::default();
    for child in children {
        let name = child.file_name();
        if options.skip_git_entries && os_bytes(&name) == b".git" {
            continue;
        }
        let old_len = prefix.len();
        if !prefix.is_empty() {
            prefix.push(b'/');
        }
        prefix.extend_from_slice(os_bytes(&name));
        let path = child.path();
        let metadata = fs::symlink_metadata(&path)?;
        let exact = index
            .iter()
            .any(|item| paths_equal(&item.path, prefix, options.ignore_case));
        let indexed_gitlink = index.iter().any(|item| {
            item.mode == 0o160000 && paths_equal(&item.path, prefix, options.ignore_case)
        });
        let is_directory = metadata.is_dir();
        let is_nested_repository = is_directory
            && path.join(".git").exists()
            && Repository::open_worktree(&path).is_ok_and(|nested| {
                options.current_git_dir != Some(nested.git_dir.as_path()) && has_valid_head(&nested)
            });
        let kind = if metadata.file_type().is_symlink() {
            EntryKind::Symlink
        } else if is_directory && (indexed_gitlink || is_nested_repository) {
            EntryKind::Gitlink
        } else if is_directory {
            EntryKind::Directory
        } else {
            EntryKind::File
        };
        let tracked_descendant = index.iter().any(|item| {
            item.path.len() > prefix.len()
                && path_starts_with(&item.path, prefix, options.ignore_case)
                && item.path.get(prefix.len()) == Some(&b'/')
        });
        let ignored = ignore_files
            .zip(ignore_options)
            .and_then(|(files, ignore)| {
                check_ignore(
                    files,
                    prefix,
                    kind == EntryKind::Directory || kind == EntryKind::Gitlink,
                    ignore,
                )
            })
            .is_some_and(|matched| matched.ignored);

        if kind == EntryKind::Directory {
            let position = output.len();
            output.push(WalkEntry {
                path: prefix.clone(),
                kind,
                tracked: exact,
                untracked: false,
                ignored,
                contains_tracked: exact || tracked_descendant,
                contains_untracked: false,
                contains_ignored: false,
                contains_files: false,
                empty: false,
            });
            let should_prune = ignored
                && !tracked_descendant
                && (options.prune_ignored_directories
                    || options.directory_mode.collapses_ignored());
            let mut child_summary = Summary {
                contains_tracked: tracked_descendant,
                contains_untracked: false,
                contains_ignored: false,
                contains_files: tracked_descendant || !options.measure_ignored_directory_contents,
                unreadable: false,
            };
            if should_prune && options.measure_ignored_directory_contents {
                child_summary.contains_files = directory_has_files(&path, prefix, on_unreadable);
            }
            if !should_prune {
                child_summary = walk_directory(
                    root,
                    &path,
                    prefix,
                    index,
                    ignore_files,
                    ignore_options,
                    options,
                    on_unreadable,
                    output,
                )?;
            }
            let contains_tracked = exact || child_summary.contains_tracked || tracked_descendant;
            let contains_untracked =
                !ignored && (child_summary.contains_untracked || child_summary.unreadable);
            let contains_ignored = ignored || child_summary.contains_ignored;
            let contains_files = exact
                || tracked_descendant
                || child_summary.contains_files
                || child_summary.unreadable;
            output[position].contains_tracked = contains_tracked;
            output[position].contains_untracked = contains_untracked;
            output[position].contains_ignored = contains_ignored;
            output[position].contains_files = contains_files;
            output[position].empty = !contains_files;
            output[position].untracked = !exact && !contains_tracked && contains_untracked;
            summary.contains_tracked |= contains_tracked;
            summary.contains_untracked |= contains_untracked;
            summary.contains_ignored |= contains_ignored;
            summary.contains_files |= contains_files;
            summary.unreadable |= child_summary.unreadable;
        } else {
            let is_tracked = exact;
            let untracked = !is_tracked && !ignored;
            output.push(WalkEntry {
                path: prefix.clone(),
                kind,
                tracked: is_tracked,
                untracked,
                ignored,
                contains_tracked: is_tracked,
                contains_untracked: untracked,
                contains_ignored: ignored,
                contains_files: true,
                empty: false,
            });
            summary.contains_tracked |= is_tracked || tracked_descendant;
            summary.contains_untracked |= untracked;
            summary.contains_ignored |= ignored;
            summary.contains_files = true;
        }
        prefix.truncate(old_len);
    }
    Ok(summary)
}

fn has_valid_head(repo: &Repository) -> bool {
    let Ok(head) = fs::read(repo.git_dir.join("HEAD")) else {
        return false;
    };
    let head = head.strip_suffix(b"\n").unwrap_or(&head);
    if let Some(reference) = head.strip_prefix(b"ref: ") {
        return std::str::from_utf8(reference).is_ok_and(|name| valid_refname(name, true, false));
    }
    repo.resolve_ref("HEAD").is_ok()
}

fn directory_has_files<W>(directory: &Path, prefix: &[u8], on_unreadable: &mut W) -> bool
where
    W: FnMut(&[u8], &io::Error),
{
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) => {
            on_unreadable(prefix, &error);
            return true;
        }
    };
    for entry in entries {
        let Ok(entry) = entry else {
            return true;
        };
        let name = entry.file_name();
        if os_bytes(&name) == b".git" {
            continue;
        }
        let path = entry.path();
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            return true;
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return true;
        }
        if path.join(".git").exists() && Repository::open_worktree(&path).is_ok() {
            return true;
        }
        let mut child_prefix = prefix.to_vec();
        if !child_prefix.is_empty() {
            child_prefix.push(b'/');
        }
        child_prefix.extend_from_slice(os_bytes(&name));
        if directory_has_files(&path, &child_prefix, on_unreadable) {
            return true;
        }
    }
    false
}

fn collapse<F>(
    mut entries: Vec<WalkEntry>,
    mode: DirectoryMode,
    include_empty_directories: bool,
    include_directory: &mut F,
) -> Vec<WalkEntry>
where
    F: FnMut(&[u8]) -> bool,
{
    let mut roots = Vec::<(Vec<u8>, bool)>::new();
    for entry in &entries {
        let selected = include_directory(&entry.path);
        let ignored_dir = selected
            && mode.collapses_ignored()
            && entry.kind == EntryKind::Directory
            && (entry.ignored
                || (mode.collapses_ignored_content()
                    && entry.contains_ignored
                    && !entry.contains_untracked))
            && !entry.contains_tracked
            && (include_empty_directories || !entry.empty);
        let untracked_dir = selected
            && mode.collapses_untracked()
            && entry.kind == EntryKind::Directory
            && (entry.untracked
                || (include_empty_directories && entry.empty && !entry.tracked && !entry.ignored));
        if ignored_dir {
            roots.push((entry.path.clone(), true));
        } else if untracked_dir {
            roots.push((entry.path.clone(), false));
        }
    }
    roots.sort_by(|(left, _), (right, _)| left.len().cmp(&right.len()).then(left.cmp(right)));
    let mut selected = Vec::<(Vec<u8>, bool)>::new();
    for (path, ignored_root) in roots {
        if selected
            .iter()
            .any(|(parent, parent_ignored)| *parent_ignored && path_below(&path, parent))
        {
            continue;
        }
        selected.push((path, ignored_root));
    }
    entries.retain(|entry| {
        !selected.iter().any(|(parent, ignored_root)| {
            entry.path != *parent
                && path_below(&entry.path, parent)
                && (*ignored_root || !mode.collapses_ignored() || !entry.ignored)
        })
    });
    entries
}

fn path_below(path: &[u8], parent: &[u8]) -> bool {
    path.len() > parent.len() && path.starts_with(parent) && path.get(parent.len()) == Some(&b'/')
}

fn paths_equal(left: &[u8], right: &[u8], ignore_case: bool) -> bool {
    if left.len() != right.len() {
        return false;
    }
    if ignore_case {
        left.iter()
            .zip(right)
            .all(|(a, b)| a.eq_ignore_ascii_case(b))
    } else {
        left == right
    }
}

fn path_starts_with(path: &[u8], prefix: &[u8], ignore_case: bool) -> bool {
    if path.len() < prefix.len() {
        return false;
    }
    paths_equal(&path[..prefix.len()], prefix, ignore_case)
}

/// A filesystem-backed ignore provider for core work-tree operations.
pub struct WorktreeIgnoreFiles {
    root: PathBuf,
}

impl WorktreeIgnoreFiles {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }
}

impl IgnoreFileProvider for WorktreeIgnoreFiles {
    fn read_ignore_file(&self, path: &[u8]) -> Option<Vec<u8>> {
        let relative = worktree_path(Path::new(""), path);
        let path = if relative.is_absolute() {
            relative
        } else {
            self.root.join(relative)
        };
        fs::read(path).ok()
    }
}
