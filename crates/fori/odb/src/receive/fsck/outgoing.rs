//! Git probes outgoing links in oidset slot order. The first miss refreshes
//! its pack list and makes subsequent incoming objects appear marked.

use super::super::{Entry, Item, Resolver};
use fori_core::{HashKind, ObjectKind};
use std::collections::HashMap;

#[derive(Clone, Copy)]
struct Link {
    hash: u32,
    index: u32,
}

#[derive(Default)]
pub(super) struct Order {
    slots: Vec<Option<Link>>,
    used: usize,
    deferred: Vec<(usize, Link)>,
}

impl Order {
    // Bound work on untrusted inputs. If the layout cannot be reproduced,
    // the caller forgoes optional copies, never required external links.
    fn place(&mut self, link: Link) -> Option<usize> {
        let mask = self.slots.len().checked_sub(1)?;
        let mut position = link.hash as usize & mask;
        for step in 1..=64 {
            let slot = self.slots.get_mut(position)?;
            match slot {
                Some(other) if other.index == link.index => return Some(position),
                Some(_) => position = position.wrapping_add(step) & mask,
                None => {
                    *slot = Some(link);
                    self.used += 1;
                    return Some(position);
                }
            }
        }
        None
    }

    // Only defer the probe, not object checks or connectivity callbacks.
    pub(super) fn record(&mut self, index: usize, bytes: &[u8], delta: Option<usize>, count: usize) -> Option<()> {
        let link = Link { hash: u32::from_ne_bytes(*bytes.first_chunk()?), index: index.try_into().ok()? };
        if let Some(key) = delta {
            // Do not let repeated directory entries in a compressed delta
            // turn a small object table into an unbounded edge buffer.
            if self.deferred.len() >= count.saturating_mul(8).max(1024) {
                return None;
            }
            self.deferred.push((key, link));
            Some(())
        } else {
            self.insert(link)
        }
    }

    // Git records whole objects while scanning, then resolves delta families
    // depth first. Use the serial schedule: ref children before offset ones,
    // with wire order for siblings. Worker completion order is not stable.
    pub(super) fn finish<H: HashKind>(&mut self, resolver: &Resolver<'_, H>, items: &[Item<H>]) -> Option<()> {
        if self.deferred.is_empty() {
            return Some(());
        }
        let mut children = HashMap::<usize, Vec<usize>>::new();
        for offset in [true, false] {
            for (key, item) in items.iter().enumerate().rev() {
                if matches!(item.entry, Entry::Whole(_))
                    || matches!(item.entry, Entry::Ofs(_)) != offset
                    || item.resolved?.1 == ObjectKind::Blob
                {
                    continue;
                }
                children.entry(resolver.parent(item)?).or_default().push(key);
            }
        }
        let probes = std::mem::take(&mut self.deferred);
        let mut stack = Vec::new();
        for (root, item) in items.iter().enumerate() {
            if !matches!(item.entry, Entry::Whole(_)) || item.resolved?.1 == ObjectKind::Blob {
                continue;
            }
            if let Some(family) = children.remove(&root) {
                stack.extend(family);
            }
            while let Some(key) = stack.pop() {
                let start = probes.partition_point(|&(source, _)| source < key);
                for &(source, link) in probes.get(start..)? {
                    if source != key {
                        break;
                    }
                    self.insert(link)?;
                }
                if let Some(family) = children.remove(&key) {
                    stack.extend(family);
                }
            }
        }
        children.is_empty().then_some(())
    }

    fn insert(&mut self, link: Link) -> Option<()> {
        // Growth precedes even a duplicate insert. A displaced old occupant
        // moves immediately, not when the scan reaches its original slot.
        if self.used >= (self.slots.len().checked_mul(77)?.checked_add(50)?) / 100 {
            let size = self.slots.len().checked_mul(2)?.max(4);
            let mut old = std::mem::replace(&mut self.slots, vec![None; size]);
            self.used = 0;
            for start in 0..old.len() {
                let mut next = old.get_mut(start)?.take();
                while let Some(link) = next {
                    let position = self.place(link)?;
                    next = old.get_mut(position).and_then(Option::take);
                }
            }
        }
        self.place(link)?;
        Some(())
    }

    pub(super) fn rows(self) -> impl Iterator<Item = usize> {
        self.slots.into_iter().flatten().map(|link| link.index as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::Order;

    #[test]
    fn duplicate_at_capacity_moves_displaced_links_immediately() {
        let mut order = Order::default();
        for (row, prefix) in [(0, 2_u32), (1, 2), (2, 3)] {
            assert!(order.record(row, &prefix.to_ne_bytes(), None, 3).is_some());
        }
        assert_eq!(order.slots.len(), 4);
        // Moving row 2 from bucket 0 to 3 displaces row 1 ahead of row 0.
        assert!(order.record(0, &2_u32.to_ne_bytes(), None, 3).is_some());
        assert_eq!(order.slots.len(), 8);
        assert_eq!(order.rows().collect::<Vec<_>>(), [1, 2, 0]);
    }

    #[test]
    fn repeated_delta_edges_are_bounded_before_replay() {
        let mut order = Order::default();
        for _ in 0..1024 {
            assert!(order.record(0, &[0; 4], Some(1), 2).is_some());
        }
        assert!(order.record(0, &[0; 4], Some(1), 2).is_none());
        assert_eq!(order.deferred.len(), 1024);
        assert!(order.slots.is_empty());
    }

    #[test]
    fn repeated_prefix_work_is_bounded() {
        let mut order = Order::default();
        for row in 0..64 {
            assert!(order.record(row, &[0; 4], None, 65).is_some());
        }
        assert!(order.record(64, &[0; 4], None, 65).is_none());
    }
}
