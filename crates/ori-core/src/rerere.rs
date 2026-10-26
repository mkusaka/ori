//! Reuse recorded conflict resolutions.
//!
//! This implements the conflict-cache lifecycle used by merge and sequencer
//! operations without invoking an external Git process.

use std::collections::BTreeMap;
use std::fs;

use crate::config::{Config, is_true, write_lockfile};
use crate::hash::hex_encode;
use crate::index::IndexEntry;
use crate::object::{GitObject, ObjectKind};
use crate::repo::Repository;
use crate::worktree::{require_worktree, worktree_path};
use crate::{Error, Result};

const CACHE_DIR: &str = "rr-cache";
const MERGE_RR: &str = "MERGE_RR";

pub fn enabled(repo: &Repository) -> Result<bool> {
    let config = Config::read_all(Some(repo))?;
    Ok(
        config.value("rerere.enabled").is_some_and(is_true)
            || repo.git_dir.join(CACHE_DIR).is_dir(),
    )
}

/// Record preimages for currently unmerged files, or replay saved postimages.
/// Returns paths for which a new preimage was recorded.
pub fn handle_conflicts(repo: &Repository, autoupdate: bool) -> Result<Vec<Vec<u8>>> {
    if !enabled(repo)? {
        return Ok(Vec::new());
    }
    let root = require_worktree(repo)?;
    let mut index = repo.read_index()?;
    let mut paths = BTreeMap::<Vec<u8>, Vec<IndexEntry>>::new();
    for entry in index.entries.iter().filter(|entry| entry.stage() != 0) {
        paths
            .entry(entry.path.clone())
            .or_default()
            .push(entry.clone());
    }

    let mut recorded = Vec::new();
    let mut merge_rr = Vec::new();
    let mut changed_index = false;
    for (path, entries) in paths {
        let full = worktree_path(root, &path);
        let Ok(contents) = fs::read(&full) else {
            continue;
        };
        let Some(preimage) = normalize_conflicts(&contents) else {
            continue;
        };
        let key = hex_encode(&repo.hash.digest(&preimage));
        let record = repo.git_dir.join(CACHE_DIR).join(&key);
        fs::create_dir_all(&record)?;
        let preimage_path = record.join("preimage");
        let postimage_path = record.join("postimage");
        if postimage_path.is_file() {
            let resolution = fs::read(&postimage_path)?;
            write_lockfile(&full, &resolution)?;
            if autoupdate {
                let oid = repo.write_object(&GitObject {
                    kind: ObjectKind::Blob,
                    data: resolution.clone(),
                })?;
                let mut entry = entries
                    .iter()
                    .find(|entry| entry.stage() == 2)
                    .or_else(|| entries.iter().find(|entry| entry.stage() == 3))
                    .cloned()
                    .ok_or_else(|| Error::fatal("rerere conflict has no side entry"))?;
                for stage in 1..=3 {
                    index.remove(&path, stage);
                }
                entry.flags.stage = 0;
                entry.oid = oid;
                entry.size = resolution.len().min(u32::MAX as usize) as u32;
                index.insert(entry)?;
                changed_index = true;
            } else {
                merge_rr.extend_from_slice(key.as_bytes());
                merge_rr.push(b'\t');
                merge_rr.extend_from_slice(&path);
                merge_rr.push(0);
            }
        } else {
            if !preimage_path.exists() {
                write_lockfile(&preimage_path, &preimage)?;
                recorded.push(path.clone());
            }
            merge_rr.extend_from_slice(key.as_bytes());
            merge_rr.push(b'\t');
            merge_rr.extend_from_slice(&path);
            merge_rr.push(0);
        }
    }
    if changed_index {
        repo.write_index(&index)?;
    }
    if merge_rr.is_empty() {
        remove_if_exists(&repo.git_dir.join(MERGE_RR))?;
    } else {
        write_lockfile(&repo.git_dir.join(MERGE_RR), &merge_rr)?;
    }
    Ok(recorded)
}

