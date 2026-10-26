//! Path-limited blame traversal built on the repository revision and blob-diff
//! engines. Contents and edit maps are cached by object id so unchanged history
//! never requires materializing whole trees or re-diffing a blob pair.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque, hash_map::Entry};

use crate::diff::{self, DiffOptions, EditRange, Whitespace};
use crate::object::ObjectKind;
use crate::repo::Repository;
use crate::{Error, ObjectId, Result};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineOrigin {
    pub commit: ObjectId,
    /// Zero-based line number in the originating blob.
    pub line: usize,
    pub path: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlameResult {
    pub path: Vec<u8>,
    pub content: Vec<u8>,
    pub lines: Vec<LineOrigin>,
    /// For each blamed commit and path, the first parent that still had the
    /// file (possibly under another name) and that name.
    pub previous: HashMap<(ObjectId, Vec<u8>), (ObjectId, Vec<u8>)>,
}

#[derive(Clone, Debug)]
struct Claim {
    result_line: usize,
    source_line: usize,
    path: Vec<u8>,
}

#[derive(Clone, Debug)]
struct CommitInfo {
    tree: ObjectId,
    parents: Vec<ObjectId>,
    committer_timestamp: i64,
    bloom: Option<crate::commit_graph::BloomFilter>,
}

type PathEntryCache = HashMap<(ObjectId, Vec<u8>), Option<(u32, ObjectId)>>;
type FrontierKey = (ObjectId, ObjectId, Vec<u8>, ObjectId, bool);
type FrontierCache = HashMap<FrontierKey, Vec<(ObjectId, Vec<u8>)>>;

struct FrontierContext<'a> {
    repo: &'a Repository,
    commits: &'a BTreeMap<ObjectId, CommitInfo>,
    path_entries: &'a mut PathEntryCache,
    cache: &'a mut FrontierCache,
    child_tree: ObjectId,
    find_copies: bool,
}

#[derive(Clone, Copy, Debug)]
struct EqualRange {
    old_start: usize,
    new_start: usize,
    new_end: usize,
}

#[derive(Clone, Debug)]
struct LineMap {
    equal: Vec<EqualRange>,
    moved: HashMap<usize, usize>,
}

impl LineMap {
    fn new(old: &[u8], new: &[u8], edits: &[EditRange], find_moves: bool) -> Self {
        let mut equal = Vec::with_capacity(edits.len() + 1);
        let (mut old_cursor, mut new_cursor) = (0, 0);
        for edit in edits {
            if old_cursor < edit.old_start && new_cursor < edit.new_start {
                equal.push(EqualRange {
                    old_start: old_cursor,
                    new_start: new_cursor,
                    new_end: edit.new_start,
                });
            }
            old_cursor = edit.old_end;
            new_cursor = edit.new_end;
        }
        let old_line_count = line_count(old);
        let new_line_count = line_count(new);
        if old_cursor < old_line_count && new_cursor < new_line_count {
            equal.push(EqualRange {
                old_start: old_cursor,
                new_start: new_cursor,
                new_end: new_line_count,
            });
        }
        let mut line_map = Self {
            equal,
            moved: HashMap::new(),
        };
        if find_moves {
            let old_lines = line_slices(old);
            let new_lines = line_slices(new);
            let matched_old = (0..new_lines.len())
                .filter_map(|line| line_map.equal_old_line(line))
                .collect::<HashSet<_>>();
            let matched_new = (0..new_lines.len())
                .filter(|line| line_map.equal_old_line(*line).is_some())
                .collect::<HashSet<_>>();
            let mut candidates = HashMap::<&[u8], VecDeque<usize>>::new();
            for (line_no, line) in old_lines.iter().enumerate() {
                if !matched_old.contains(&line_no) {
                    candidates.entry(*line).or_default().push_back(line_no);
                }
            }
            let mut moved = Vec::new();
            let mut score = 0;
            for (line_no, line) in new_lines.iter().enumerate() {
                if matched_new.contains(&line_no) {
                    continue;
                }
                if let Some(old_line) = candidates.get_mut(*line).and_then(VecDeque::pop_front) {
                    score += moved_line_score(line);
                    moved.push((line_no, old_line));
                }
            }
            if score >= 20 {
                line_map.moved.extend(moved);
            }
        }
        line_map
    }

