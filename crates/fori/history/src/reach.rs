use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};

use fori_core::{Error, HashKind, Id, Result};

use crate::{History, Position};

mod paint;
#[cfg(test)]
mod tests;
use paint::{Goal, Side};

#[derive(Clone, Copy)]
struct Mark {
    side: Side,
    queued: bool,
}

#[derive(Default)]
struct Marks {
    dense: Vec<Option<Mark>>,
    sparse: HashMap<Position, Option<Mark>>,
}

impl Marks {
    fn slot(&mut self, pos: Position) -> &mut Option<Mark> {
        // As in Visited, freeze the prefix at the first gap. Positions in a
        // reused history can be distant even for a two-commit comparison.
        const BLOCK: usize = 32;
        let i = pos.0 as usize;
        if i >= self.dense.len() && i - self.dense.len() < BLOCK && self.sparse.is_empty() {
            self.dense.resize(self.dense.len() + BLOCK, None);
        }
        if let Some(slot) = self.dense.get_mut(i) { slot } else { self.sparse.entry(pos).or_default() }
    }

    fn get_mut(&mut self, pos: Position) -> Option<&mut Mark> {
        self.dense.get_mut(pos.0 as usize).or_else(|| self.sparse.get_mut(&pos))?.as_mut()
    }

    fn counts(&self) -> Counts {
        let mut counts = Counts::default();
        for mark in self.dense.iter().chain(self.sparse.values()).flatten() {
            match mark.side {
                Side::Left => counts.ahead += 1,
                Side::Right => counts.behind += 1,
                Side::Common | Side::Older => (),
            }
        }
        counts
    }
}

#[derive(Default)]
struct Pending {
    left: usize,
    right: usize,
    common: usize,
}

impl Pending {
    fn count(&mut self, side: Side) -> Option<&mut usize> {
        match side {
            Side::Left => Some(&mut self.left),
            Side::Right => Some(&mut self.right),
            Side::Common => Some(&mut self.common),
            Side::Older => None,
        }
    }

    fn remove(&mut self, side: Side) {
        if let Some(n) = self.count(side) {
            *n = n.saturating_sub(1);
        }
    }
}

#[derive(Default)]
struct Frontier {
    marks: Marks,
    queue: BinaryHeap<(u64, u64, Reverse<usize>, Position)>,
    pending: Pending,
    serial: usize,
    candidates: Vec<(u64, Position)>,
    live_candidates: usize,
}

impl Frontier {
    fn add<H: HashKind>(&mut self, history: &mut History<'_, H>, pos: Position, mut side: Side) -> Result<()> {
        // A second path changes a queued commit's side, not its priority.
        // With skewed dates a *dequeued* commit can need another visit.
        let slot = self.marks.slot(pos);
        let mut queued = false;
        if let Some(old) = *slot {
            side = old.side.joined(side);
            if side == old.side {
                return Ok(());
            }
            queued = old.queued;
            if queued {
                self.pending.remove(old.side);
            } else if old.side == Side::Common {
                // A previously returned candidate is now known to be
                // an ancestor of a later one (clock skew).
                self.live_candidates = self.live_candidates.saturating_sub(1);
            }
        }
        *slot = Some(Mark { side, queued: true });
        if let Some(n) = self.pending.count(side) {
            *n = n.saturating_add(1);
        }
        if queued {
            return Ok(());
        }
        let row = history.get(pos)?;
        self.queue.push((row.generation, row.time, Reverse(self.serial), pos));
        self.serial = self.serial.saturating_add(1);
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub ahead: usize,
    pub behind: usize,
}

impl<H: HashKind> History<'_, H> {
    /// Ancestors including the tips. With a stop, only membership of that
    /// position is guaranteed: the traversal can terminate as soon as it is found.
    pub fn ancestors(&mut self, tips: &[Id<H>], stop: Option<Position>) -> Result<HashSet<Position>> {
        let floor = match stop {
            Some(p) => self.get(p)?.generation,
            None => 0,
        };
        let mut marked = HashSet::new();
        let mut stack = Vec::new();
        for &id in tips {
            stack.push(self.position(id)?);
        }
        while let Some(pos) = stack.pop() {
            if !marked.insert(pos) {
                continue;
            }
            let parsed = self.get(pos)?;
            if Some(pos) == stop {
                break;
            }
            if parsed.generation >= floor {
                stack.extend(parsed.parents.iter().rev().copied());
            }
        }
        Ok(marked)
    }

    pub fn is_ancestor(&mut self, ancestor: Id<H>, tip: Id<H>) -> Result<bool> {
        if self.stops.is_none() && !self.graph().is_some_and(crate::Graph::has_generations) {
            // A nearby first parent proves the answer without painting the
            // older tip's history. Dates cannot disprove ancestry.
            let target = self.position(ancestor)?;
            let mut pos = self.position(tip)?;
            for _ in 0..32 {
                let Ok(row) = self.get(pos) else { break };
                if pos == target {
                    return Ok(true);
                }
                let Some(&parent) = row.parents.first() else { break };
                pos = parent;
            }
            return Ok(self.merge_base(ancestor, tip)? == Some(ancestor));
        }
        let pos = self.position(ancestor)?;
        self.get(pos)?;
        Ok(self.ancestors(&[tip], Some(pos))?.contains(&pos))
    }

