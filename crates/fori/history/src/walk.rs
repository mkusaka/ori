use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};

use fori_core::{HashKind, Id, Result};

use crate::{History, Position};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Parents {
    #[default]
    Any,
    Merges,
    NonMerges,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Order {
    #[default]
    Default,
    Date,
    AuthorDate,
    Topo,
}

#[derive(Clone, Debug, Default)]
pub struct Options {
    pub order: Order,
    pub first_parent: bool,
    pub reverse: bool,
    pub max_count: Option<usize>,
    pub skip: usize,
    pub since: Option<u64>,
    pub until: Option<u64>,
    pub parents: Parents,
}

pub struct Walk<'h, 'a, H: HashKind> {
    history: &'h mut History<'a, H>,
    options: Options,
    seen: HashSet<Position>,
    queue: BinaryHeap<(u64, Reverse<usize>, Position)>,
    children: HashMap<Position, usize>,
    serial: usize,
    backwards: Vec<Id<H>>,
    finished: bool,
}

impl<'a, H: HashKind> History<'a, H> {
    pub fn walk(&mut self, tips: &[Id<H>], options: Options) -> Result<Walk<'_, 'a, H>> {
        self.excluding(tips, &[], options)
    }

    /// `left...right`, excluding every best common ancestor.
    pub fn symmetric(&mut self, left: Id<H>, right: Id<H>, options: Options) -> Result<Walk<'_, 'a, H>> {
        let bases = self.merge_bases(left, &[right])?;
        self.excluding(&[left, right], &bases, options)
    }

    /// `a..b` is `tips = [b]`, `negative = [a]`, as is `b ^a`.
    pub fn excluding(&mut self, tips: &[Id<H>], negative: &[Id<H>], options: Options) -> Result<Walk<'_, 'a, H>> {
        let seen = self.ancestors(negative, None)?;
        let mut walk = Walk {
            history: self,
            options,
            seen,
            queue: BinaryHeap::new(),
            children: HashMap::new(),
            serial: 0,
            backwards: Vec::new(),
            finished: false,
        };
        for &id in tips {
            let pos = walk.history.position(id)?;
            walk.enqueue(pos)?;
        }
        if walk.options.order != Order::Default && walk.options.max_count != Some(0) {
            walk.prepare_order()?;
        }
        Ok(walk)
    }
}

impl<H: HashKind> Walk<'_, '_, H> {
    fn enqueue(&mut self, pos: Position) -> Result<()> {
        if self.seen.insert(pos) {
            let time = self.history.get(pos)?.time;
            self.queue.push((time, Reverse(self.seen.len()), pos));
        }
        Ok(())
    }

    fn prepare_order(&mut self) -> Result<()> {
        let mut tips = Vec::new();
        while let Some((_, _, pos)) = self.queue.pop() {
            tips.push(pos);
        }
        let mut pending = tips.clone();
        for &pos in &tips {
            self.children.insert(pos, 0);
        }
        while let Some(pos) = pending.pop() {
            let row = self.history.get(pos)?;
            if self.options.since.is_some_and(|min| row.time < min) {
                continue;
            }
            let limit = if self.options.first_parent { 1 } else { usize::MAX };
            for &parent in row.parents.iter().take(limit) {
                if self.seen.insert(parent) {
                    pending.push(parent);
                    self.children.insert(parent, 0);
                }
                if let Some(count) = self.children.get_mut(&parent) {
                    *count = count.saturating_add(1);
                }
            }
        }
        // Topo order uses a stack, except that initial tips keep their date order.
        if self.options.order == Order::Topo {
            tips.reverse();
        }
        for pos in tips {
            if self.children.get(&pos) == Some(&0) {
                self.ready(pos)?;
            }
        }
        Ok(())
    }

    fn ready(&mut self, pos: Position) -> Result<()> {
        let key = match self.options.order {
            Order::Topo => self.serial as u64,
            Order::AuthorDate => self.history.get(pos)?.author,
            Order::Date | Order::Default => self.history.get(pos)?.time,
        };
        self.queue.push((key, Reverse(self.serial), pos));
        self.serial = self.serial.saturating_add(1);
        Ok(())
    }

    fn advance(&mut self) -> Result<Option<Id<H>>> {
        if self.options.max_count == Some(0) {
            return Ok(None);
        }
        while let Some((_, _, pos)) = self.queue.pop() {
            let time = self.history.get(pos)?.time;
            if self.options.since.is_some_and(|min| time < min) {
                continue;
            }
            let count = self.history.get(pos)?.parents.len();
            let follow = if self.options.first_parent { count.min(1) } else { count };
            for i in 0..follow {
                if let Some(&parent) = self.history.get(pos)?.parents.get(i) {
                    if self.options.order == Order::Default {
                        self.enqueue(parent)?;
                    } else if let Some(remaining) = self.children.get_mut(&parent) {
                        *remaining = remaining.saturating_sub(1);
                        if *remaining == 0 {
                            self.ready(parent)?;
                        }
                    }
                }
            }
            if self.options.until.is_some_and(|max| time > max) {
                continue;
            }
            match self.options.parents {
                Parents::Merges if count < 2 => continue,
                Parents::NonMerges if count >= 2 => continue,
                _ => {}
            }
            if self.options.skip != 0 {
                self.options.skip -= 1;
                continue;
            }
            if let Some(limit) = &mut self.options.max_count {
                *limit = limit.saturating_sub(1);
            }
            return self.history.id(pos).map(Some);
        }
        Ok(None)
    }
}

impl<H: HashKind> Iterator for Walk<'_, '_, H> {
    type Item = Result<Id<H>>;

    fn next(&mut self) -> Option<Self::Item> {
        while !self.finished {
            match self.advance() {
                Ok(Some(id)) if self.options.reverse => self.backwards.push(id),
                Ok(Some(id)) => return Some(Ok(id)),
                Ok(None) => self.finished = true,
                Err(error) => {
                    self.finished = true;
                    self.backwards.clear();
                    return Some(Err(error));
                }
            }
        }
        self.backwards.pop().map(Ok)
    }
}