    fn equal_old_line(&self, new_line: usize) -> Option<usize> {
        let index = self
            .equal
            .partition_point(|range| range.new_end <= new_line);
        let range = self.equal.get(index)?;
        if new_line < range.new_start || new_line >= range.new_end {
            return None;
        }
        Some(range.old_start + new_line - range.new_start)
    }

    fn old_line(&self, new_line: usize) -> Option<usize> {
        self.moved
            .get(&new_line)
            .copied()
            .or_else(|| self.equal_old_line(new_line))
    }
}

/// Attribute the lines in `path` at `tip` to the commits that last changed
/// them. History is walked once across all parents, but blob diffs are computed
/// only where that path's blob changes.
pub fn blame(
    repo: &Repository,
    tip: ObjectId,
    path: &[u8],
    ignore_whitespace: bool,
    indent_heuristic: bool,
    find_moves: bool,
    find_copies: bool,
) -> Result<BlameResult> {
    let path = path.strip_prefix(b"./").unwrap_or(path).to_vec();
    let commits = reachable_nodes(repo, tip, commit_graph_usable(repo))?;
    let order = descendants_first(&commits);
    let mut path_entries = PathEntryCache::new();
    let mut blob_contents = HashMap::new();
    let mut line_maps = HashMap::<(ObjectId, ObjectId), Option<LineMap>>::new();
    let mut frontiers = FrontierCache::new();

    let tip_commit = commits
        .get(&tip)
        .ok_or_else(|| Error::fatal("missing blame tip commit"))?;
    let (_, tip_blob) = required_blob_entry(repo, tip_commit, &path, &mut path_entries)?;
    let content = read_blob(repo, tip_blob, &mut blob_contents)?;
    let line_total = line_count(&content);
    let mut lines = (0..line_total)
        .map(|line| LineOrigin {
            commit: tip,
            line,
            path: path.clone(),
        })
        .collect::<Vec<_>>();
    let mut previous = HashMap::new();
    let mut pending = HashMap::<ObjectId, Vec<Claim>>::new();
    pending.insert(
        tip,
        (0..line_total)
            .map(|line| Claim {
                result_line: line,
                source_line: line,
                path: path.clone(),
            })
            .collect(),
    );

    let diff_options = DiffOptions {
        context: 0,
        indent_heuristic,
        whitespace: if ignore_whitespace {
            Whitespace::IgnoreAll
        } else {
            Whitespace::Exact
        },
        ..DiffOptions::default()
    };
    for oid in order {
        let Some(claims) = pending.remove(&oid) else {
            continue;
        };
        if claims.is_empty() {
            continue;
        }
        let commit = &commits[&oid];
        let mut by_path = BTreeMap::<Vec<u8>, Vec<Claim>>::new();
        for claim in claims {
            by_path.entry(claim.path.clone()).or_default().push(claim);
        }
        for (current_path, claims) in by_path {
            let Some((_, current_blob)) =
                path_entry(repo, commit, &current_path, &mut path_entries)?
            else {
                continue;
            };
            let mut plans = Vec::<(usize, usize, ObjectId, Vec<u8>, Vec<Option<usize>>)>::new();
            for (parent_index, parent) in commit.parents.iter().enumerate() {
                let candidates = FrontierContext {
                    repo,
                    commits: &commits,
                    path_entries: &mut path_entries,
                    cache: &mut frontiers,
                    child_tree: commit.tree,
                    find_copies,
                }
                .find(*parent, current_blob, &current_path)?;
                if let Some((_, parent_path)) = candidates.first() {
                    previous
                        .entry((oid, current_path.clone()))
                        .or_insert_with(|| (*parent, parent_path.clone()));
                }
                for (candidate, parent_path) in candidates {
                    let parent_commit = &commits[&candidate];
                    let Some((_, parent_blob)) =
                        path_entry(repo, parent_commit, &parent_path, &mut path_entries)?
                    else {
                        continue;
                    };
                    let mapping = if parent_blob == current_blob {
                        None
                    } else {
                        let key = (parent_blob, current_blob);
                        if let Entry::Vacant(entry) = line_maps.entry(key) {
                            let old = read_blob(repo, parent_blob, &mut blob_contents)?;
                            let new = read_blob(repo, current_blob, &mut blob_contents)?;
                            let edits = diff::edit_ranges(&old, &new, &diff_options);
                            let map =
                                edits.map(|edits| LineMap::new(&old, &new, &edits, find_moves));
                            entry.insert(map);
                        }
                        line_maps.get(&key).and_then(Option::as_ref)
                    };
                    let mapped = claims
                        .iter()
                        .map(|claim| {
                            if parent_blob == current_blob {
                                Some(claim.source_line)
                            } else {
                                mapping.and_then(|map| map.old_line(claim.source_line))
                            }
                        })
                        .collect::<Vec<_>>();
                    let score = if parent_blob == current_blob {
                        usize::MAX
                    } else {
                        mapped.iter().filter(|line| line.is_some()).count()
                    };
                    if score > 0 {
                        plans.push((score, parent_index, candidate, parent_path, mapped));
                    }
                }
            }
            if let Some(same) = plans.iter().position(|plan| plan.0 == usize::MAX) {
                plans = vec![plans.swap_remove(same)];
            }
            let mut remaining = claims.into_iter().enumerate().collect::<Vec<_>>();
            for (_, _, candidate, parent_path, mapped) in plans {
                if remaining.is_empty() {
                    break;
                }
                let mut next = Vec::with_capacity(remaining.len());
                for (claim_index, claim) in remaining {
                    if let Some(parent_line) = mapped[claim_index] {
                        lines[claim.result_line] = LineOrigin {
                            commit: candidate,
                            line: parent_line,
                            path: parent_path.clone(),
                        };
                        pending.entry(candidate).or_default().push(Claim {
                            result_line: claim.result_line,
                            source_line: parent_line,
                            path: parent_path.clone(),
                        });
                    } else {
                        next.push((claim_index, claim));
                    }
                }
                remaining = next;
            }
        }
        if pending.is_empty() {
            break;
        }
    }

    Ok(BlameResult {
        path,
        content,
        lines,
        previous,
    })
}

