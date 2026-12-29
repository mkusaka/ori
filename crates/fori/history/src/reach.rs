use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};

use fori_core::{Error, HashKind, Id, Result};

use crate::{History, Position};

#[derive(Clone, Copy, Eq, PartialEq)]
enum Side {
    Left,
    Right,
    Common,
    Older,
}

impl Side {
    fn joined(self, other: Self) -> Self {
        if self == other {
            self
        } else if self == Self::Older || other == Self::Older {
            Self::Older
        } else {
            Self::Common
        }
    }
}

#[derive(Default)]
struct Frontier {
    marks: HashMap<Position, Side>,
    queue: BinaryHeap<(u64, u64, Reverse<usize>, Position)>,
    active: HashSet<Position>,
    serial: usize,
    candidates: Vec<(u64, Position)>,
}

impl Frontier {
    fn add<H: HashKind>(&mut self, history: &mut History<'_, H>, pos: Position, side: Side) -> Result<()> {
        let mark = if let Some(&old) = self.marks.get(&pos) {
            let new = old.joined(side);
            if old == new {
                return Ok(());
            }
            new
        } else {
            side
        };
        self.marks.insert(pos, mark);
        if mark == Side::Older {
            self.active.remove(&pos);
        } else {
            self.active.insert(pos);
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
        let pos = self.position(ancestor)?;
        self.get(pos)?;
        Ok(self.ancestors(&[tip], Some(pos))?.contains(&pos))
    }

    fn paint(&mut self, left: Id<H>, right: &[Id<H>], single: bool) -> Result<Frontier> {
        let ceiling = if self.graph().is_some_and(|g| g.corrected_dates()) { u64::MAX } else { (1 << 30) - 1 };
        let mut f = Frontier::default();
        let start = self.position(left)?;
        f.add(self, start, Side::Left)?;
        for &id in right {
            let pos = self.position(id)?;
            f.add(self, pos, Side::Right)?;
        }
        let mut processed = HashMap::new();
        let mut ordered = true;
        let mut steps = 0usize;
        while let Some((generation, time, _, pos)) = f.queue.pop() {
            ordered &= generation != u64::MAX;
            if ordered && f.active.is_empty() {
                break;
            }
            steps = steps.saturating_add(1);
            f.active.remove(&pos);
            let Some(&side) = f.marks.get(&pos) else { continue };
            // Bad dates can bring us back to a node after its other side arrives.
            if processed.insert(pos, side) == Some(side) {
                continue;
            }
            let inherit = if side == Side::Common {
                f.candidates.push((time, pos));
                if single && generation < ceiling {
                    break;
                }
                Side::Older
            } else {
                side
            };
            for i in 0..self.get(pos)?.parents.len() {
                if let Some(&parent) = self.get(pos)?.parents.get(i) {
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
        let mut f = self.paint(first, others, single)?;
        f.candidates.sort_by_key(|&(time, _)| Reverse(time));
        f.candidates
            .into_iter()
            .filter(|(_, p)| f.marks.get(p) == Some(&Side::Common))
            .map(|(_, p)| self.id(p))
            .collect()
    }

    pub fn merge_base(&mut self, first: Id<H>, other: Id<H>) -> Result<Option<Id<H>>> {
        Ok(self.bases(first, &[other], true)?.first().copied())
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
        let f = self.paint(tip, &[upstream], false)?;
        let ahead = f.marks.values().filter(|&&side| side == Side::Left).count();
        let behind = f.marks.values().filter(|&&side| side == Side::Right).count();
        Ok(Counts { ahead, behind })
    }
}
