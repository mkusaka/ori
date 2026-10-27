//! Revision and object-name resolution shared by plumbing and history commands.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap};

use crate::config::Config;
use crate::ident::parse_identity;
use crate::object::typed::Commit;
use crate::object::{GitObject, ObjectKind};
use crate::repo::Repository;
use crate::{Error, ObjectId, Result};

/// Read and parse a commit-ish object, peeling annotated tags when needed.
pub fn read_commit(repo: &Repository, oid: ObjectId) -> Result<Commit> {
    read_commit_with_id(repo, oid).map(|(_, commit)| commit)
}

fn read_commit_with_id(repo: &Repository, mut oid: ObjectId) -> Result<(ObjectId, Commit)> {
    for _ in 0..64 {
        let object = repo.read_object(&oid)?;
        match object.kind {
            ObjectKind::Commit => {
                let mut commit = Commit::parse(&object.data, repo.hash)?;
                if repo.shallow_commits().contains(&oid) {
                    commit.parents.clear();
                }
                return Ok((oid, commit));
            }
            ObjectKind::Tag => oid = tag_target(&object, repo.hash)?,
            kind => {
                return Err(Error::fatal(format!(
                    "expected commit, got {}",
                    kind.as_str()
                )));
            }
        }
    }
    Err(Error::fatal("tag chain too deep"))
}

/// Return up to `limit` commits in Git's date-priority walk order without
/// parsing message, author, or unused commit bodies.
pub fn date_ordered_commit_ids(
    repo: &Repository,
    starts: &[ObjectId],
    limit: usize,
    first_parent: bool,
) -> Result<Vec<ObjectId>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut infos = HashMap::new();
    let mut queue = BinaryHeap::new();
    let mut sequence = 0_u64;
    for start in starts {
        let oid = peel_to_kind(repo, *start, ObjectKind::Commit)?;
        let info = commit_walk_info(repo, oid)?;
        let timestamp = info.1;
        infos.insert(oid, info);
        queue.push((timestamp, Reverse(sequence), Reverse(oid)));
        sequence += 1;
    }
    let mut seen = BTreeSet::new();
    let mut ordered = Vec::with_capacity(limit);
    while ordered.len() < limit {
        let Some((_, _, Reverse(oid))) = queue.pop() else {
            break;
        };
        if !seen.insert(oid) {
            continue;
        }
        ordered.push(oid);
        if ordered.len() == limit {
            break;
        }
        let parents = infos
            .get(&oid)
            .map(|info| info.0.clone())
            .ok_or_else(|| Error::fatal("missing commit walk metadata"))?;
        let parents = if first_parent {
            parents.into_iter().take(1).collect::<Vec<_>>()
        } else {
            parents
        };
        for parent in parents {
            let info = if let Some(info) = infos.get(&parent) {
                info
            } else {
                infos
                    .entry(parent)
                    .or_insert(commit_walk_info(repo, parent)?)
            };
            queue.push((info.1, Reverse(sequence), Reverse(parent)));
            sequence += 1;
        }
    }
    Ok(ordered)
}

fn commit_walk_info(repo: &Repository, oid: ObjectId) -> Result<(Vec<ObjectId>, i64)> {
    if let Some(graph) = repo.commit_graph_entry(&oid) {
        return Ok((graph.parents.clone(), graph.committer_timestamp));
    }
    let object = repo.read_object(&oid)?;
    if object.kind != ObjectKind::Commit {
        return Err(Error::fatal("parent operation requires a commit"));
    }
    let mut parents = Vec::new();
    let mut timestamp = None;
    for line in object.data.split(|byte| *byte == b'\n') {
        if line.is_empty() {
            break;
        }
        if let Some(value) = line.strip_prefix(b"parent ") {
            let text =
                std::str::from_utf8(value).map_err(|_| Error::fatal("malformed commit object"))?;
            parents.push(ObjectId::from_hex(repo.hash, text)?);
        } else if let Some(value) = line.strip_prefix(b"committer ") {
            timestamp = Some(parse_identity(value)?.date.timestamp);
        }
    }
    if repo.shallow_commits().contains(&oid) {
        parents.clear();
    }
    Ok((
        parents,
        timestamp.ok_or_else(|| Error::fatal("malformed commit: missing committer"))?,
    ))
}