/// Save user resolutions associated with the current MERGE_RR records.
pub fn record_resolutions(repo: &Repository) -> Result<Vec<Vec<u8>>> {
    let records = read_records(repo)?;
    if records.is_empty() {
        return Ok(Vec::new());
    }
    let root = require_worktree(repo)?;
    let mut recorded = Vec::new();
    let mut data = Vec::new();
    for (key, path) in records {
        let full = worktree_path(root, &path);
        if let Ok(contents) = fs::read(&full) {
            if normalize_conflicts(&contents).is_some() || has_conflict_marker(&contents) {
                // Leave unresolved or malformed marker text out of the cache.
            } else {
                let postimage = repo.git_dir.join(CACHE_DIR).join(&key).join("postimage");
                if let Some(parent) = postimage.parent() {
                    fs::create_dir_all(parent)?;
                }
                write_lockfile(&postimage, &contents)?;
                recorded.push(path.clone());
            }
        }
        data.extend_from_slice(key.as_bytes());
        data.push(b'\t');
        data.extend_from_slice(&path);
        data.push(0);
    }
    if !data.is_empty() {
        write_lockfile(&repo.git_dir.join(MERGE_RR), &data)?;
    }
    Ok(recorded)
}

pub fn status(repo: &Repository) -> Result<Vec<Vec<u8>>> {
    Ok(read_records(repo)?
        .into_iter()
        .map(|(_, path)| path)
        .collect())
}

pub fn clear(repo: &Repository) -> Result<()> {
    match fs::remove_dir_all(repo.git_dir.join(CACHE_DIR)) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    remove_if_exists(&repo.git_dir.join(MERGE_RR))
}

pub fn forget(repo: &Repository, paths: &[Vec<u8>]) -> Result<()> {
    for (key, path) in read_records(repo)? {
        if paths.iter().any(|requested| requested == &path) {
            remove_if_exists(&repo.git_dir.join(CACHE_DIR).join(key).join("postimage"))?;
        }
    }
    Ok(())
}

fn read_records(repo: &Repository) -> Result<Vec<(String, Vec<u8>)>> {
    let data = match fs::read(repo.git_dir.join(MERGE_RR)) {
        Ok(data) => data,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    Ok(data
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
        .filter_map(|record| {
            let at = record.iter().position(|byte| *byte == b'\t')?;
            let key = std::str::from_utf8(&record[..at]).ok()?.to_owned();
            Some((key, record[at + 1..].to_vec()))
        })
        .collect())
}

fn has_conflict_marker(contents: &[u8]) -> bool {
    contents.split(|byte| *byte == b'\n').any(|line| {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        line.starts_with(b"<<<<<<<")
            || line == b"======="
            || line.starts_with(b">>>>>>>")
            || line.starts_with(b"|||||||")
    })
}

fn normalize_conflicts(contents: &[u8]) -> Option<Vec<u8>> {
    let mut output = Vec::with_capacity(contents.len());
    let mut in_conflict = false;
    let mut saw_conflict = false;
    let mut saw_separator = false;
    let mut nested_markers = 0usize;
    for line in contents.split_inclusive(|byte| *byte == b'\n') {
        if !in_conflict && line.starts_with(b"<<<<<<<") {
            in_conflict = true;
            saw_conflict = true;
            output.extend_from_slice(b"<<<<<<<\n");
        } else if in_conflict && nested_markers > 0 {
            if line.starts_with(b"<<<<<<<") {
                nested_markers += 1;
            } else if line.starts_with(b">>>>>>>") {
                nested_markers -= 1;
            }
            output.extend_from_slice(line);
        } else if in_conflict && line.starts_with(b"<<<<<<<") {
            nested_markers = 1;
            output.extend_from_slice(line);
        } else if marker_line(line) == b"=======" && in_conflict {
            saw_separator = true;
            output.extend_from_slice(b"=======\n");
        } else if line.starts_with(b">>>>>>>") && in_conflict && saw_separator {
            in_conflict = false;
            saw_separator = false;
            output.extend_from_slice(b">>>>>>>\n");
        } else if line.starts_with(b"|||||||") && in_conflict {
            output.extend_from_slice(b"|||||||\n");
        } else {
            output.extend_from_slice(line);
        }
    }
    (saw_conflict && !in_conflict && nested_markers == 0).then_some(output)
}

fn marker_line(line: &[u8]) -> &[u8] {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    line.strip_suffix(b"\r").unwrap_or(line)
}

fn remove_if_exists(path: &std::path::Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}
