//! Date-ordered limiting before sorting and output (Git revision.c).
use super::{History, ObjectEdge, Options, Order, Position};
use fori_core::{Error, HashKind, Id, Reason, Result};
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap, HashSet},
};

type Queue = BinaryHeap<(u64, Reverse<usize>, Position)>;
const SLOP: u8 = 5;

pub(crate) struct Limited {
    pub(crate) rows: Vec<Position>,
    pub(crate) excluded: HashSet<Position>,
    pub(crate) left: HashSet<Position>,
}

fn paint<H: HashKind>(
    history: &mut History<'_, H>,
    root: Position,
    first: bool,
    excluded: &mut HashSet<Position>,
    stack: &mut Vec<Position>,
) -> Result<()> {
    if history.loaded(root) {
        stack.extend(history.get(root)?.parents.iter().take(if first { 1 } else { usize::MAX }).copied());
    }
    while let Some(pos) = stack.pop() {
        if excluded.insert(pos) && history.loaded(pos) {
            stack.extend(history.get(pos)?.parents.iter().take(if first { 1 } else { usize::MAX }).copied());
        }
    }
    Ok(())
}

impl<H: HashKind> History<'_, H> {
    pub(super) fn ordered_starts(
        &mut self,
        tips: &[Id<H>],
        negative: &[Id<H>],
        opts: &Options,
    ) -> Result<Vec<Position>> {
        let all = tips.iter().chain(negative).map(|&id| self.position(id)).collect::<Result<Vec<_>>>()?;
        if opts.start_order.is_empty() {
            return Ok(all);
        }
        let mut remaining: HashSet<_> = all.iter().copied().collect();
        Ok(opts.start_order.iter().copied().chain(all).filter(|pos| remaining.remove(pos)).collect())
    }

    /// show-branch's date queue carries one mark per tip. Once only stale
    /// rows are queued, look behind the common frontier only for --more.
    pub fn branch_frontier(&mut self, tips: &[Id<H>], order: Order, mut extra: usize) -> Result<Vec<(Id<H>, u32)>> {
        const OLD: u32 = 1 << 31;
        let before = self.object_reads();
        if tips.len() >= 31 {
            return Err(Error::invalid("too many branch tips"));
        }
        let all = (1 << tips.len()) - 1;
        let mut marks = HashMap::<Position, u32>::new();
        let mut seen = Vec::new();
        let mut queue = Queue::new();
        let mut serial = 0;
        for (i, &id) in tips.iter().enumerate() {
            let pos = self.position(id)?;
            let flags = marks.entry(pos).or_default();
            if *flags == 0 {
                seen.push(pos);
                queue.push((self.get(pos)?.time, Reverse(serial), pos));
                serial += 1;
            }
            *flags |= 1 << i;
        }
        let mut interesting = None;
        while let Some(&(_, _, head)) = queue.peek() {
            if interesting.is_none_or(|p| marks[&p] & OLD != 0) {
                interesting = queue.iter().find_map(|&(_, _, p)| (marks[&p] & OLD == 0).then_some(p));
            }
            if interesting.is_none() && extra == 0 {
                break;
            }
            queue.pop();
            let extending = interesting.is_none();
            if interesting == Some(head) {
                interesting = None;
            }
            let mut flags = marks[&head];
            if flags & all == all {
                flags |= OLD;
            }
            let row = self.walk_row(head)?;
            for i in 0..row.parent_count() {
                let parent = row.parents(self)?[i];
                let old = marks.entry(parent).or_default();
                if *old & flags == flags {
                    continue;
                }
                if *old == 0 {
                    seen.push(parent);
                    if extending {
                        extra = extra.saturating_sub(1);
                    }
                }
                *old |= flags;
                queue.push((self.get(parent)?.time, Reverse(serial), parent));
                serial += 1;
            }
        }
        // The reference prepends discoveries, then stably sorts by date
        // before assigning topo queue ranks.
        seen.reverse();
        let dated = seen.into_iter().map(|pos| Ok((self.get(pos)?.time, pos))).collect::<Result<Vec<_>>>()?;
        let mut dated = dated;
        dated.sort_by_key(|&(time, _)| Reverse(time));
        let rows = self.sort_selected(dated.into_iter().map(|(_, pos)| pos).collect(), order)?;
        fori_core::trace::number("show-branch", "commit_reads", self.object_reads() - before);
        rows.into_iter().map(|pos| Ok((self.id(pos)?, marks[&pos] & all))).collect()
    }

    /// Select incoming commits and the excluded parents at their boundary.
    /// An unreadable excluded commit supplies no tree witness.
    pub fn transfer_range(
        &mut self,
        tips: &[Id<H>],
        negative: &[Id<H>],
    ) -> Result<(Vec<Position>, Vec<ObjectEdge<H>>)> {
        let mut limited = self.limit(tips, negative, &[], &Options::default())?;
        limited.rows.retain(|pos| !limited.excluded.contains(pos));
        let mut boundary = HashSet::new();
        for &tip in tips {
            let pos = self.position(tip)?;
            if limited.excluded.contains(&pos) {
                boundary.insert(pos);
            }
        }
        for &pos in &limited.rows {
            boundary.extend(self.get(pos)?.parents.iter().filter(|p| limited.excluded.contains(p)).copied());
        }
        let edges = boundary
            .into_iter()
            .map(|pos| {
                let id = self.id(pos)?;
                let tree = match self.get(pos) {
                    Ok(row) => Some(row.tree),
                    Err(error) if matches!(error.reason(), Reason::Missing(_)) => None,
                    Err(error) => return Err(error),
                };
                Ok(ObjectEdge { id, tree })
            })
            .collect::<Result<_>>()?;
        Ok((limited.rows, edges))
    }

    pub(crate) fn limit(
        &mut self,
        tips: &[Id<H>],
        negative: &[Id<H>],
        left: &[Id<H>],
        opts: &Options,
    ) -> Result<Limited> {
        let before = self.object_reads();
        let mut out = Limited { rows: Vec::new(), excluded: HashSet::new(), left: HashSet::new() };
        let mut ancestry: HashSet<_> = opts.ancestry_anchors.iter().copied().collect();
        let mut queued = HashSet::new();
        let mut queue = Queue::new();
        let mut stack = Vec::new();
        for &id in negative {
            out.excluded.insert(self.position(id)?);
        }
        for &id in left {
            out.left.insert(self.position(id)?);
        }
        let starts = self.ordered_starts(tips, negative, opts)?;
        // Revision arguments have already been parsed by the reference
        // before prepare_revision_walk propagates exclusions.
        for &pos in &starts {
            self.get(pos)?;
        }
        for pos in starts {
            let time = self.get(pos)?.time;
            if queued.insert(pos) {
                queue.push((time, Reverse(queued.len()), pos));
            }
            if out.excluded.contains(&pos) {
                paint(self, pos, opts.exclude_first_parent, &mut out.excluded, &mut stack)?;
            }
        }
        let mut slop = SLOP;
        let mut last = u64::MAX;
        let mut interesting = None;
        while let Some((time, _, pos)) = queue.pop() {
            if interesting == Some(pos) {
                interesting = None;
            }
            let uninteresting = opts.since.is_some_and(|min| time < min) || out.excluded.contains(&pos);
            if uninteresting {
                out.excluded.insert(pos);
            }
            let row = self.walk_row(pos)?;
            let first = if uninteresting { opts.exclude_first_parent } else { opts.first_parent };
            for i in 0..row.parent_count().min(if first { 1 } else { usize::MAX }) {
                let parent = row.parents(self)?[i];
                if uninteresting {
                    out.excluded.insert(parent);
                } else {
                    if out.left.contains(&pos) {
                        out.left.insert(parent);
                    }
                    if ancestry.contains(&pos) {
                        ancestry.insert(parent);
                    }
                }
                let date = match self.get(parent) {
                    Ok(row) => row.time,
                    Err(e) if uninteresting && matches!(e.reason(), Reason::Missing(_)) => continue,
                    Err(err) => return Err(err),
                };
                if uninteresting {
                    paint(self, parent, opts.exclude_first_parent, &mut out.excluded, &mut stack)?;
                }
                if queued.insert(parent) {
                    queue.push((date, Reverse(queued.len()), parent));
                }
            }
            if uninteresting {
                paint(self, pos, opts.exclude_first_parent, &mut out.excluded, &mut stack)?;
                let Some(&(next, _, _)) = queue.peek() else { break };
                if last <= next {
                    slop = SLOP;
                } else {
                    if interesting.is_none_or(|p| out.excluded.contains(&p)) {
                        interesting = queue.iter().find_map(|&(_, _, p)| (!out.excluded.contains(&p)).then_some(p));
                    }
                    if interesting.is_some() {
                        slop = SLOP;
                    } else {
                        slop -= 1;
                        if slop == 0 {
                            break;
                        }
                    }
                }
            } else if opts.until.is_none_or(|max| time <= max) && opts.since_as_filter.is_none_or(|min| time >= min) {
                last = time;
                out.rows.push(pos);
            }
        }
        if opts.ancestry_path {
            let mut connected = if opts.ancestry_anchors.is_empty() {
                negative.iter().map(|&id| self.position(id)).collect::<Result<HashSet<_>>>()?
            } else {
                opts.ancestry_anchors.iter().copied().collect()
            };
            let mut children = HashMap::<_, Vec<_>>::new();
            for &pos in &out.rows {
                if !out.excluded.contains(&pos) {
                    for &parent in self.get(pos)?.parents {
                        children.entry(parent).or_default().push(pos);
                    }
                }
            }
            stack.extend(connected.iter().copied());
            while let Some(pos) = stack.pop() {
                if let Some(edges) = children.remove(&pos) {
                    stack.extend(edges.into_iter().filter(|&child| connected.insert(child)));
                }
            }
            out.excluded.extend(out.rows.iter().copied().filter(|p| !connected.contains(p) && !ancestry.contains(p)));
        }
        // A commit marked late still participates in the topological sort,
        // but cannot be emitted. Sorting only survivors changes tie order.
        out.rows = self.sort_selected(out.rows, opts.order)?;
        fori_core::trace::number("limit-list", "commit_reads", self.object_reads() - before);
        Ok(out)
    }

    pub(super) fn sort_selected(&mut self, rows: Vec<Position>, order: Order) -> Result<Vec<Position>> {
        if order == Order::Default || rows.len() < 2 {
            return Ok(rows);
        }
        let mut children: HashMap<_, usize> = rows.iter().map(|&pos| (pos, 0)).collect();
        for &pos in &rows {
            for parent in self.get(pos)?.parents {
                if let Some(count) = children.get_mut(parent) {
                    *count += 1;
                }
            }
        }
        let mut queue = Queue::new();
        let mut serial = 0;
        let add = |history: &mut Self, queue: &mut Queue, serial: &mut usize, pos| -> Result<()> {
            *serial += 1;
            let key = match order {
                Order::Topo => *serial as u64,
                Order::AuthorDate => history.author_time(pos)?,
                _ => history.get(pos)?.time,
            };
            queue.push((key, Reverse(*serial), pos));
            Ok(())
        };
        let roots = |pos| children.get(pos) == Some(&0);
        if order == Order::Topo {
            for &pos in rows.iter().rev().filter(|pos| roots(pos)) {
                add(self, &mut queue, &mut serial, pos)?;
            }
        } else {
            for &pos in rows.iter().filter(|pos| roots(pos)) {
                add(self, &mut queue, &mut serial, pos)?;
            }
        }
        let mut sorted = Vec::with_capacity(rows.len());
        while let Some((_, _, pos)) = queue.pop() {
            sorted.push(pos);
            let row = self.walk_row(pos)?;
            for i in 0..row.parent_count() {
                let parent = row.parents(self)?[i];
                if let Some(count) = children.get_mut(&parent) {
                    *count = count.saturating_sub(1);
                    if *count == 0 {
                        add(self, &mut queue, &mut serial, parent)?;
                    }
                }
            }
        }
        if sorted.len() != rows.len() {
            return Err(Error::corrupt("cycle in limited history"));
        }
        Ok(sorted)
    }
}
