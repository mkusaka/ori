//! Tree/index/work-tree file queues built on top of the line diff engine.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use crate::config::{Config, is_true};
use crate::object::typed::{Commit, Tag, Tree};
use crate::object::{GitObject, ObjectKind};
use crate::repo::Repository;
use crate::worktree::{read_worktree_file, worktree_path};
use crate::{Error, ObjectId, Result};

type TreeSnapshot = BTreeMap<Vec<u8>, DiffEntry>;
type TreeSnapshotPair = (TreeSnapshot, TreeSnapshot);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffEntry {
    pub path: Vec<u8>,
    pub mode: u32,
    pub oid: ObjectId,
    pub data: Vec<u8>,
}

pub struct WorktreeSnapshot {
    pub entries: BTreeMap<Vec<u8>, DiffEntry>,
    pub warnings: Vec<String>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Deleted,
    Modified,
    TypeChanged,
    Renamed,
    Copied,
}
impl ChangeKind {
    pub fn letter(self) -> u8 {
        match self {
            Self::Added => b'A',
            Self::Deleted => b'D',
            Self::Modified => b'M',
            Self::TypeChanged => b'T',
            Self::Renamed => b'R',
            Self::Copied => b'C',
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffChange {
    pub kind: ChangeKind,
    pub old: Option<DiffEntry>,
    pub new: Option<DiffEntry>,
    pub similarity: Option<u8>,
}
impl DiffChange {
    pub fn path(&self) -> &[u8] {
        self.new
            .as_ref()
            .or(self.old.as_ref())
            .map_or(b"", |e| e.path.as_slice())
    }
}

/// Look up a single entry in a tree without flattening unrelated paths or
/// reading their blobs. `path` is a repository-relative byte path.
pub fn path_entry(
    repo: &Repository,
    mut tree: ObjectId,
    path: &[u8],
) -> Result<Option<(u32, ObjectId)>> {
    let components = path
        .split(|byte| *byte == b'/')
        .filter(|component| !component.is_empty() && *component != b".")
        .collect::<Vec<_>>();
    if components.is_empty() {
        return Ok(None);
    }
    for (index, component) in components.iter().enumerate() {
        let object = repo.read_object(&tree)?;
        if object.kind != ObjectKind::Tree {
            return Ok(None);
        }
        let Some((mode, oid)) = Tree::find_entry(&object.data, repo.hash, component)? else {
            return Ok(None);
        };
        if index + 1 == components.len() {
            return Ok(Some((mode, oid)));
        }
        if mode & 0o170000 != 0o040000 {
            return Ok(None);
        }
        tree = oid;
    }
    Ok(None)
}

/// The file deleted between `old_tree` and `new_tree` that `content` was most
/// likely renamed from, judged by the same similarity score and default 50%
/// threshold as rename detection in `diff -M`.
pub fn similar_deleted_path(
    repo: &Repository,
    old_tree: ObjectId,
    new_tree: ObjectId,
    content: &[u8],
) -> Result<Option<Vec<u8>>> {
    let mut old_files = Vec::new();
    list_files(repo, old_tree, &mut Vec::new(), &mut old_files)?;
    let mut new_files = Vec::new();
    list_files(repo, new_tree, &mut Vec::new(), &mut new_files)?;
    let remaining = new_files
        .into_iter()
        .map(|(path, _)| path)
        .collect::<BTreeSet<_>>();
    let mut best: Option<(u8, Vec<u8>)> = None;
    for (path, oid) in old_files {
        if remaining.contains(&path) {
            continue;
        }
        let score = similarity(&read_blob(repo, oid)?, content);
        if score >= 50 && best.as_ref().is_none_or(|(held, _)| score > *held) {
            best = Some((score, path));
        }
    }
    Ok(best.map(|(_, path)| path))
}

/// Regular files and symlinks under `tree`, in tree order.
fn list_files(
    repo: &Repository,
    tree: ObjectId,
    prefix: &mut Vec<u8>,
    out: &mut Vec<(Vec<u8>, ObjectId)>,
) -> Result<()> {
    let object = repo.read_object(&tree)?;
    if object.kind != ObjectKind::Tree {
        return Err(Error::fatal("not a tree object"));
    }
    for entry in Tree::parse(&object.data, repo.hash)?.entries {
        let old_len = prefix.len();
        if old_len > 0 {
            prefix.push(b'/');
        }
        prefix.extend_from_slice(&entry.name);
        match entry.mode & 0o170000 {
            0o040000 => list_files(repo, entry.oid, prefix, out)?,
            0o160000 => {}
            _ => out.push((prefix.clone(), entry.oid)),
        }
        prefix.truncate(old_len);
    }
    Ok(())
}

/// Find the first path in a tree that refers to a particular blob. This is
/// used at rename boundaries after the path-limited lookup misses.
pub fn find_blob_path(
    repo: &Repository,
    tree: ObjectId,
    blob: ObjectId,
) -> Result<Option<Vec<u8>>> {
    find_blob_path_inner(repo, tree, blob, &mut Vec::new())
}

fn find_blob_path_inner(
    repo: &Repository,
    tree: ObjectId,
    blob: ObjectId,
    path: &mut Vec<u8>,
) -> Result<Option<Vec<u8>>> {
    let object = repo.read_object(&tree)?;
    if object.kind != ObjectKind::Tree {
        return Err(Error::fatal("not a tree object"));
    }
    let parsed = Tree::parse(&object.data, repo.hash)?;
    for entry in parsed.entries {
        let old_len = path.len();
        if old_len > 0 {
            path.push(b'/');
        }
        path.extend_from_slice(&entry.name);
        let result = if entry.mode & 0o170000 == 0o040000 {
            find_blob_path_inner(repo, entry.oid, blob, path)?
        } else if entry.mode & 0o170000 != 0o160000 && entry.oid == blob {
            Some(path.clone())
        } else {
            None
        };
        path.truncate(old_len);
        if result.is_some() {
            return Ok(result);
        }
    }
    Ok(None)
}

pub fn tree_snapshot(repo: &Repository, treeish: &str) -> Result<BTreeMap<Vec<u8>, DiffEntry>> {
    let oid = peel_tree(repo, crate::revision::resolve(repo, treeish)?)?;
    let mut out = BTreeMap::new();
    flatten(repo, oid, &mut Vec::new(), &mut out)?;
    Ok(out)
}

/// Flatten only paths below changed subtrees when comparing two trees.
pub fn tree_snapshot_to_worktree(repo: &Repository, before: &str) -> Result<TreeSnapshotPair> {
    let (mut old, head) = tree_snapshot_pair(repo, before, "HEAD")?;
    let status = repo.status_snapshot("no", false)?;
    let mut paths = old
        .keys()
        .chain(head.keys())
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    paths.extend(
        status
            .items
            .iter()
            .filter(|item| !item.untracked)
            .map(|item| item.path.clone()),
    );
    for path in &paths {
        if !old.contains_key(path)
            && !head.contains_key(path)
            && let Some(entry) = tree_entry(repo, before, path)?
        {
            old.insert(path.clone(), entry);
        }
    }
    let worktree = worktree_snapshot(repo, paths.into_iter().collect::<Vec<_>>())?;
    Ok((old, worktree))
}

pub fn tree_snapshot_pair(repo: &Repository, left: &str, right: &str) -> Result<TreeSnapshotPair> {
    let left = peel_tree(repo, crate::revision::resolve(repo, left)?)?;
    let right = peel_tree(repo, crate::revision::resolve(repo, right)?)?;
    let mut old = BTreeMap::new();
    let mut new = BTreeMap::new();
    compare_tree_nodes(
        repo,
        TreeNode::Tree(left),
        TreeNode::Tree(right),
        &mut Vec::new(),
        &mut old,
        &mut new,
    )?;
    Ok((old, new))
}

#[derive(Clone)]
enum TreeNode {
    Tree(ObjectId),
    Entry(crate::object::typed::TreeEntry),
}

fn compare_tree_nodes(
    repo: &Repository,
    left: TreeNode,
    right: TreeNode,
    prefix: &mut Vec<u8>,
    old: &mut BTreeMap<Vec<u8>, DiffEntry>,
    new: &mut BTreeMap<Vec<u8>, DiffEntry>,
) -> Result<()> {
    match (&left, &right) {
        (TreeNode::Tree(left), TreeNode::Tree(right)) if left == right => Ok(()),
        (TreeNode::Tree(left), TreeNode::Tree(right)) => {
            let left_entries = tree_entries(repo, *left)?;
            let right_entries = tree_entries(repo, *right)?;
            let mut names = left_entries
                .keys()
                .chain(right_entries.keys())
                .cloned()
                .collect::<std::collections::BTreeSet<_>>();
            while let Some(name) = names.pop_first() {
                let left = left_entries.get(&name).cloned().map(tree_node);
                let right = right_entries.get(&name).cloned().map(tree_node);
                let length = prefix.len();
                if length > 0 {
                    prefix.push(b'/');
                }
                prefix.extend_from_slice(&name);
                match (left, right) {
                    (Some(left), Some(right)) => {
                        compare_tree_nodes(repo, left, right, prefix, old, new)?;
                    }
                    (Some(node), None) => collect_tree_node(repo, node, prefix, old)?,
                    (None, Some(node)) => collect_tree_node(repo, node, prefix, new)?,
                    (None, None) => unreachable!(),
                }
                prefix.truncate(length);
            }
            Ok(())
        }
        (TreeNode::Entry(left), TreeNode::Entry(right))
            if left.mode == right.mode && left.oid == right.oid =>
        {
            Ok(())
        }
        _ => {
            collect_tree_node(repo, left, prefix, old)?;
            collect_tree_node(repo, right, prefix, new)
        }
    }
}

fn tree_node(entry: crate::object::typed::TreeEntry) -> TreeNode {
    if entry.mode & 0o170000 == 0o040000 {
        TreeNode::Tree(entry.oid)
    } else {
        TreeNode::Entry(entry)
    }
}

fn tree_entries(
    repo: &Repository,
    oid: ObjectId,
) -> Result<BTreeMap<Vec<u8>, crate::object::typed::TreeEntry>> {
    let object = repo.read_object(&oid)?;
    if object.kind != ObjectKind::Tree {
        return Err(Error::fatal("object is not a tree"));
    }
    Ok(Tree::parse(&object.data, repo.hash)?
        .entries
        .into_iter()
        .map(|entry| (entry.name.clone(), entry))
        .collect())
}

fn collect_tree_node(
    repo: &Repository,
    node: TreeNode,
    prefix: &mut Vec<u8>,
    output: &mut BTreeMap<Vec<u8>, DiffEntry>,
) -> Result<()> {
    match node {
        TreeNode::Tree(oid) => {
            for entry in tree_entries(repo, oid)?.into_values() {
                let length = prefix.len();
                if length > 0 {
                    prefix.push(b'/');
                }
                prefix.extend_from_slice(&entry.name);
                collect_tree_node(repo, tree_node(entry), prefix, output)?;
                prefix.truncate(length);
            }
            Ok(())
        }
        TreeNode::Entry(entry) => {
            let data = if entry.mode & 0o170000 == 0o160000 {
                format!("Subproject commit {}\n", entry.oid).into_bytes()
            } else {
                read_blob(repo, entry.oid)?
            };
            output.insert(
                prefix.clone(),
                DiffEntry {
                    path: prefix.clone(),
                    mode: entry.mode,
                    oid: entry.oid,
                    data,
                },
            );
            Ok(())
        }
    }
}

/// Read one entry from a tree without expanding unrelated subtrees or blobs.
pub fn tree_entry(repo: &Repository, treeish: &str, path: &[u8]) -> Result<Option<DiffEntry>> {
    let oid = crate::revision::resolve(repo, treeish)?;
    let Some((path, mode, oid)) = tree_entry_oid(repo, oid, path)? else {
        return Ok(None);
    };
    let data = if mode & 0o170000 == 0o160000 {
        format!("Subproject commit {oid}\n").into_bytes()
    } else {
        read_blob(repo, oid)?
    };
    Ok(Some(DiffEntry {
        path,
        mode,
        oid,
        data,
    }))
}

/// Resolve a path in a tree without reading the referenced blob.
pub fn tree_entry_oid(
    repo: &Repository,
    treeish: ObjectId,
    path: &[u8],
) -> Result<Option<(Vec<u8>, u32, ObjectId)>> {
    let mut tree_oid = peel_tree(repo, treeish)?;
    let components = path.split(|byte| *byte == b'/').collect::<Vec<_>>();
    if components.iter().any(|component| component.is_empty()) {
        return Ok(None);
    }
    let mut full_path = Vec::with_capacity(path.len());
    for (index, component) in components.iter().enumerate() {
        let tree = Tree::parse(&repo.read_object(&tree_oid)?.data, repo.hash)?;
        let Some(entry) = tree
            .entries
            .into_iter()
            .find(|entry| entry.name == *component)
        else {
            return Ok(None);
        };
        if !full_path.is_empty() {
            full_path.push(b'/');
        }
        full_path.extend_from_slice(component);
        let is_last = index + 1 == components.len();
        if !is_last {
            if entry.mode & 0o170000 != 0o040000 {
                return Ok(None);
            }
            tree_oid = entry.oid;
            continue;
        }
        return Ok(Some((full_path, entry.mode, entry.oid)));
    }
    Ok(None)
}
pub fn index_snapshot(repo: &Repository) -> Result<BTreeMap<Vec<u8>, DiffEntry>> {
    let mut out = BTreeMap::new();
    for entry in repo.read_index()?.entries {
        let data = if entry.mode & 0o170000 == 0o160000 {
            format!("Subproject commit {}\n", entry.oid).into_bytes()
        } else if entry.stage() != 0 {
            entry.oid.as_bytes().to_vec()
        } else if entry.flags.intent_to_add {
            Vec::new()
        } else {
            read_blob(repo, entry.oid)?
        };
        out.entry(entry.path.clone()).or_insert(DiffEntry {
            path: entry.path,
            mode: entry.mode,
            oid: entry.oid,
            data,
        });
    }
    Ok(out)
}
pub fn worktree_snapshot(
    repo: &Repository,
    paths: impl IntoIterator<Item = Vec<u8>>,
) -> Result<BTreeMap<Vec<u8>, DiffEntry>> {
    Ok(worktree_snapshot_inner(repo, paths, false)?.entries)
}

pub fn worktree_snapshot_for_diff(
    repo: &Repository,
    paths: impl IntoIterator<Item = Vec<u8>>,
) -> Result<WorktreeSnapshot> {
    worktree_snapshot_inner(repo, paths, true)
}

fn worktree_snapshot_inner(
    repo: &Repository,
    paths: impl IntoIterator<Item = Vec<u8>>,
    safecrlf_warn_only: bool,
) -> Result<WorktreeSnapshot> {
    let root = repo
        .worktree
        .as_deref()
        .ok_or_else(|| Error::fatal("this operation must be run in a work tree"))?;
    let config = Config::read_all(Some(repo))?;
    let filemode = config.value("core.filemode").is_none_or(is_true);
    let symlinks = config.value("core.symlinks").is_none_or(is_true);
    let index = repo.read_index()?.entries;
    let indexed = index
        .iter()
        .filter(|entry| entry.stage() == 0)
        .map(|entry| (entry.path.clone(), entry.oid))
        .collect::<BTreeMap<_, _>>();
    let gitlinks = index
        .into_iter()
        .filter(|entry| entry.stage() == 0 && entry.mode & 0o170000 == 0o160000)
        .map(|entry| (entry.path, entry.mode))
        .collect::<BTreeMap<_, _>>();
    let mut out = BTreeMap::new();
    let mut warnings = Vec::new();
    let paths = paths.into_iter().collect::<std::collections::BTreeSet<_>>();
    for path in paths {
        let full = worktree_path(root, &path);
        if let Ok(submodule) = Repository::open_worktree(&full)
            && let Ok(oid) = submodule.resolve_ref("HEAD")
        {
            let mode = gitlinks.get(&path).copied().unwrap_or(0o160000);
            out.insert(
                path.clone(),
                DiffEntry {
                    path,
                    mode,
                    oid,
                    data: format!("Subproject commit {oid}\n").into_bytes(),
                },
            );
            continue;
        }
        if let (Some(mode), Some(oid)) = (gitlinks.get(&path), indexed.get(&path)) {
            // An existing but uninitialized submodule still represents its
            // indexed gitlink. A missing path, however, is a worktree deletion.
            if fs::symlink_metadata(&full).is_err() {
                continue;
            }
            out.insert(
                path.clone(),
                DiffEntry {
                    path: path.clone(),
                    mode: *mode,
                    oid: *oid,
                    data: format!("Subproject commit {oid}\n").into_bytes(),
                },
            );
            continue;
        }
        let Ok((mut data, mode, _)) = read_worktree_file(&full, filemode, symlinks) else {
            continue;
        };
        let raw_oid = GitObject {
            kind: ObjectKind::Blob,
            data: data.clone(),
        }
        .oid(repo.hash);
        if mode != 0o120000 && indexed.get(&path).is_some_and(|oid| *oid != raw_oid) {
            if safecrlf_warn_only {
                let (cleaned, warning) = repo.convert_worktree_content_for_diff(&path, &data)?;
                data = cleaned;
                warnings.extend(warning);
            } else {
                data = repo.convert_worktree_content(
                    &path,
                    &data,
                    crate::worktree::WorktreeConversion::Clean,
                )?;
            }
        }
        let oid = GitObject {
            kind: ObjectKind::Blob,
            data: data.clone(),
        }
        .oid(repo.hash);
        out.insert(
            path.clone(),
            DiffEntry {
                path,
                mode,
                oid,
                data,
            },
        );
    }
    Ok(WorktreeSnapshot {
        entries: out,
        warnings,
    })
}
pub fn compare(
    old: &BTreeMap<Vec<u8>, DiffEntry>,
    new: &BTreeMap<Vec<u8>, DiffEntry>,
) -> Vec<DiffChange> {
    let mut paths = old.keys().chain(new.keys()).cloned().collect::<Vec<_>>();
    paths.sort();
    paths.dedup();
    paths
        .into_iter()
        .filter_map(|p| match (old.get(&p), new.get(&p)) {
            (None, Some(n)) => Some(DiffChange {
                kind: ChangeKind::Added,
                old: None,
                new: Some(n.clone()),
                similarity: None,
            }),
            (Some(o), None) => Some(DiffChange {
                kind: ChangeKind::Deleted,
                old: Some(o.clone()),
                new: None,
                similarity: None,
            }),
            (Some(o), Some(n)) if o.mode != n.mode || o.data != n.data => Some(DiffChange {
                kind: if file_type(o.mode) != file_type(n.mode) {
                    ChangeKind::TypeChanged
                } else {
                    ChangeKind::Modified
                },
                old: Some(o.clone()),
                new: Some(n.clone()),
                similarity: None,
            }),
            _ => None,
        })
        .collect()
}

pub fn detect_renames(
    changes: &mut Vec<DiffChange>,
    threshold: u8,
    _copies: bool,
    _harder: bool,
    limit: usize,
) {
    let deleted = changes
        .iter()
        .enumerate()
        .filter_map(|(i, c)| (c.kind == ChangeKind::Deleted).then_some(i))
        .collect::<Vec<_>>();
    let added = changes
        .iter()
        .enumerate()
        .filter_map(|(i, c)| (c.kind == ChangeKind::Added).then_some(i))
        .collect::<Vec<_>>();
    if limit != 0 && deleted.len().max(added.len()) > limit {
        return;
    }
    let mut candidates = Vec::new();
    for &d in &deleted {
        for &a in &added {
            let (Some(old), Some(new)) = (&changes[d].old, &changes[a].new) else {
                continue;
            };
            if old.mode == new.mode {
                let score = similarity(&old.data, &new.data);
                if score >= threshold {
                    candidates.push((score, d, a));
                }
            }
        }
    }
    candidates.sort_by(|x, y| {
        y.0.cmp(&x.0)
            .then_with(|| changes[x.2].path().cmp(changes[y.2].path()))
    });
    let mut used_d = std::collections::BTreeSet::new();
    let mut used_a = std::collections::BTreeSet::new();
    let mut pairs = Vec::new();
    for candidate in candidates {
        if !used_d.contains(&candidate.1) && !used_a.contains(&candidate.2) {
            used_d.insert(candidate.1);
            used_a.insert(candidate.2);
            pairs.push(candidate);
        }
    }
    if pairs.is_empty() {
        return;
    }
    let mut consumed = std::collections::BTreeSet::new();
    let mut replacements = BTreeMap::new();
    for (score, d, a) in pairs {
        let (Some(old), Some(new)) = (changes[d].old.clone(), changes[a].new.clone()) else {
            continue;
        };
        consumed.insert(d);
        consumed.insert(a);
        replacements.insert(
            a,
            DiffChange {
                kind: ChangeKind::Renamed,
                old: Some(old),
                new: Some(new),
                similarity: Some(score),
            },
        );
    }
    let original = std::mem::take(changes);
    *changes = original
        .into_iter()
        .enumerate()
        .filter_map(|(i, c)| {
            if consumed.contains(&i) {
                replacements.remove(&i)
            } else {
                Some(c)
            }
        })
        .collect();
}

pub fn detect_copies(
    changes: &mut [DiffChange],
    sources: &[DiffEntry],
    threshold: u8,
    limit: usize,
) {
    let adds = changes
        .iter()
        .enumerate()
        .filter_map(|(i, c)| (c.kind == ChangeKind::Added).then_some(i))
        .collect::<Vec<_>>();
    if limit != 0 && adds.len().saturating_mul(sources.len()) > limit.saturating_mul(limit) {
        return;
    }
    let mut best = BTreeMap::<usize, (u8, usize)>::new();
    for &a in &adds {
        let Some(n) = changes[a].new.as_ref() else {
            continue;
        };
        for (s, o) in sources.iter().enumerate() {
            if o.path == n.path {
                continue;
            }
            let score = similarity(&o.data, &n.data);
            if score >= threshold && best.get(&a).is_none_or(|(old, _)| score > *old) {
                best.insert(a, (score, s));
            }
        }
    }
    for (a, (score, s)) in best {
        let new = changes[a].new.clone();
        changes[a] = DiffChange {
            kind: ChangeKind::Copied,
            old: Some(sources[s].clone()),
            new,
            similarity: Some(score),
        };
    }
}
fn similarity(a: &[u8], b: &[u8]) -> u8 {
    if a == b {
        return 100;
    }
    let max = a.len().max(b.len());
    if max == 0 {
        return 100;
    }
    let prefix = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let suffix = a[prefix..]
        .iter()
        .rev()
        .zip(b[prefix..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    (((prefix + suffix) * 100) / max).min(100) as u8
}
fn file_type(mode: u32) -> u32 {
    mode & 0o170000
}
fn read_blob(repo: &Repository, oid: ObjectId) -> Result<Vec<u8>> {
    let o = repo.read_object(&oid)?;
    if o.kind != ObjectKind::Blob {
        return Err(Error::fatal("diff entry is not a blob"));
    }
    Ok(o.data)
}
fn peel_tree(repo: &Repository, mut oid: ObjectId) -> Result<ObjectId> {
    for _ in 0..64 {
        if let Some(commit) = repo.commit_graph_entry(&oid) {
            return Ok(commit.tree);
        }
        let o = repo.read_object(&oid)?;
        match o.kind {
            ObjectKind::Tree => return Ok(oid),
            ObjectKind::Commit => oid = Commit::parse(&o.data, repo.hash)?.tree,
            ObjectKind::Tag => oid = Tag::parse(&o.data, repo.hash)?.object,
            ObjectKind::Blob => return Err(Error::fatal("expected a tree")),
        }
    }
    Err(Error::fatal("tag chain too deep"))
}
fn flatten(
    repo: &Repository,
    oid: ObjectId,
    prefix: &mut Vec<u8>,
    out: &mut BTreeMap<Vec<u8>, DiffEntry>,
) -> Result<()> {
    let o = repo.read_object(&oid)?;
    let tree = Tree::parse(&o.data, repo.hash)?;
    for e in tree.entries {
        let len = prefix.len();
        if len > 0 {
            prefix.push(b'/')
        }
        prefix.extend_from_slice(&e.name);
        if e.mode & 0o170000 == 0o040000 {
            flatten(repo, e.oid, prefix, out)?
        } else {
            out.insert(
                prefix.clone(),
                DiffEntry {
                    path: prefix.clone(),
                    mode: e.mode,
                    oid: e.oid,
                    data: if e.mode & 0o170000 == 0o160000 {
                        format!("Subproject commit {}\n", e.oid).into_bytes()
                    } else {
                        read_blob(repo, e.oid)?
                    },
                },
            );
        }
        prefix.truncate(len)
    }
    Ok(())
}

pub fn filesystem_entry(
    path: &Path,
    label: Vec<u8>,
    hash: crate::hash::HashKind,
) -> Result<DiffEntry> {
    let m = fs::symlink_metadata(path)?;
    let (data, mode) = if m.file_type().is_symlink() {
        let target = fs::read_link(path)?;
        #[cfg(unix)]
        let bytes = {
            use std::os::unix::ffi::OsStrExt;
            target.as_os_str().as_bytes().to_vec()
        };
        #[cfg(not(unix))]
        let bytes = target.to_string_lossy().as_bytes().to_vec();
        (bytes, 0o120000)
    } else if m.is_file() {
        (
            fs::read(path)?,
            if executable(&m) { 0o100755 } else { 0o100644 },
        )
    } else {
        return Err(Error::fatal("not a regular file"));
    };
    let oid = GitObject {
        kind: ObjectKind::Blob,
        data: data.clone(),
    }
    .oid(hash);
    Ok(DiffEntry {
        path: label,
        mode,
        oid,
        data,
    })
}
#[cfg(unix)]
fn executable(m: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    m.permissions().mode() & 0o111 != 0
}
#[cfg(not(unix))]
fn executable(_: &fs::Metadata) -> bool {
    false
}