/// Return all commits reachable from `starts`, in no specified display order.
pub fn reachable_commit_ids(
    repo: &Repository,
    starts: &[ObjectId],
    first_parent: bool,
) -> Result<BTreeSet<ObjectId>> {
    let mut pending = starts.to_vec();
    let mut seen = BTreeSet::new();
    while let Some(oid) = pending.pop() {
        let oid = peel_to_kind(repo, oid, ObjectKind::Commit)?;
        if !seen.insert(oid) {
            continue;
        }
        if let Some(graph) = repo.commit_graph_entry(&oid) {
            debug_assert!(graph.generation > 0);
            if first_parent {
                pending.extend(graph.parents.first().copied());
            } else {
                pending.extend(graph.parents.iter().copied());
            }
        } else {
            let parents = commit_parents(repo, oid)?;
            if first_parent {
                pending.extend(parents.first().copied());
            } else {
                pending.extend(parents);
            }
        }
    }
    Ok(seen)
}

pub fn reachable_commits(
    repo: &Repository,
    starts: &[ObjectId],
    first_parent: bool,
) -> Result<BTreeMap<ObjectId, Commit>> {
    let mut pending = starts.to_vec();
    let mut commits = BTreeMap::new();
    while let Some(candidate) = pending.pop() {
        let (oid, commit) = read_commit_with_id(repo, candidate)?;
        if commits.contains_key(&oid) {
            continue;
        }
        if first_parent {
            pending.extend(commit.parents.first().copied());
        } else {
            pending.extend(commit.parents.iter().copied());
        }
        commits.insert(oid, commit);
    }
    Ok(commits)
}

/// Find all best common ancestors for the supplied commits.
pub fn merge_bases(repo: &Repository, tips: &[ObjectId]) -> Result<Vec<ObjectId>> {
    if tips.is_empty() {
        return Ok(Vec::new());
    }
    if tips.len() > 64 {
        return Err(Error::fatal("merge-base accepts at most 64 commits"));
    }
    let groups = tips.iter().map(|tip| vec![*tip]).collect::<Vec<_>>();
    let required = if groups.len() == 64 {
        u64::MAX
    } else {
        (1_u64 << groups.len()) - 1
    };
    let common = shared_ancestor_walk(repo, &groups, required)?;
    best_common_ancestors(repo, &common)
}

/// Find best common ancestors between the first tip and the union of the
/// histories reachable from all remaining tips, as used by non-octopus
/// multi-commit merge-base queries.
pub fn merge_base_virtual(repo: &Repository, tips: &[ObjectId]) -> Result<Vec<ObjectId>> {
    let Some(first) = tips.first() else {
        return Ok(Vec::new());
    };
    let groups = vec![vec![*first], tips.iter().skip(1).copied().collect()];
    let common = shared_ancestor_walk(repo, &groups, 0b11)?;
    best_common_ancestors(repo, &common)
}

fn shared_ancestor_walk(
    repo: &Repository,
    groups: &[Vec<ObjectId>],
    required: u64,
) -> Result<BTreeSet<ObjectId>> {
    let mut queue = BinaryHeap::new();
    let mut sequence = 0_u64;
    for (index, roots) in groups.iter().enumerate() {
        let bit = 1_u64 << index;
        for root in roots {
            let oid = peel_to_kind(repo, *root, ObjectKind::Commit)?;
            let generation = repo
                .commit_graph_entry(&oid)
                .map(|entry| entry.generation)
                .unwrap_or(0);
            queue.push((generation, Reverse(sequence), Reverse(oid), bit));
            sequence += 1;
        }
    }
    let mut seen = HashMap::<ObjectId, u64>::new();
    while let Some((_, _, Reverse(oid), mask)) = queue.pop() {
        let previous = seen.get(&oid).copied().unwrap_or(0);
        let added = mask & !previous;
        if added == 0 {
            continue;
        }
        let combined = previous | added;
        seen.insert(oid, combined);
        for parent in commit_parents(repo, oid)? {
            let generation = repo
                .commit_graph_entry(&parent)
                .map(|entry| entry.generation)
                .unwrap_or(0);
            queue.push((generation, Reverse(sequence), Reverse(parent), added));
            sequence += 1;
        }
    }
    let common = seen
        .into_iter()
        .filter_map(|(oid, mask)| (mask & required == required).then_some(oid))
        .collect();
    Ok(common)
}

