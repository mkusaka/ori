//! A directory move is inferred from file pairs only when the other side
//! has a new path whose placement depends on that inference.
use super::{
    Kind, Message, Plan, Scan,
    rename::{Moves, Pairs},
    tree::split,
};
use fori_core::{HashKind, Result};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Default, Clone, Copy, Eq, PartialEq)]
pub enum DirectoryRenames {
    Disabled,
    Apply,
    #[default]
    Conflict,
}

pub(super) type Wanted = [BTreeSet<Vec<u8>>; 2];
type Mapping = BTreeMap<Vec<u8>, Vec<u8>>;
fn parents(path: &[u8]) -> impl Iterator<Item = &[u8]> {
    std::iter::successors(Some(split(path).0), |p| (!p.is_empty()).then(|| split(p).0)).take_while(|p| !p.is_empty())
}
pub(super) fn under(path: &[u8], set: &BTreeSet<Vec<u8>>) -> bool {
    !set.is_empty() && parents(path).any(|p| set.contains(p))
}

pub(super) fn wanted<H: HashKind>(scan: &Scan<H>) -> Wanted {
    let mut result = Wanted::default();
    for (path, stages) in &scan.pending {
        if stages[0].is_some() || stages.iter().flatten().any(|item| item.mode == crate::DIRECTORY) {
            continue;
        }
        for dir in parents(path).take(1) {
            if let Some(present) = scan.dirs.get(dir)
                && present[0]
            {
                for side in [1, 2] {
                    if !present[side] && stages[3 - side].is_some() {
                        result[side - 1].insert(dir.to_vec());
                    }
                }
            }
        }
    }
    result
}

fn infer<H: HashKind>(pairs: &Pairs, wanted: &Wanted, index: usize, plan: &mut Plan<H>) -> Mapping {
    let mut votes = BTreeMap::<&[u8], BTreeMap<&[u8], usize>>::new();
    for (old, targets) in pairs {
        let Some(new) = &targets[index] else {
            continue;
        };
        let mut source = split(old).0;
        let mut dest = split(new).0;
        while !source.is_empty() && source != dest {
            if wanted[index].contains(source) {
                let count = votes.entry(source).or_default().entry(dest).or_default();
                *count = count.saturating_add(1);
            }
            let (up, a) = split(source);
            let (to, b) = split(dest);
            if a != b {
                break;
            }
            source = up;
            dest = to;
        }
    }
    let mut mapping = Mapping::new();
    for (source, counts) in votes {
        let best = counts.values().max();
        let mut winners = counts.iter().filter(|(_, n)| Some(*n) == best);
        if let Some((&target, _)) = winners.next() {
            if winners.next().is_some() {
                plan.message(source, Kind::DirectorySplit);
            } else {
                mapping.insert(source.to_vec(), target.to_vec());
            }
        }
    }
    mapping
}

fn candidates<H: HashKind>(
    scan: &Scan<H>,
    side: usize,
    mapping: &Mapping,
    exclude: &Mapping,
    plan: &mut Plan<H>,
) -> BTreeMap<Vec<u8>, Vec<Vec<u8>>> {
    let mut groups = BTreeMap::<Vec<u8>, Vec<Vec<u8>>>::new();
    for (path, s) in &scan.pending {
        if s[0].is_some() || s[side].is_none() {
            continue;
        }
        let Some((from, to)) = parents(path).find_map(|dir| mapping.get_key_value(dir)) else {
            continue;
        };
        if exclude.contains_key(to) {
            plan.messages
                .push(Message { kind: Kind::DirectorySkipped, paths: vec![from.clone(), path.clone(), to.clone()] });
            continue;
        }
        let Some(suffix) = path.strip_prefix(from.as_slice()).and_then(|p| p.strip_prefix(b"/")) else {
            continue;
        };
        let mut target = to.clone();
        if !target.is_empty() {
            target.push(b'/');
        }
        target.extend_from_slice(suffix);
        groups.entry(target).or_default().push(path.clone());
    }
    groups
}

pub(super) fn apply<H: HashKind>(
    scan: &mut Scan<H>,
    pairs: &mut Pairs,
    wanted: &Wanted,
    policy: DirectoryRenames,
    moves: &mut Moves,
    plan: &mut Plan<H>,
    mut reuse: Option<&mut super::cache::Reuse>,
) -> Result<()> {
    if wanted.iter().all(BTreeSet::is_empty) {
        return Ok(());
    }
    let dirs = [0, 1].map(|index| infer(pairs, wanted, index, plan));
    let groups = [1, 2].map(|side| candidates(scan, side, &dirs[2 - side], &dirs[side - 1], plan));
    for side in [1, 2] {
        for (target, sources) in &groups[side - 1] {
            let source = sources.first().ok_or_else(crate::bad)?;
            if groups[2 - side].contains_key(source) {
                continue;
            }
            let back_to_source = pairs.get(target).is_some_and(|pair| pair[side - 1].as_ref() == Some(source));
            let blocked = scan
                .pending
                .get(target)
                .is_some_and(|s| s[side].is_some() || (s[0].is_some() && !back_to_source))
                || scan.dirs.get(target).is_some_and(|s| s[side])
                || (!scan.pending.contains_key(target) && !scan.dirs.contains_key(target) && scan.occupied(target)?);
            if blocked || sources.len() > 1 {
                let mut paths = vec![target.clone()];
                paths.extend_from_slice(sources);
                let kind = if blocked { Kind::DirectoryBlocked } else { Kind::DirectoryCollision };
                plan.messages.push(Message { kind, paths });
                continue;
            }
            let old = scan.pending.get_mut(source).ok_or_else(crate::bad)?;
            let item = old[side].take();
            if old.iter().all(Option::is_none) {
                scan.pending.remove(source);
            }
            for parent in parents(target) {
                if scan.common.contains_key(parent) {
                    break;
                }
                scan.common.insert(parent.to_vec(), Vec::new());
            }
            let names = moves.names.entry(target.clone()).or_insert_with(|| {
                let initial =
                    if scan.pending.contains_key(target) || scan.dirs.contains_key(target) { target } else { source };
                std::array::from_fn(|_| initial.clone())
            });
            names[side] = source.clone();
            scan.pending.entry(target.clone()).or_default()[side] = item;
            let mut location = super::Location { ours: side == 1, renamed_from: None };
            for (original, pair) in pairs.iter_mut() {
                if pair[side - 1].as_ref() == Some(source) {
                    location.renamed_from = Some(original.clone());
                    pair[side - 1] = Some(target.clone());
                }
            }
            // The next pick sees the added path as its base, not the original rename source.
            if let Some(cache) = reuse.as_deref_mut() {
                cache.sides[2 - side].insert(source.clone(), Some(target.clone()));
            }
            plan.locations.insert(source.clone(), location);
            let kind = if policy == DirectoryRenames::Conflict {
                moves.conflicts.insert(target.clone());
                Kind::DirectorySuggested
            } else {
                Kind::DirectoryApplied
            };
            plan.messages.push(Message { kind, paths: vec![target.clone(), source.clone()] });
        }
    }
    Ok(())
}