fn path_entry(
    repo: &Repository,
    commit: &CommitInfo,
    path: &[u8],
    cache: &mut PathEntryCache,
) -> Result<Option<(u32, ObjectId)>> {
    let key = (commit.tree, path.to_vec());
    if let Some(entry) = cache.get(&key) {
        return Ok(*entry);
    }
    let entry = crate::tree_diff::path_entry(repo, commit.tree, path)?;
    cache.insert(key, entry);
    Ok(entry)
}

fn required_blob_entry(
    repo: &Repository,
    commit: &CommitInfo,
    path: &[u8],
    cache: &mut PathEntryCache,
) -> Result<(u32, ObjectId)> {
    path_entry(repo, commit, path, cache)?.ok_or_else(|| {
        Error::fatal(format!(
            "cannot stat '{}': No such file or directory",
            String::from_utf8_lossy(path)
        ))
    })
}

fn read_blob(
    repo: &Repository,
    oid: ObjectId,
    cache: &mut HashMap<ObjectId, Vec<u8>>,
) -> Result<Vec<u8>> {
    if let Some(data) = cache.get(&oid) {
        return Ok(data.clone());
    }
    let object = repo.read_object(&oid)?;
    if object.kind != ObjectKind::Blob {
        return Err(Error::fatal("blame entry is not a blob"));
    }
    cache.insert(oid, object.data.clone());
    Ok(object.data)
}

