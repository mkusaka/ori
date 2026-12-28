use super::{Change, Disk, Mode, PathState, Refusal};
use fori_core::{Error, HashKind, RepoPath, Result};
use fori_diff::Item;
use std::cmp::Reverse;

#[derive(Debug)]
pub struct Plan<'a, H: HashKind> {
    pub removals: Vec<RepoPath<'a>>,
    pub directories: Vec<RepoPath<'a>>,
    pub files: Vec<(RepoPath<'a>, Item<H>)>,
    pub edits: Vec<(RepoPath<'a>, Change<H>)>,
}

#[derive(Debug)]
pub enum Decision<'a, H: HashKind> {
    Ready(Plan<'a, H>),
    Refused(Vec<(RepoPath<'a>, Refusal)>),
}

/// The input is the union of tree and index paths, in index order. Disk facts
/// for blocking directories must include untracked contents below the directory.
pub fn plan<'a, H: HashKind>(paths: impl IntoIterator<Item = PathState<'a, H>>, mode: Mode) -> Result<Decision<'a, H>> {
    let mut plan = Plan { removals: Vec::new(), directories: Vec::new(), files: Vec::new(), edits: Vec::new() };
    let mut refusals = Vec::new();
    let mut previous = None;
    for state in paths {
        let path = state.path;
        if previous.replace(path).is_some_and(|p| p >= path) {
            return Err(Error::invalid("checkout paths not in index order"));
        }
        let change = match state.decide(mode) {
            Err(reason) => {
                refusals.push((path, reason));
                continue;
            }
            Ok(Change::Keep) => continue,
            Ok(change) => change,
        };
        plan.edits.push((path, change));
        let Change::Replace(next) = change else { continue };
        if mode == Mode::IndexOnly {
            continue;
        }
        if !matches!(state.disk, Disk::Missing | Disk::VacatedDirectory) {
            plan.removals.push(path);
        }
        if let Some(item) = next {
            let prior = plan.files.last().map(|(p, _)| p.as_bytes()).unwrap_or_default();
            let bytes = path.as_bytes();
            for (i, &byte) in bytes.iter().enumerate() {
                if byte == b'/' {
                    let (parent, _) = bytes.split_at_checked(i).ok_or_else(|| Error::invalid("checkout directory"))?;
                    if !prior.strip_prefix(parent).is_some_and(|tail| tail.starts_with(b"/")) {
                        plan.directories.push(RepoPath::new(parent)?);
                    }
                }
            }
            plan.files.push((path, item));
        }
    }
    if !refusals.is_empty() {
        return Ok(Decision::Refused(refusals));
    }
    plan.removals.sort_by_cached_key(|p| Reverse(p.as_bytes().iter().filter(|&&b| b == b'/').count()));
    Ok(Decision::Ready(plan))
}
