use crate::{hash_object::unquote, revision};
use fori_core::Result;
use std::{
    cmp::Ordering,
    collections::BTreeSet,
    io::{self, Write},
};

pub(super) struct Cone {
    pub(super) dirs: Vec<Vec<u8>>,
    parents: Option<Vec<Vec<u8>>>,
    full: bool,
    fold: bool,
}

fn compare(a: &[u8], b: &[u8], fold: bool) -> Ordering {
    if fold { a.iter().map(u8::to_ascii_lowercase).cmp(b.iter().map(u8::to_ascii_lowercase)) } else { a.cmp(b) }
}

fn decode(pattern: &[u8]) -> Option<Vec<u8>> {
    let mut bytes = pattern.iter().copied();
    let mut path = Vec::with_capacity(pattern.len());
    while let Some(c) = bytes.next() {
        match c {
            b'\\' => path.push(bytes.next().filter(|c| b"\\*?[".contains(c))?),
            b'*' | b'?' | b'[' => return None,
            _ => path.push(c),
        }
    }
    Some(path)
}

impl Cone {
    pub(super) fn from_paths(data: &[u8], fold: bool) -> Result<Self> {
        let mut buf = Vec::new();
        let mut dirs = Vec::new();
        for line in data.split(|&c| c == b'\n') {
            let path = unquote(line, &mut buf)?.trim_ascii();
            let normal = revision::prefix_path(b"", path)?;
            if !normal.is_empty() {
                dirs.push(normal);
            }
        }
        dirs.sort_unstable_by(|a, b| compare(a, b, fold));
        dirs.dedup();
        Ok(Self { dirs, parents: None, full: false, fold })
    }

    pub(super) fn parse(lines: &[&[u8]], fold: bool) -> Option<Self> {
        let mut dirs = BTreeSet::new();
        let mut parents = BTreeSet::new();
        let mut full = false;
        for &line in lines {
            match line {
                b"/*" => full = true,
                b"!/*/" => full = false,
                _ => {
                    let body = line.strip_suffix(b"/")?;
                    if let Some(negative) = body.strip_prefix(b"!/") {
                        let parent = decode(negative.strip_suffix(b"/*")?)?;
                        if !dirs.remove(&parent) {
                            return None;
                        }
                        parents.insert(parent);
                    } else {
                        let path = decode(body.strip_prefix(b"/")?)?;
                        if path.strip_suffix(b"/*").is_some_and(|p| parents.contains(p)) {
                            let _ = writeln!(
                                io::stderr(),
                                "warning: your sparse-checkout file may have issues: pattern '{}' is repeated",
                                String::from_utf8_lossy(body)
                            );
                            return None;
                        }
                        dirs.insert(path);
                    }
                }
            }
        }
        let sorted = |names: BTreeSet<Vec<u8>>| {
            let mut names: Vec<_> = names.into_iter().collect();
            if fold {
                names.sort_by(|a, b| compare(a, b, true));
            }
            names
        };
        Some(Self { dirs: sorted(dirs), parents: Some(sorted(parents)), full, fold })
    }

    /// Files directly under a cone parent are included, but its other
    /// subdirectories need not be. Only recursive roots cover all children.
    pub(super) fn covers(&self, path: &[u8]) -> bool {
        let contains = |dir: &[u8]| self.dirs.binary_search_by(|v| compare(v, dir, self.fold)).is_ok();
        self.full || contains(path) || path.iter().enumerate().any(|(i, &b)| b == b'/' && contains(path.split_at(i).0))
    }

    pub(super) fn includes(&self, path: &[u8]) -> bool {
        if self.full {
            return true;
        }
        let mut ancestors = path.iter().enumerate().rev().filter_map(|(i, &c)| (c == b'/').then_some(i));
        let Some(last) = ancestors.next() else { return true };
        let (dir, _) = path.split_at(last);
        let contains = |names: &[Vec<u8>], key: &[u8]| names.binary_search_by(|v| compare(v, key, self.fold)).is_ok();
        if let Some(parents) = &self.parents {
            if contains(parents, dir) {
                return true;
            }
        } else {
            // External rules name only recursive cones. Include files immediately
            // inside their ancestors without materializing all parent prefixes.
            let prefix = path.get(..=last).unwrap_or_default();
            let index = self.dirs.partition_point(|v| compare(v, prefix, self.fold).is_lt());
            if self
                .dirs
                .get(index)
                .and_then(|v| v.get(..prefix.len()))
                .is_some_and(|v| compare(v, prefix, self.fold).is_eq())
            {
                return true;
            }
        }
        contains(&self.dirs, dir) || ancestors.any(|i| contains(&self.dirs, path.split_at(i).0))
    }
}
