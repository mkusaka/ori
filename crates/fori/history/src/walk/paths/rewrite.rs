//! Operations needing the entire range, unlike a normal path walk.
use std::collections::{HashMap, HashSet};

use fori_core::{Error, HashKind, Id, Result};

use super::{History, Options, Paths, Position};
use crate::walk::Visited;

#[cfg(test)]
mod tests;

const LINEAR_LIMIT: usize = 8;

fn unique_parents(parents: &mut Vec<Position>, candidates: impl Iterator<Item = Position>) {
    parents.clear();
    let mut seen = None;
    for parent in candidates {
        // Most rewritten merges collapse to one or two representatives.
        let fresh = if parents.len() < LINEAR_LIMIT {
            #[cfg(test)]
            tests::SCANNED.set(tests::SCANNED.get() + parents.len());
            !parents.contains(&parent)
        } else {
            seen.get_or_insert_with(|| parents.iter().copied().collect::<HashSet<_>>()).insert(parent)
        };
        if fresh {
            parents.push(parent);
        }
    }
}

#[derive(Default)]
struct Targets(HashMap<Position, usize>);

impl Targets {
    fn index(&mut self, edges: &mut Vec<Position>, start: usize, target: Position) -> usize {
        // Hidden chains point into this row's output, not an earlier row
        // that happened to reach the same target.
        if self.0.is_empty() {
            let row = &edges[start..];
            if row.len() < LINEAR_LIMIT {
                if let Some(i) = row.iter().position(|&p| p == target) {
                    return start + i;
                }
                edges.push(target);
                return edges.len() - 1;
            }
            self.0.extend(row.iter().enumerate().map(|(i, &p)| (p, start + i)));
        }
        *self.0.entry(target).or_insert_with(|| {
            edges.push(target);
            edges.len() - 1
        })
    }
}