fn best_common_ancestors(repo: &Repository, common: &BTreeSet<ObjectId>) -> Result<Vec<ObjectId>> {
    let mut dominated = BTreeSet::new();
    let mut expanded = BTreeSet::new();
    let mut pending = common.iter().copied().collect::<Vec<_>>();
    while let Some(descendant) = pending.pop() {
        if !expanded.insert(descendant) {
            continue;
        }
        for parent in commit_parents(repo, descendant)? {
            if common.contains(&parent) {
                dominated.insert(parent);
                pending.push(parent);
            }
        }
    }
    Ok(common.difference(&dominated).copied().collect())
}

pub fn resolve(repo: &Repository, expression: &str) -> Result<ObjectId> {
    if expression == "@" {
        return repo.resolve_ref("HEAD");
    }
    if let Some(pattern) = expression.strip_prefix(":/") {
        return find_message_match_any(repo, pattern);
    }
    if let Some(path) = expression.strip_prefix(':') {
        return resolve_index_path(repo, path, 0);
    }
    if let Some((revision, path)) = expression.split_once(':') {
        let base = if revision.is_empty() {
            "HEAD"
        } else {
            revision
        };
        let tree = resolve_treeish(repo, base)?;
        return resolve_tree_path(repo, tree, path);
    }

    let split = expression
        .char_indices()
        .find_map(|(index, ch)| {
            (ch == '^' || ch == '~' || (ch == '@' && expression[index..].starts_with("@{")))
                .then_some(index)
        })
        .unwrap_or(expression.len());
    let base = if split == 0 {
        "HEAD"
    } else {
        &expression[..split]
    };
    let mut oid = repo.resolve_ref(base)?;
    let mut reflog_ref = base.to_owned();
    let mut suffix = &expression[split..];
    while !suffix.is_empty() {
        if let Some(after) = suffix.strip_prefix("^{") {
            let end = after
                .find('}')
                .ok_or_else(|| Error::fatal("invalid revision syntax"))?;
            let requested = &after[..end];
            oid = if requested.is_empty() {
                peel_tag(repo, oid)?
            } else if let Some(pattern) = requested.strip_prefix('/') {
                find_message_match(repo, oid, pattern)?
            } else {
                let wanted = match requested {
                    "object" => None,
                    "commit" => Some(ObjectKind::Commit),
                    "tree" => Some(ObjectKind::Tree),
                    "blob" => Some(ObjectKind::Blob),
                    "tag" => Some(ObjectKind::Tag),
                    _ => return Err(Error::fatal(format!("unknown object type '{requested}'"))),
                };
                if let Some(wanted) = wanted {
                    peel_to_kind(repo, oid, wanted)?
                } else {
                    repo.read_object(&oid)?;
                    oid
                }
            };
            suffix = &after[end + 1..];
        } else if let Some(after) = suffix.strip_prefix('^') {
            if let Some(rest) = after.strip_prefix('@') {
                let _ = rest;
                return Err(Error::fatal("revision set syntax is not a single object"));
            }
            if after.starts_with('!') || after.starts_with('-') {
                return Err(Error::fatal("revision set syntax is not a single object"));
            }
            let (number, rest) = take_digits(after);
            let parent = if number.is_empty() {
                1
            } else {
                number
                    .parse::<usize>()
                    .map_err(|_| Error::fatal("invalid parent number"))?
            };
            if parent == 0 {
                oid = peel_to_kind(repo, oid, ObjectKind::Commit)?;
            } else {
                let commit = peel_to_kind(repo, oid, ObjectKind::Commit)?;
                let parents = commit_parents(repo, commit)?;
                oid = *parents
                    .get(parent - 1)
                    .ok_or_else(|| Error::fatal(format!("no such parent: {parent}")))?;
            }
            suffix = rest;
        } else if let Some(after) = suffix.strip_prefix('~') {
            let (number, rest) = take_digits(after);
            let mut count = if number.is_empty() {
                1
            } else {
                number
                    .parse::<usize>()
                    .map_err(|_| Error::fatal("invalid ancestor count"))?
            };
            oid = peel_to_kind(repo, oid, ObjectKind::Commit)?;
            while count > 0 {
                let parents = commit_parents(repo, oid)?;
                oid = *parents
                    .first()
                    .ok_or_else(|| Error::fatal("no such commit"))?;
                count -= 1;
            }
            suffix = rest;
        } else if let Some(after) = suffix.strip_prefix("@{") {
            let end = after
                .find('}')
                .ok_or_else(|| Error::fatal("invalid reflog syntax"))?;
            let spec = &after[..end];
            if let Some(previous) = spec.strip_prefix('-') {
                let count = previous
                    .parse::<usize>()
                    .map_err(|_| Error::fatal("invalid checkout history entry"))?;
                reflog_ref = previous_checkout(repo, count)?;
                oid = repo.resolve_ref(&reflog_ref)?;
            } else {
                oid = resolve_reflog(repo, &reflog_ref, spec)?;
            }
            suffix = &after[end + 1..];
        } else {
            return Err(Error::fatal("invalid revision syntax"));
        }
    }
    Ok(oid)
}

