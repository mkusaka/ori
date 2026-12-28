//! Align both incoming trees to ours. A candidate either selects a child
//! of the incoming tree or replaces a child of ours, preserving siblings.
use super::{Merged, Objects, Options, Plan, recursive::Layer};
use crate::{DIRECTORY, TreeIter, append_entry, base_name_compare};
use fori_core::{Error, HashKind, Id, ObjectKind, Result, hash_object};
use std::cmp::Ordering;

fn read<H: HashKind>(store: &impl Objects<H>, id: Id<H>) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    store.read_tree(id, &mut bytes)?;
    Ok(bytes)
}

// Weights from Git match-trees.c: score_missing, score_differs, score_matches.
fn score<H: HashKind>(a: &[u8], b: &[u8]) -> Result<i64> {
    let absent = |mode| match mode {
        DIRECTORY => -1000,
        0o120000 => -500,
        _ => -50,
    };
    let mut left = TreeIter::<H>::new(a);
    let mut right = TreeIter::<H>::new(b);
    let mut x = left.next().transpose()?;
    let mut y = right.next().transpose()?;
    let mut total = 0i64;
    while x.is_some() || y.is_some() {
        let order = match (x, y) {
            (Some(a), Some(b)) => base_name_compare(a.name, a.item.mode, b.name, b.item.mode),
            (Some(_), _) => Ordering::Less,
            _ => Ordering::Greater,
        };
        let delta = match (x, y, order) {
            (Some(a), _, Ordering::Less) => absent(a.item.mode),
            (_, Some(b), Ordering::Greater) => absent(b.item.mode),
            (Some(a), Some(b), Ordering::Equal) => {
                let (a, b) = (a.item, b.item);
                if (a.mode == DIRECTORY) != (b.mode == DIRECTORY) {
                    -100
                } else if (a.mode == 0o120000) != (b.mode == 0o120000) {
                    -50
                } else if a.id != b.id {
                    -5
                } else {
                    match a.mode {
                        DIRECTORY => 1000,
                        0o120000 => 500,
                        _ => 250,
                    }
                }
            }
            _ => return Err(crate::bad()),
        };
        total = total.saturating_add(delta);
        if !order.is_gt() {
            x = left.next().transpose()?;
        }
        if !order.is_lt() {
            y = right.next().transpose()?;
        }
    }
    Ok(total)
}

struct Candidate<H: HashKind> {
    score: i64,
    path: Vec<u8>,
    id: Id<H>,
}
fn search<H: HashKind>(
    store: &impl Objects<H>,
    bytes: &[u8],
    other: &[u8],
    path: &mut Vec<u8>,
    depth: u8,
    best: &mut Candidate<H>,
) -> Result<()> {
    for row in TreeIter::<H>::new(bytes) {
        let row = row?;
        if row.item.mode != DIRECTORY {
            continue;
        }
        let child = read(store, row.item.id)?;
        let weight = score::<H>(&child, other)?;
        let prefix = path.len();
        if prefix != 0 {
            path.push(b'/');
        }
        path.extend_from_slice(row.name);
        if weight > best.score {
            *best = Candidate { score: weight, path: path.clone(), id: row.item.id };
        }
        if depth > 0 {
            search(store, &child, other, path, depth - 1, best)?;
        }
        path.truncate(prefix);
    }
    Ok(())
}

fn lookup<H: HashKind>(store: &impl Objects<H>, mut id: Id<H>, path: &[u8]) -> Result<Option<Id<H>>> {
    for name in path.split(|&b| b == b'/') {
        let bytes = read(store, id)?;
        let mut found = None;
        for entry in TreeIter::<H>::new(&bytes) {
            let entry = entry?;
            if entry.name == name && entry.item.mode == DIRECTORY {
                found = Some(entry.item.id);
            }
        }
        let Some(next) = found else {
            return Ok(None);
        };
        id = next;
    }
    Ok(Some(id))
}

fn replace<H: HashKind>(
    store: &impl Objects<H>,
    root: Id<H>,
    path: &[u8],
    incoming: Id<H>,
    plan: &mut Plan<H>,
) -> Result<Id<H>> {
    let mut parts = path.splitn(2, |&b| b == b'/');
    let name = parts.next().ok_or_else(crate::bad)?;
    let suffix = parts.next();
    let bytes = read(store, root)?;
    let mut out = Vec::with_capacity(bytes.len());
    for entry in TreeIter::<H>::new(&bytes) {
        let mut entry = entry?;
        if entry.name == name && entry.item.mode == DIRECTORY {
            entry.item.id = match suffix {
                Some(rest) => replace(store, entry.item.id, rest, incoming, plan)?,
                None => incoming,
            };
        }
        append_entry(&mut out, entry)?;
    }
    let id = hash_object(ObjectKind::Tree, &out)?;
    plan.trees.insert(id, out);
    Ok(id)
}

fn align<H: HashKind>(
    store: &impl Objects<H>,
    ours: Id<H>,
    other: Id<H>,
    prefix: &[u8],
    plan: &mut Plan<H>,
) -> Result<Id<H>> {
    if !prefix.is_empty() {
        if prefix.split(|&b| b == b'/').count() > 127 {
            return Err(Error::unsupported("subtree prefix depth"));
        }
        match (lookup(store, ours, prefix)?, lookup(store, other, prefix)?) {
            (None, None) => return Ok(other),
            (Some(_), None) => return replace(store, ours, prefix, other, plan),
            (None, Some(id)) => return Ok(id),
            (Some(left), Some(right)) => {
                let a = read(store, ours)?;
                let b = read(store, other)?;
                let unchanged = score::<H>(&a, &b)?;
                let add = score::<H>(&read(store, left)?, &b)?;
                let remove = score::<H>(&a, &read(store, right)?)?;
                if remove > add.max(unchanged) {
                    return Ok(right);
                }
                if add > unchanged {
                    return replace(store, ours, prefix, other, plan);
                }
                return Ok(other);
            }
        }
    }
    let a = read(store, ours)?;
    let b = read(store, other)?;
    let mut best = Candidate { score: score::<H>(&a, &b)?, path: Vec::new(), id: other };
    search(store, &a, &b, &mut Vec::new(), 2, &mut best)?;
    let mut remove = Candidate { score: best.score, path: Vec::new(), id: other };
    search(store, &b, &a, &mut Vec::new(), 2, &mut remove)?;
    if remove.score > best.score || best.path.is_empty() {
        Ok(remove.id)
    } else {
        replace(store, ours, &best.path, other, plan)
    }
}

pub(super) fn shifted<H: HashKind>(
    store: &impl Objects<H>,
    [base, ours, theirs]: [Id<H>; 3],
    prefix: &[u8],
    options: &Options<'_>,
) -> Result<Merged<H>> {
    let mut layer = Layer { store, depth: store.virtual_depth(), objects: Plan::default() };
    let right = align(store, ours, theirs, prefix, &mut layer.objects)?;
    let ancestor = align(store, ours, base, prefix, &mut layer.objects)?;
    let mut result = super::integrate(&layer, [ancestor, ours, right], options, None)?;
    result.plan.trees.append(&mut layer.objects.trees);
    Ok(result)
}
