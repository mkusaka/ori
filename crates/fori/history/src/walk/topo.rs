//! Generation-ordered exploration is distinct from first-parent indegrees.
use super::{History, Options, Order, Position};
use fori_core::{HashKind, Id, Reason, Result};
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap, HashSet},
};

type Metadata = HashMap<Position, (u64, u64)>;

// An enqueued side parent may still be unparsed. Its priority changes when
// another edge parses it; compare live keys just as the reference queue does.
#[derive(Default)]
struct Pending {
    heap: Vec<(Position, usize)>,
    seen: HashSet<Position>,
    popped: bool,
}
impl Pending {
    fn key(meta: &Metadata, (pos, serial): (Position, usize)) -> (u64, u64, Reverse<usize>) {
        let (generation, time) = meta.get(&pos).copied().unwrap_or((u64::MAX, 0));
        (generation, time, Reverse(serial))
    }
    fn push(&mut self, pos: Position, meta: &Metadata) {
        if !self.seen.insert(pos) {
            return;
        }
        let item = (pos, self.seen.len());
        if std::mem::take(&mut self.popped) {
            self.sift(item, meta);
            return;
        }
        let mut i = self.heap.len();
        self.heap.push(item);
        while i != 0 {
            let parent = (i - 1) / 2;
            if Self::key(meta, item) <= Self::key(meta, self.heap[parent]) {
                break;
            }
            self.heap[i] = self.heap[parent];
            i = parent;
        }
        self.heap[i] = item;
    }
    fn sift(&mut self, item: (Position, usize), meta: &Metadata) {
        let mut i = 0;
        while 2 * i + 1 < self.heap.len() {
            let mut child = 2 * i + 1;
            if child + 1 < self.heap.len() && Self::key(meta, self.heap[child + 1]) > Self::key(meta, self.heap[child])
            {
                child += 1;
            }
            if Self::key(meta, item) >= Self::key(meta, self.heap[child]) {
                break;
            }
            self.heap[i] = self.heap[child];
            i = child;
        }
        self.heap[i] = item;
    }
    fn pop_to(&mut self, floor: u64, meta: &Metadata) -> Option<Position> {
        // Match the delayed removal in Git's prio-queue: parsing after a
        // pop can change the keys that are compared during the next sift.
        if std::mem::take(&mut self.popped) {
            let last = self.heap.pop()?;
            if !self.heap.is_empty() {
                self.sift(last, meta);
            }
        }
        let head = *self.heap.first()?;
        if Self::key(meta, head).0 < floor {
            return None;
        }
        self.popped = true;
        Some(head.0)
    }
}

#[derive(Default)]
pub(super) struct GraphTopo {
    meta: Metadata,
    added: HashSet<Position>,
    reported: HashSet<Position>,
    excluded: HashSet<Position>,
    explore: Pending,
    indegree: Pending,
    children: HashMap<Position, isize>,
    ready: BinaryHeap<(u64, Reverse<usize>, Position)>,
    serial: usize,
    cutoff: u64,
    stack: Vec<Position>,
}
impl GraphTopo {
    pub(super) fn new<H: HashKind>(
        history: &mut History<'_, H>,
        tips: &[Id<H>],
        negative: &[Id<H>],
        opts: &Options,
    ) -> Result<Self> {
        let mut walk = Self { cutoff: u64::MAX, ..Self::default() };
        for &id in negative {
            walk.excluded.insert(history.position(id)?);
        }
        let mut seeds = Vec::new();
        for pos in history.ordered_starts(tips, negative, opts)? {
            let unseen = !walk.parsed(pos);
            let (generation, time) = walk.parse(history, pos)?;
            if unseen {
                seeds.push((time, pos));
            }
            walk.cutoff = walk.cutoff.min(generation);
        }
        for &(_, pos) in &seeds {
            if walk.excluded.contains(&pos) {
                walk.poison(history, pos, opts.exclude_first_parent)?;
            }
        }
        seeds.sort_by_key(|&(time, _)| Reverse(time));
        for &(_, pos) in &seeds {
            walk.explore.push(pos, &walk.meta);
            walk.indegree.push(pos, &walk.meta);
            walk.children.insert(pos, 1);
        }
        walk.count_to(history, walk.cutoff, opts)?;
        if opts.order == Order::Topo {
            seeds.reverse();
        }
        for (_, pos) in seeds {
            if walk.children.get(&pos) == Some(&1) {
                walk.ready(history, pos, opts.order)?;
            }
        }
        Ok(walk)
    }

    pub(super) fn parsed(&self, pos: Position) -> bool {
        self.meta.contains_key(&pos)
    }