/// Resolve a revision to its commit object, peeling annotated tags as needed.
pub fn resolve_commit(repo: &Repository, expression: &str) -> Result<ObjectId> {
    peel_to_kind(repo, resolve(repo, expression)?, ObjectKind::Commit)
}

fn take_digits(input: &str) -> (&str, &str) {
    let end = input.bytes().take_while(u8::is_ascii_digit).count();
    (&input[..end], &input[end..])
}

fn resolve_treeish(repo: &Repository, name: &str) -> Result<ObjectId> {
    let oid = resolve(repo, name)?;
    peel_to_kind(repo, oid, ObjectKind::Tree)
}

fn peel_tag(repo: &Repository, mut oid: ObjectId) -> Result<ObjectId> {
    for _ in 0..64 {
        let object = repo.read_object(&oid)?;
        if object.kind != ObjectKind::Tag {
            return Ok(oid);
        }
        oid = tag_target(&object, repo.hash)?;
    }
    Err(Error::fatal("tag chain too deep"))
}

fn peel_to_kind(repo: &Repository, mut oid: ObjectId, wanted: ObjectKind) -> Result<ObjectId> {
    for _ in 0..64 {
        if wanted == ObjectKind::Commit && repo.commit_graph_entry(&oid).is_some() {
            return Ok(oid);
        }
        let object = repo.read_object(&oid)?;
        if object.kind == wanted {
            return Ok(oid);
        }
        if object.kind != ObjectKind::Tag {
            if wanted == ObjectKind::Tree && object.kind == ObjectKind::Commit {
                return commit_tree(repo, &object);
            }
            return Err(Error::fatal(format!(
                "expected {}, got {}",
                wanted.as_str(),
                object.kind.as_str()
            )));
        }
        oid = tag_target(&object, repo.hash)?;
    }
    Err(Error::fatal("tag chain too deep"))
}