fn line_slices(bytes: &[u8]) -> Vec<&[u8]> {
    if bytes.is_empty() {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let mut start = 0;
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'\n' {
            lines.push(&bytes[start..index]);
            start = index + 1;
        }
    }
    if start < bytes.len() {
        lines.push(&bytes[start..]);
    }
    lines
}

fn moved_line_score(line: &[u8]) -> usize {
    line.iter()
        .filter(|byte| byte.is_ascii_alphanumeric())
        .count()
}

fn line_count(bytes: &[u8]) -> usize {
    if bytes.is_empty() {
        return 0;
    }
    bytes.iter().filter(|byte| **byte == b'\n').count() + usize::from(bytes.last() != Some(&b'\n'))
}

impl FrontierContext<'_> {
    fn find(
        &mut self,
        start: ObjectId,
        content: ObjectId,
        path: &[u8],
    ) -> Result<Vec<(ObjectId, Vec<u8>)>> {
        let repo = self.repo;
        let commits = self.commits;
        let child_tree = self.child_tree;
        let find_copies = self.find_copies;
        let path_entries = &mut *self.path_entries;
        let cache = &mut *self.cache;
        let key = (start, content, path.to_vec(), child_tree, find_copies);
        if let Some(result) = cache.get(&key) {
            return Ok(result.clone());
        }
        let mut current = start;
        let current_path = path.to_vec();
        let mut known_target = false;
        let mut visited = Vec::new();
        let result = loop {
            let current_key = (
                current,
                content,
                current_path.clone(),
                child_tree,
                find_copies,
            );
            if let Some(cached) = cache.get(&current_key) {
                break cached.clone();
            }
            visited.push(current_key);
            let commit = &commits[&current];
            if !known_target {
                match path_entry(repo, commit, &current_path, path_entries)? {
                    Some((_, blob)) if blob == content => {}
                    Some(_) => break vec![(current, current_path.clone())],
                    None => {
                        break rename_source(repo, commit.tree, child_tree, content, find_copies)?
                            .map(|old_path| vec![(current, old_path)])
                            .unwrap_or_default();
                    }
                }
                known_target = true;
            }
            if commit.parents.len() != 1 {
                break vec![(current, current_path.clone())];
            }
            let parent = commit.parents[0];
            if commit
                .bloom
                .as_ref()
                .is_some_and(|filter| !filter.might_contain(&current_path))
            {
                current = parent;
                continue;
            }
            match path_entry(repo, &commits[&parent], &current_path, path_entries)? {
                Some((_, blob)) if blob == content => {
                    current = parent;
                    known_target = true;
                }
                Some(_) => break vec![(current, current_path.clone())],
                None => {
                    let parent_tree = commits[&parent].tree;
                    break match rename_source(repo, parent_tree, child_tree, content, find_copies)?
                    {
                        Some(old_path) => vec![(parent, old_path)],
                        None => vec![(current, current_path.clone())],
                    };
                }
            }
        };
        for visited_key in visited {
            cache.insert(visited_key, result.clone());
        }
        Ok(result)
    }
}

fn reachable_nodes(
    repo: &Repository,
    tip: ObjectId,
    use_graph: bool,
) -> Result<BTreeMap<ObjectId, CommitInfo>> {
    let mut pending = vec![tip];
    let mut commits = BTreeMap::new();
    while let Some(oid) = pending.pop() {
        if commits.contains_key(&oid) {
            continue;
        }
        let info = if let Some(commit) = use_graph.then(|| repo.commit_graph_entry(&oid)).flatten()
        {
            CommitInfo {
                tree: commit.tree,
                parents: commit.parents.clone(),
                committer_timestamp: commit.committer_timestamp,
                bloom: commit.bloom.clone(),
            }
        } else {
            let commit = crate::revision::read_commit(repo, oid)?;
            CommitInfo {
                tree: commit.tree,
                parents: commit.parents,
                committer_timestamp: commit.committer.date.timestamp,
                bloom: None,
            }
        };
        pending.extend(info.parents.iter().copied());
        commits.insert(oid, info);
    }
    Ok(commits)
}