    pub(super) fn reported(&mut self, pos: Position) {
        self.reported.insert(pos);
    }

    fn parse<H: HashKind>(&mut self, history: &mut History<'_, H>, pos: Position) -> Result<(u64, u64)> {
        if let Some(&row) = self.meta.get(&pos) {
            return Ok(row);
        }
        let parsed = history.get(pos)?;
        let row = (parsed.generation, parsed.time);
        self.meta.insert(pos, row);
        Ok(row)
    }
    fn poison<H: HashKind>(&mut self, history: &mut History<'_, H>, pos: Position, first: bool) -> Result<()> {
        if self.reported.contains(&pos) {
            return Ok(());
        }
        let limit = if first { 1 } else { usize::MAX };
        self.stack.extend(history.get(pos)?.parents.iter().take(limit).copied());
        while let Some(parent) = self.stack.pop() {
            if self.excluded.insert(parent) && self.parsed(parent) && !self.reported.contains(&parent) {
                self.stack.extend(history.get(parent)?.parents.iter().take(limit).copied());
            }
        }
        Ok(())
    }
    fn process<H: HashKind>(&mut self, history: &mut History<'_, H>, pos: Position, opts: &Options) -> Result<()> {
        if !self.added.insert(pos) {
            return Ok(());
        }
        let row = history.walk_row(pos)?;
        let excluded = self.excluded.contains(&pos);
        let count = if excluded && !opts.exclude_first_parent { row.parent_count() } else { row.parent_count().min(1) };
        for i in 0..count {
            let parent = row.parents(history)?[i];
            if excluded {
                self.excluded.insert(parent);
            }
            match self.parse(history, parent) {
                Ok(_) => (),
                Err(e) if excluded && matches!(e.reason(), Reason::Missing(_)) => continue,
                Err(e) => return Err(e),
            }
            if excluded {
                self.poison(history, parent, opts.exclude_first_parent)?;
            }
        }
        Ok(())
    }
    fn count_to<H: HashKind>(&mut self, history: &mut History<'_, H>, floor: u64, opts: &Options) -> Result<()> {
        while let Some(pos) = self.indegree.pop_to(floor, &self.meta) {
            let (generation, _) = self.parse(history, pos)?;
            while let Some(row) = self.explore.pop_to(generation, &self.meta) {
                let (_, time) = self.parse(history, row)?;
                if opts.since.is_some_and(|min| time < min) {
                    self.excluded.insert(row);
                }
                self.process(history, row, opts)?;
                if self.excluded.contains(&row) {
                    self.poison(history, row, opts.exclude_first_parent)?;
                }
                // rev-list frees the parent list of each displayed commit.
                // Keep its parsed date, but don't explore those edges later.
                if !self.reported.contains(&row) {
                    for &parent in history.get(row)?.parents {
                        self.explore.push(parent, &self.meta);
                    }
                }
            }
            if !self.reported.contains(&pos)
                && let Some(&parent) = history.get(pos)?.parents.first()
            {
                self.parse(history, parent)?;
                let count = self.children.entry(parent).or_insert(1);
                *count += 1;
                self.indegree.push(parent, &self.meta);
            }
        }
        Ok(())
    }
    fn ready<H: HashKind>(&mut self, history: &mut History<'_, H>, pos: Position, order: Order) -> Result<()> {
        self.serial += 1;
        let key = match order {
            Order::Topo => self.serial as u64,
            Order::AuthorDate => history.author_time(pos)?,
            _ => self.parse(history, pos)?.1,
        };
        self.ready.push((key, Reverse(self.serial), pos));
        Ok(())
    }
    pub(super) fn next<H: HashKind>(
        &mut self,
        history: &mut History<'_, H>,
        opts: &Options,
    ) -> Result<Option<Position>> {
        while let Some((_, _, pos)) = self.ready.pop() {
            self.children.insert(pos, 0);
            if opts.since.is_some_and(|min| self.meta[&pos].1 < min) {
                continue;
            }
            self.process(history, pos, opts)?;
            let parent = history.get(pos)?.parents.iter().copied().find(|p| !self.excluded.contains(p));
            if let Some(parent) = parent {
                let (generation, _) = self.parse(history, parent)?;
                if generation < self.cutoff {
                    self.cutoff = generation;
                    self.count_to(history, generation, opts)?;
                }
                let count = self.children.entry(parent).or_default();
                *count -= 1;
                if *count == 1 {
                    self.ready(history, parent, opts.order)?;
                }
            }
            if !self.excluded.contains(&pos) {
                return Ok(Some(pos));
            }
        }
        Ok(None)
    }
}