fn tag_target(object: &GitObject, hash: crate::hash::HashKind) -> Result<ObjectId> {
    let line = object
        .data
        .split(|byte| *byte == b'\n')
        .find(|line| line.starts_with(b"object "))
        .ok_or_else(|| Error::fatal("malformed tag object"))?;
    let text = std::str::from_utf8(&line[7..]).map_err(|_| Error::fatal("malformed tag object"))?;
    ObjectId::from_hex(hash, text)
}

fn commit_tree(repo: &Repository, object: &GitObject) -> Result<ObjectId> {
    let line = object
        .data
        .split(|byte| *byte == b'\n')
        .find(|line| line.starts_with(b"tree "))
        .ok_or_else(|| Error::fatal("malformed commit object"))?;
    let text =
        std::str::from_utf8(&line[5..]).map_err(|_| Error::fatal("malformed commit object"))?;
    ObjectId::from_hex(repo.hash, text)
}

/// Return a commit's parent IDs, using commit-graph metadata when available.
pub fn commit_parents(repo: &Repository, oid: ObjectId) -> Result<Vec<ObjectId>> {
    if let Some(graph) = repo.commit_graph_entry(&oid) {
        return Ok(graph.parents.clone());
    }
    if repo.shallow_commits().contains(&oid) {
        return Ok(Vec::new());
    }
    let object = repo.read_object(&oid)?;
    if object.kind != ObjectKind::Commit {
        return Err(Error::fatal("parent operation requires a commit"));
    }
    let mut parents = Vec::new();
    for line in object.data.split(|byte| *byte == b'\n') {
        if line.is_empty() {
            break;
        }
        if let Some(value) = line.strip_prefix(b"parent ") {
            let text =
                std::str::from_utf8(value).map_err(|_| Error::fatal("malformed commit object"))?;
            parents.push(ObjectId::from_hex(repo.hash, text)?);
        }
    }
    Ok(parents)
}

fn parse_tree_entries(
    object: &GitObject,
    hash: crate::hash::HashKind,
) -> Result<Vec<(Vec<u8>, ObjectId)>> {
    if object.kind != ObjectKind::Tree {
        return Err(Error::fatal("not a tree object"));
    }
    let mut entries = Vec::new();
    let mut position = 0;
    while position < object.data.len() {
        let space = object.data[position..]
            .iter()
            .position(|byte| *byte == b' ')
            .map(|offset| position + offset)
            .ok_or_else(|| Error::fatal("malformed tree object"))?;
        let nul_start = space + 1;
        let nul = object.data[nul_start..]
            .iter()
            .position(|byte| *byte == 0)
            .map(|offset| nul_start + offset)
            .ok_or_else(|| Error::fatal("malformed tree object"))?;
        let oid_start = nul + 1;
        let oid_end = oid_start
            .checked_add(hash.size())
            .ok_or_else(|| Error::fatal("malformed tree object"))?;
        let oid = ObjectId::from_bytes(
            hash,
            object
                .data
                .get(oid_start..oid_end)
                .ok_or_else(|| Error::fatal("malformed tree object"))?,
        )?;
        entries.push((object.data[nul_start..nul].to_vec(), oid));
        position = oid_end;
    }
    Ok(entries)
}

fn resolve_tree_path(repo: &Repository, mut tree: ObjectId, path: &str) -> Result<ObjectId> {
    let path = path.trim_start_matches("./");
    let mut components = path
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".");
    let mut component = components
        .next()
        .ok_or_else(|| Error::fatal("path is empty"))?;
    loop {
        let object = repo.read_object(&tree)?;
        let entries = parse_tree_entries(&object, repo.hash)?;
        let (_, found) = entries
            .into_iter()
            .find(|(name, _)| name == component.as_bytes())
            .ok_or_else(|| Error::fatal(format!("path '{path}' does not exist in revision")))?;
        match components.next() {
            Some(next) => {
                tree = found;
                component = next;
            }
            None => return Ok(found),
        }
    }
}