fn postorder<H: HashKind>(
    history: &mut History<'_, H>,
    tips: &[Id<H>],
    excluded: &HashSet<Position>,
    mut push_parents: impl FnMut(&mut History<'_, H>, Position, &mut Vec<(Position, bool)>) -> Result<()>,
) -> Result<Vec<Position>> {
    let mut stack = Vec::new();
    // Mark both sets on entry: exit order can start at the far end of a
    // dense chain, which would force completed positions into sparse storage.
    let mut entered = Visited::default();
    let mut active = Visited::default();
    let mut order = Vec::new();
    for &id in tips {
        stack.push((history.position(id)?, false));
    }
    while let Some((pos, exit)) = stack.pop() {
        if exit {
            active.remove(pos);
            order.push(pos);
        } else if excluded.contains(&pos) {
            continue;
        } else if !entered.insert(pos) {
            if active.contains(pos) {
                return Err(Error::corrupt("cycle in history"));
            }
        } else {
            active.insert(pos);
            stack.push((pos, true));
            push_parents(history, pos, &mut stack)?;
        }
    }
    Ok(order)
}

impl<H: HashKind> Paths<H> {
    // Like rewrite_one, stop at the first visible parent, not its ancestry.
    pub(in crate::walk) fn rewrite_tip(
        &mut self,
        history: &mut History<'_, H>,
        options: &Options,
        row: super::WalkRow,
        choice: &super::Choice,
    ) -> Result<()> {
        let start = self.edges.len();
        let mut chain = Vec::new();
        let mut targets = Targets::default();
        for i in choice.follow.clone() {
            let mut p = *row.parents(history)?.get(i).ok_or_else(|| Error::corrupt("invalid parent range"))?;
            let mut first_hidden = None;
            chain.clear();
            let target = loop {
                if !self.bottoms.is_empty() && (self.irrelevant.contains(&p) || self.bottoms.contains(&p))
                    || self.covered(history, p)?
                    || history.boundary(p)? != crate::WalkBoundary::Follow
                {
                    break Some(p);
                }
                if let Some(range) = self.rewritten.get(&p) {
                    if self.choices.get(&p).is_some_and(|c| c.show) {
                        break Some(p);
                    }
                    break self.edges.get(range.clone()).and_then(|s| s.first().copied());
                }
                let step = history.walk_row(p)?;
                let parent = self.choose(history, options, step)?;
                if parent.show || parent.follow.len() > 1 {
                    break Some(p);
                }
                if first_hidden.is_none() {
                    first_hidden = Some(p);
                } else {
                    chain.push(p);
                }
                if chain.len() >= self.choices.len() {
                    return Err(Error::corrupt("cycle in history"));
                }
                let Some(&next) = step.parents(history)?.get(parent.follow.start) else { break None };
                p = next;
            };
            let index = match target {
                Some(p) => {
                    let index = if choice.follow.len() == 1 {
                        self.edges.push(p);
                        start
                    } else {
                        targets.index(&mut self.edges, start, p)
                    };
                    index..index + 1
                }
                None => start..start,
            };
            for hidden in first_hidden.into_iter().chain(chain.iter().copied()) {
                self.rewritten.insert(hidden, index.clone());
            }
        }
        if options.first_parent {
            self.edges.extend(row.parents(history)?.iter().skip(1).copied());
        }
        self.rewritten.insert(row.pos, start..self.edges.len());
        Ok(())
    }

    pub(in crate::walk) fn rewrite(
        &mut self,
        history: &mut History<'_, H>,
        tips: &[Id<H>],
        negative: &[Id<H>],
        excluded: &mut HashSet<Position>,
        options: &Options,
    ) -> Result<()> {
        let rewrite = (options.simplify_merges || options.rewrite_parents)
            && (history.decorated.is_some() || history.tree_filter.is_some() || !options.paths.is_empty());
        // With promisor stops, follow only selected edges. A negative range
        // is limited before output; otherwise rewrite visible rows on demand.
        if history.stops.is_some() && !options.ancestry_path && !options.simplify_merges {
            if !self.bottoms.is_empty() {
                let mut stack = Vec::new();
                for &id in tips.iter().rev() {
                    stack.push(history.position(id)?);
                }
                let mut seen = Visited::default();
                while let Some(pos) = stack.pop() {
                    if excluded.contains(&pos)
                        || !seen.insert(pos)
                        || history.boundary(pos)? != crate::WalkBoundary::Follow
                    {
                        continue;
                    }
                    let row = history.walk_row(pos)?;
                    let follow = self.choose(history, options, row)?.follow;
                    let parents =
                        row.parents(history)?.get(follow).ok_or_else(|| Error::corrupt("invalid parent range"))?;
                    stack.extend(parents.iter().rev().copied());
                }
            }
            return Ok(());
        }
        if !rewrite && !options.ancestry_path {
            return Ok(());
        }
        if options.ancestry_path && negative.is_empty() && options.ancestry_anchors.is_empty() {
            return Err(Error::invalid("ancestry path requires a bottom commit"));
        }
        // Dense positive path history follows only the first TREESAME
        // parent of a merge. Project that subgraph before rewriting it.
        let projected = history.display_only
            && excluded.is_empty()
            && negative.is_empty()
            && options.order != crate::Order::Default
            && !options.first_parent
            && !options.full_history
            && !options.sparse;
        let order = postorder(history, tips, excluded, |history, pos, stack| {
            if projected {
                let row = history.walk_row(pos)?;
                let choice = self.choose(history, options, row)?;
                let parents =
                    row.parents(history)?.get(choice.follow).ok_or_else(|| Error::corrupt("invalid parent range"))?;
                stack.extend(parents.iter().map(|&p| (p, false)));
            } else {
                let row = history.get(pos)?;
                let limit = if options.first_parent { 1 } else { row.parents.len() };
                stack.extend(row.parents.iter().take(limit).map(|&p| (p, false)));
            }
            Ok(())
        })?;
        if options.ancestry_path {
            let mut connected: HashSet<_> = options.ancestry_anchors.iter().copied().collect();
            let mut ancestors = connected.clone();
            if connected.is_empty() {
                for &id in negative {
                    connected.insert(history.position(id)?);
                }
            } else {
                // An explicit anchor admits its ancestors too, but not their other descendants.
                for &pos in order.iter().rev() {
                    if ancestors.contains(&pos) {
                        ancestors.extend(history.get(pos)?.parents.iter().copied());
                    }
                }
            }
            for &pos in &order {
                let parents = history.get(pos)?.parents;
                if parents.iter().any(|p| connected.contains(p)) {
                    connected.insert(pos);
                } else if !ancestors.contains(&pos) {
                    excluded.insert(pos);
                    self.irrelevant.insert(pos);
                }
            }
        }
        if !rewrite {
            return Ok(());
        }
        let mut representatives = HashMap::new();
        let mut empty = HashSet::new();
        let mut parents = Vec::new();
        let mut retained = Vec::new();
        for pos in order {
            if excluded.contains(&pos) {
                continue;
            }
            let row = history.walk_row(pos)?;
            let mut choice = self.choose(history, options, row)?;
            let all = row.parents(history)?;
            let selected = if choice.keep_sides(options) {
                all
            } else {
                all.get(choice.follow.clone()).ok_or_else(|| Error::corrupt("invalid parent range"))?
            };
            unique_parents(
                &mut parents,
                selected.iter().filter(|p| !empty.contains(*p)).map(|&p| representatives.get(&p).copied().unwrap_or(p)),
            );
            if options.simplify_merges && parents.len() > 1 {
                self.reduce(history, options, pos, &parents, &mut retained)?;
                std::mem::swap(&mut parents, &mut retained);
            }
            let mut relevant = parents.iter().copied().filter(|p| !self.irrelevant.contains(p));
            // A chain that enters the excluded history can still be
            // TREESAME. Its sole boundary parent must replace it before
            // reducing a later merge against the other parents.
            let parent = match parents.as_slice() {
                [only] if self.irrelevant.contains(only) && !options.ancestry_path => Some(*only),
                _ => relevant.next(),
            };
            if !options.simplify_merges {
                // An ancestry limit can leave a merge with just one relevant parent.
                if choice.follow.len() > 1
                    && options.full_history
                    && (!options.ancestry_path || relevant.next().is_some())
                {
                    choice.show = true;
                }
                if !choice.show
                    && let Some(p) = parent.or_else(|| parents.first().copied())
                {
                    representatives.insert(pos, p);
                }
            } else if let Some(parent) = parent {
                if relevant.next().is_some() {
                    choice.show = true;
                } else {
                    choice.show = options.sparse
                        || choice.pull
                        || !self.same(history, &options.paths, pos, Some(parent), false)?;
                    if !choice.show {
                        representatives.insert(pos, parent);
                    }
                }
            }
            if !choice.show && parents.is_empty() {
                empty.insert(pos);
            }
            let start = self.edges.len();
            self.edges.extend_from_slice(&parents);
            self.rewritten.insert(pos, start..self.edges.len());
            self.choices.insert(pos, choice);
        }
        Ok(())
    }

    fn reduce(
        &mut self,
        history: &mut History<'_, H>,
        options: &Options,
        pos: Position,
        parents: &[Position],
        retained: &mut Vec<Position>,
    ) -> Result<()> {
        retained.clear();
        let mut same_parent = None;
        let mut retained_same = false;
        for &p in parents {
            let same = self.same(history, &options.paths, pos, Some(p), false)?;
            if same {
                same_parent.get_or_insert(p);
            }
            let mut redundant =
                history.get(p)?.parents.is_empty() && self.same(history, &options.paths, p, None, true)?;
            for &other in parents {
                if redundant {
                    break;
                }
                if other != p && history.is_ancestor(history.id(p)?, history.id(other)?)? {
                    redundant = true;
                }
            }
            if !redundant {
                retained_same |= same;
                retained.push(p);
            }
        }
        if !retained_same && let Some(p) = same_parent {
            retained.push(p);
        }
        Ok(())
    }
}