fn descendants_first(commits: &BTreeMap<ObjectId, CommitInfo>) -> Vec<ObjectId> {
    let mut child_count = commits
        .keys()
        .copied()
        .map(|oid| (oid, 0usize))
        .collect::<HashMap<_, _>>();
    for commit in commits.values() {
        for parent in &commit.parents {
            if let Some(count) = child_count.get_mut(parent) {
                *count += 1;
            }
        }
    }
    let mut ready = child_count
        .iter()
        .filter_map(|(oid, count)| {
            (*count == 0).then_some((std::cmp::Reverse(commits[oid].committer_timestamp), *oid))
        })
        .collect::<BTreeSet<_>>();
    let mut order = Vec::with_capacity(commits.len());
    while let Some((_, oid)) = ready.pop_first() {
        order.push(oid);
        for parent in &commits[&oid].parents {
            if let Some(count) = child_count.get_mut(parent) {
                *count -= 1;
                if *count == 0 {
                    ready.insert((
                        std::cmp::Reverse(commits[parent].committer_timestamp),
                        *parent,
                    ));
                }
            }
        }
    }
    order
}

/// Where `content` lived in `parent_tree` when its path is missing there: an
/// identical blob that is gone from `child_tree` (or any, when copies are
/// followed), else the most similar file deleted on the way to `child_tree`.
fn rename_source(
    repo: &Repository,
    parent_tree: ObjectId,
    child_tree: ObjectId,
    content: ObjectId,
    find_copies: bool,
) -> Result<Option<Vec<u8>>> {
    if let Some(old_path) = crate::tree_diff::find_blob_path(repo, parent_tree, content)? {
        let source_remains = crate::tree_diff::path_entry(repo, child_tree, &old_path)?.is_some();
        if !source_remains || find_copies {
            return Ok(Some(old_path));
        }
    }
    let data = repo.read_object(&content)?.data;
    crate::tree_diff::similar_deleted_path(repo, parent_tree, child_tree, &data)
}

/// Whether commit-graph data (parents and changed-path filters) describes the
/// history Git itself would walk: not when disabled, shallow or grafted.
fn commit_graph_usable(repo: &Repository) -> bool {
    let disabled = crate::config::Config::read_all(Some(repo)).is_ok_and(|config| {
        config
            .value("core.commitgraph")
            .is_some_and(|value| !crate::config::is_true(value))
    });
    !disabled
        && !repo.common_dir.join("shallow").is_file()
        && !repo.common_dir.join("info/grafts").is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moved_line_map_recovers_unmatched_exact_lines() {
        let old = concat!(
            "header stable\n",
            "moved block alpha has enough alphanumeric characters\n",
            "moved block beta has enough alphanumeric characters\n",
            "moved block gamma has enough alphanumeric characters\n",
            "middle stable\n",
            "tail stable\n",
        );
        let new = concat!(
            "header stable\n",
            "middle stable\n",
            "tail stable\n",
            "moved block alpha has enough alphanumeric characters\n",
            "moved block beta has enough alphanumeric characters\n",
            "moved block gamma has enough alphanumeric characters\n",
        );
        let options = DiffOptions::default();
        let edits = diff::edit_ranges(old.as_bytes(), new.as_bytes(), &options).unwrap();
        let map = LineMap::new(old.as_bytes(), new.as_bytes(), &edits, true);
        assert_eq!(map.old_line(1), Some(4), "edits: {edits:?}, map: {map:?}");
        assert_eq!(map.old_line(2), Some(5), "edits: {edits:?}, map: {map:?}");
    }
}