fn resolve_index_path(repo: &Repository, path: &str, default_stage: u8) -> Result<ObjectId> {
    let (stage, path) = match path.split_once(':') {
        Some((stage, path)) if stage.len() == 1 && stage.as_bytes()[0].is_ascii_digit() => {
            (stage.parse::<u8>().unwrap_or(default_stage), path)
        }
        _ => (default_stage, path),
    };
    repo.read_index()?
        .find(path.as_bytes(), stage)
        .map(|entry| entry.oid)
        .ok_or_else(|| Error::fatal(format!("path '{path}' does not exist in the index")))
}

fn find_message_match(repo: &Repository, start: ObjectId, pattern: &str) -> Result<ObjectId> {
    find_message_match_from(
        repo,
        vec![peel_to_kind(repo, start, ObjectKind::Commit)?],
        pattern,
    )
}

fn find_message_match_any(repo: &Repository, pattern: &str) -> Result<ObjectId> {
    let mut starts = Vec::new();
    for (_, oid) in repo.enumerate_refs()? {
        if let Ok(oid) = peel_to_kind(repo, oid, ObjectKind::Commit) {
            starts.push(oid);
        }
    }
    if let Ok(head) = repo.resolve_ref("HEAD")
        && let Ok(head) = peel_to_kind(repo, head, ObjectKind::Commit)
    {
        starts.push(head);
    }
    find_message_match_from(repo, starts, pattern)
}

fn find_message_match_from(
    repo: &Repository,
    starts: Vec<ObjectId>,
    pattern: &str,
) -> Result<ObjectId> {
    let mut todo = starts;
    let mut seen = std::collections::BTreeSet::new();
    while let Some(oid) = todo.pop() {
        if !seen.insert(oid) {
            continue;
        }
        let object = repo.read_object(&oid)?;
        let message = object
            .data
            .windows(2)
            .position(|bytes| bytes == b"\n\n")
            .map(|offset| &object.data[offset + 2..])
            .unwrap_or_default();
        if String::from_utf8_lossy(message).contains(pattern) {
            return Ok(oid);
        }
        let mut parents = commit_parents(repo, oid)?;
        parents.reverse();
        todo.extend(parents);
    }
    Err(Error::fatal(format!(
        "no commit message matches '{pattern}'"
    )))
}

fn resolve_reflog(repo: &Repository, base: &str, spec: &str) -> Result<ObjectId> {
    let folded = spec.to_ascii_lowercase();
    if folded == "u" || folded == "upstream" || folded == "push" {
        return resolve_upstream(repo, base, folded == "push");
    }
    let path = reflog_path(repo, base)?;
    let contents = std::fs::read_to_string(&path)
        .map_err(|_| Error::fatal(format!("no reflog for '{base}'")))?;
    let entries: Vec<&str> = contents.lines().collect();
    if entries.is_empty() {
        return Err(Error::fatal(format!("no reflog for '{base}'")));
    }
    if let Ok(index) = spec.parse::<usize>() {
        if index == 0 {
            return reflog_new_oid(repo, entries[entries.len() - 1]);
        }
        if index == 1 && entries.len() == 1 {
            let old = entries[0]
                .split_whitespace()
                .next()
                .ok_or_else(|| Error::fatal("malformed reflog"))?;
            return ObjectId::from_hex(repo.hash, old);
        }
        let row = entries
            .len()
            .checked_sub(index + 1)
            .ok_or_else(|| Error::fatal(format!("reflog entry '{index}' not found")))?;
        return reflog_new_oid(repo, entries[row]);
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0);
    let requested = crate::date::approxidate(spec, now)?.timestamp;
    for row in entries.iter().rev() {
        let fields: Vec<&str> = row.split_whitespace().collect();
        if let Some(timestamp) = fields
            .get(fields.len().saturating_sub(2))
            .and_then(|value| value.parse::<i64>().ok())
            && timestamp <= requested
        {
            return reflog_new_oid(repo, row);
        }
    }
    Err(Error::fatal(format!("no reflog entry for '{spec}'")))
}

