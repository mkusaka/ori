//! Count only commits in the open interval. A single-parent commit can
//! extend its parent's weight. A merge needs the union, not the sum.
use super::{HashKind, Id, Result, unsupported};
use fori_history::{History, Position};
use std::collections::{HashMap, HashSet};

pub(crate) struct Weights {
    pub reaches: Vec<usize>,
    pub best: usize,
}

fn near(total: usize, weight: usize) -> bool {
    let delta = weight.abs_diff(total.saturating_sub(weight));
    delta <= 1 || delta < total / 1024
}

pub(crate) fn steps(n: usize) -> u32 {
    if n < 3 {
        return 0;
    }
    let power = n.ilog2();
    let base = 1usize << power;
    if (n - base).saturating_mul(3) > base { power } else { power - 1 }
}

#[derive(Default)]
pub(crate) struct Edges {
    pub parents: HashMap<Position, (Vec<Position>, bool)>,
    pub last_hidden: Option<Position>,
}

fn parents<'a, H: HashKind>(
    history: &'a mut History<'_, H>,
    pos: Position,
    edges: &'a Edges,
) -> Result<&'a [Position]> {
    match edges.parents.get(&pos) {
        Some((rewritten, _)) => Ok(rewritten),
        None => Ok(history.get(pos)?.parents),
    }
}

// Weight the projected graph, not just edges between adjacent original commits.
pub(crate) fn walk<H: HashKind>(
    history: &mut History<'_, H>,
    tips: &[Id<H>],
    negative: &[Id<H>],
    options: fori_history::Options,
) -> Result<(Vec<Id<H>>, Edges)> {
    let limited = options.rewrite_parents;
    let mut walk = history.excluding(tips, negative, options)?;
    let ids = walk.by_ref().collect::<Result<Vec<_>>>()?;
    let mut edges = Edges::default();
    if limited {
        edges.last_hidden = walk.last_hidden();
        for &id in &ids {
            let (pos, parents, hidden) = walk.path_parents(id)?;
            edges.parents.insert(pos, (parents.to_vec(), hidden));
        }
    }
    Ok((ids, edges))
}

pub(crate) fn measure<H: HashKind>(
    history: &mut History<'_, H>,
    ids: &[Id<H>],
    first_parent: bool,
    edges: &Edges,
) -> Result<Weights> {
    let total = ids.len();
    let mut positions = HashMap::with_capacity(total);
    for (i, &id) in ids.iter().enumerate() {
        positions.insert(history.position(id)?, i);
    }
    let mut reaches = vec![0usize; total];
    let mut chains = Vec::new();
    let mut pending = Vec::new();
    let mut visited = HashSet::new();
    let mut winner = None;
    // As in Git bisect.c, consider merge weights before extending chains.
    for (i, &id) in ids.iter().enumerate().rev() {
        let pos = history.position(id)?;
        let links = parents(history, pos, edges)?;
        let limit = if first_parent { 1 } else { links.len() };
        let mut links = links.iter().take(limit).filter_map(|p| positions.get(p));
        let weight = match (links.next(), links.next()) {
            (None, _) if matches!(edges.parents.get(&pos), Some((_, true))) => {
                chains.push((i, None));
                continue;
            }
            (None, _) => 1,
            (Some(&parent), None) => {
                chains.push((i, Some(parent)));
                continue;
            }
            _ => {
                visited.clear();
                pending.push(pos);
                while let Some(ancestor) = pending.pop() {
                    if visited.insert(ancestor) {
                        pending.extend(
                            parents(history, ancestor, edges)?.iter().filter(|p| positions.contains_key(p)).copied(),
                        );
                    }
                }
                let count = visited.len();
                if near(total, count) {
                    winner.get_or_insert(i);
                }
                count
            }
        };
        *reaches.get_mut(i).ok_or_else(unsupported)? = weight;
    }
    // Commit dates need not increase along a chain. Defer children whose
    // parents have not been counted yet, preserving the walk's tie order.
    while !chains.is_empty() {
        let previous = chains.len();
        chains.retain(|&(i, parent)| {
            let n = match parent {
                None => 0,
                Some(parent) => {
                    let Some(&n) = reaches.get(parent).filter(|n| **n != 0) else { return true };
                    n
                }
            };
            let Some(slot) = reaches.get_mut(i) else { return true };
            *slot = n.saturating_add(1);
            if near(total, *slot) {
                winner.get_or_insert(i);
            }
            false
        });
        if chains.len() == previous {
            return Err(fori_core::Error::corrupt("cycle in bisect history"));
        }
    }
    let best = winner
        .or_else(|| reaches.iter().enumerate().max_by_key(|&(_, &n)| n.min(total.saturating_sub(n))).map(|(i, _)| i))
        .ok_or_else(unsupported)?;
    Ok(Weights { reaches, best })
}
