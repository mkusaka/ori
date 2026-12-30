//! Git probes outgoing links in oidset slot order. The first miss refreshes
//! its pack list and makes subsequent incoming objects appear marked.

use super::super::{Entry, Item, Resolver};
use crate::oidset::{Link, OidSetOrder};
use fori_core::{HashKind, ObjectKind};
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Order {
    order: OidSetOrder,
    deferred: Vec<(usize, Link)>,
}

impl Order {
    // Only defer the probe, not object checks or connectivity callbacks.
    pub(super) fn record(&mut self, index: usize, bytes: &[u8], delta: Option<usize>, count: usize) -> Option<()> {
        let link = Link::new(index, bytes)?;
        if let Some(key) = delta {
            // Do not let repeated directory entries in a compressed delta
            // turn a small object table into an unbounded edge buffer.
            if self.deferred.len() >= count.saturating_mul(8).max(1024) {
                return None;
            }
            self.deferred.push((key, link));
            Some(())
        } else {
            self.order.insert_link(link)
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
                    self.order.insert_link(link)?;
                }
                if let Some(family) = children.remove(&key) {
                    stack.extend(family);
                }
            }
        }
        children.is_empty().then_some(())
    }

    pub(super) fn rows(&self) -> impl Iterator<Item = usize> {
        self.order.rows()
    }
}

#[cfg(test)]
mod tests {
    use super::Order;

    #[test]
    fn repeated_delta_edges_are_bounded_before_replay() {
        let mut order = Order::default();
        for _ in 0..1024 {
            assert!(order.record(0, &[0; 4], Some(1), 2).is_some());
        }
        assert!(order.record(0, &[0; 4], Some(1), 2).is_none());
        assert_eq!(order.deferred.len(), 1024);
        assert!(order.rows().next().is_none());
    }

    #[test]
    fn whole_object_probes_obey_the_shared_bound() {
        let mut order = Order::default();
        for row in 0..64 {
            assert!(order.record(row, &[0; 4], None, 65).is_some());
        }
        assert!(order.record(64, &[0; 4], None, 65).is_none());
    }
}