fn reflog_path(repo: &Repository, base: &str) -> Result<std::path::PathBuf> {
    let reference = if base.is_empty() || base == "@" {
        let head = std::fs::read_to_string(repo.git_dir.join("HEAD"))
            .map_err(|error| Error::fatal(error.to_string()))?;
        head.trim()
            .strip_prefix("ref: ")
            .unwrap_or("HEAD")
            .to_owned()
    } else if base == "HEAD" {
        "HEAD".to_owned()
    } else if base.starts_with("refs/") {
        base.to_owned()
    } else {
        format!("refs/heads/{base}")
    };
    let root = if reference == "HEAD" {
        &repo.git_dir
    } else {
        &repo.common_dir
    };
    Ok(root.join("logs").join(reference))
}

fn reflog_new_oid(repo: &Repository, line: &str) -> Result<ObjectId> {
    let new = line
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| Error::fatal("malformed reflog"))?;
    ObjectId::from_hex(repo.hash, new)
}

pub fn previous_checkout(repo: &Repository, count: usize) -> Result<String> {
    if count == 0 {
        let head = std::fs::read_to_string(repo.git_dir.join("HEAD"))
            .map_err(|error| Error::fatal(error.to_string()))?;
        return Ok(head
            .trim()
            .strip_prefix("ref: ")
            .unwrap_or("HEAD")
            .to_owned());
    }
    let log = std::fs::read_to_string(repo.git_dir.join("logs/HEAD"))
        .map_err(|_| Error::fatal("no checkout history"))?;
    let mut found = 0;
    for line in log.lines().rev() {
        let Some((_, message)) = line.split_once('\t') else {
            continue;
        };
        let Some(rest) = message.strip_prefix("checkout: moving from ") else {
            continue;
        };
        let Some((branch, _)) = rest.split_once(" to ") else {
            continue;
        };
        found += 1;
        if found == count {
            return Ok(branch.to_owned());
        }
    }
    Err(Error::fatal(format!(
        "checkout history entry '{count}' not found"
    )))
}

fn resolve_upstream(repo: &Repository, base: &str, push: bool) -> Result<ObjectId> {
    let branch = if base.is_empty() || base == "HEAD" || base == "@" {
        let head = std::fs::read_to_string(repo.git_dir.join("HEAD"))
            .map_err(|error| Error::fatal(error.to_string()))?;
        head.trim()
            .strip_prefix("ref: refs/heads/")
            .ok_or_else(|| Error::fatal("HEAD is not a branch"))?
            .to_owned()
    } else {
        base.strip_prefix("refs/heads/").unwrap_or(base).to_owned()
    };
    let config = Config::read_all(Some(repo))?;
    let merge = config
        .value(&format!("branch.{branch}.merge"))
        .ok_or_else(|| Error::fatal(format!("branch '{branch}' has no upstream information")))?;
    let remote = if push {
        config
            .value("remote.pushDefault")
            .or_else(|| config.value(&format!("branch.{branch}.pushRemote")))
            .or_else(|| config.value(&format!("branch.{branch}.remote")))
    } else {
        config.value(&format!("branch.{branch}.remote"))
    }
    .ok_or_else(|| Error::fatal(format!("branch '{branch}' has no remote")))?;
    let reference = if remote == "." {
        merge.to_owned()
    } else if push {
        let push_default = config.value("push.default").unwrap_or("simple");
        let target = if push_default == "current" {
            format!("refs/heads/{branch}")
        } else {
            merge.to_owned()
        };
        format!(
            "refs/remotes/{remote}/{}",
            target.strip_prefix("refs/heads/").unwrap_or(&target)
        )
    } else {
        format!(
            "refs/remotes/{remote}/{}",
            merge.strip_prefix("refs/heads/").unwrap_or(merge)
        )
    };
    repo.resolve_ref(&reference)
}

#[cfg(test)]
mod tests {
    #[test]
    fn suffix_digit_parser_stops_before_non_digits() {
        assert_eq!(super::take_digits("12^"), ("12", "^"));
        assert_eq!(super::take_digits("^"), ("", "^"));
    }
}