    fn paint(&mut self, left: Id<H>, right: &[Id<H>], goal: Goal) -> Result<Frontier> {
        let ceiling = if self.graph().is_some_and(|g| g.corrected_dates()) { u64::MAX } else { (1 << 30) - 1 };
        let mut f = Frontier::default();
        let start = self.position(left)?;
        f.add(self, start, Side::Left)?;
        for &id in right {
            let pos = self.position(id)?;
            f.add(self, pos, Side::Right)?;
        }
        let mut steps = 0usize;
        while let Some((generation, time, _, pos)) = f.queue.pop() {
            if goal.stop(generation, ceiling, f.pending.left, f.pending.right, f.pending.common, f.live_candidates) {
                break;
            }
            let Some(mark) = f.marks.get_mut(pos) else { continue };
            mark.queued = false;
            let side = mark.side;
            f.pending.remove(side);
            steps = steps.saturating_add(1);
            let (candidate, inherit) = side.parents(goal, generation, ceiling);
            if candidate {
                f.candidates.push((time, pos));
                f.live_candidates = f.live_candidates.saturating_add(1);
            }
            let Some(inherit) = inherit else { break };
            let row = self.walk_row(pos)?;
            for i in 0..row.parent_count() {
                if let Some(&parent) = row.parents(self)?.get(i) {
                    f.add(self, parent, inherit)?;
                }
            }
        }
        fori_core::trace::number("paint_down_to_common", "steps", steps);
        Ok(f)
    }

    /// Common to the first commit and the hypothetical merge of the others.
    pub fn merge_bases(&mut self, first: Id<H>, others: &[Id<H>]) -> Result<Vec<Id<H>>> {
        self.bases(first, others, false)
    }

    fn bases(&mut self, first: Id<H>, others: &[Id<H>], single: bool) -> Result<Vec<Id<H>>> {
        if others.is_empty() || others.contains(&first) {
            let pos = self.position(first)?;
            self.get(pos)?;
            return Ok(vec![first]);
        }
        if let [second] = others {
            let ancestor = if self.cached_ancestor(*second, first) {
                Some(*second)
            } else if self.cached_ancestor(first, *second) {
                Some(first)
            } else {
                None
            };
            if let Some(id) = ancestor {
                // A referenced parent need not actually be present.
                let pos = self.position(id)?;
                self.get(pos)?;
                return Ok(vec![id]);
            }
        }
        let mut f = self.paint(first, others, if single { Goal::First } else { Goal::All })?;
        f.candidates.sort_by_key(|&(time, _)| Reverse(time));
        f.candidates
            .into_iter()
            .filter(|(_, p)| f.marks.get_mut(*p).is_some_and(|mark| mark.side == Side::Common))
            .map(|(_, p)| self.id(p))
            .collect()
    }

    pub fn merge_base(&mut self, first: Id<H>, other: Id<H>) -> Result<Option<Id<H>>> {
        self.first_merge_base(first, &[other])
    }

    pub fn first_merge_base(&mut self, first: Id<H>, others: &[Id<H>]) -> Result<Option<Id<H>>> {
        Ok(self.bases(first, others, true)?.first().copied())
    }

    /// The caller supplies the oldest old tip followed by the new tips from the reflog,
    /// omitting entries that no longer resolve to commits.
    pub fn fork_point(&mut self, tip: Id<H>, current: Id<H>, reflog: &[Id<H>]) -> Result<Option<Id<H>>> {
        let candidates = if reflog.is_empty() { std::slice::from_ref(&current) } else { reflog };
        let bases = self.merge_bases(tip, candidates)?;
        Ok(match bases.as_slice() {
            [base] if candidates.contains(base) => Some(*base),
            _ => None,
        })
    }

    pub fn octopus(&mut self, tips: &[Id<H>]) -> Result<Vec<Id<H>>> {
        let (&first, rest) = tips.split_first().ok_or_else(|| Error::invalid("octopus needs a commit"))?;
        let mut bases = self.merge_bases(first, &[])?;
        for &tip in rest {
            if bases.is_empty() {
                break;
            }
            bases = self.merge_bases(tip, &bases)?;
        }
        Ok(bases)
    }

    pub fn ahead_behind(&mut self, tip: Id<H>, upstream: Id<H>) -> Result<Counts> {
        if tip == upstream {
            let pos = self.position(tip)?;
            self.get(pos)?;
            return Ok(Counts::default());
        }
        if !self.graph().is_some_and(crate::Graph::has_generations) {
            // Git counts the sides of a symmetric difference, not the
            // ancestry behind its merge bases.
            let before = self.object_reads();
            let bases = self.merge_bases(tip, &[upstream])?;
            let start_order =
                bases.iter().copied().chain([tip, upstream]).map(|id| self.position(id)).collect::<Result<_>>()?;
            let opts = crate::Options { start_order, ..Default::default() };
            let selected = self.limit(&[tip, upstream], &bases, &[tip], &opts)?;
            let mut counts = Counts::default();
            for pos in selected.rows {
                if !selected.excluded.contains(&pos) {
                    if selected.left.contains(&pos) {
                        counts.ahead += 1;
                    } else {
                        counts.behind += 1;
                    }
                }
            }
            fori_core::trace::number("ahead-behind", "commit_reads", self.object_reads() - before);
            return Ok(counts);
        }
        Ok(self.paint(tip, &[upstream], Goal::Counts)?.marks.counts())
    }
}
