//! Git builtin/rev-list.c prints the oidset in slot order, not object name order.
//! Model Git khash.h's probing and in-place resize with sparse, ordered slots.

use fori_core::{HashKind, Id};
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct Omitted<H: HashKind> {
    buckets: usize,
    // A removed ID leaves a tombstone until the next resize.
    slots: BTreeMap<usize, Option<Id<H>>>,
    live: usize,
    overflow: BTreeSet<Id<H>>,
}

impl<H: HashKind> Omitted<H> {
    pub(super) fn new() -> Self {
        Self { buckets: 16 * 1024, slots: BTreeMap::new(), live: 0, overflow: BTreeSet::new() }
    }

    // Git list-objects-filter.c starts each combine subfilter with an unsized oidset.
    pub(super) fn subfilter() -> Self {
        Self { buckets: 4, ..Self::new() }
    }

    fn position(&self, id: &Id<H>) -> Option<usize> {
        let hash = u32::from_ne_bytes(*id.as_bytes().first_chunk().expect("object ID"));
        let mask = self.buckets - 1;
        let mut pos = hash as usize & mask;
        let mut deleted = None;
        // shortcut: bound collision work; after 128 probes use sorted overflow until the next resize.
        for step in 1..=128 {
            match self.slots.get(&pos) {
                None => return Some(deleted.unwrap_or(pos)),
                Some(None) => deleted = Some(pos),
                Some(Some(key)) if key == id => return Some(pos),
                Some(Some(_)) => (),
            }
            pos = pos.wrapping_add(step) & mask;
        }
        None
    }

    pub(super) fn contains(&self, id: &Id<H>) -> bool {
        match self.position(id) {
            Some(pos) => self.slots.get(&pos) == Some(&Some(*id)),
            None => self.overflow.contains(id),
        }
    }

    pub(super) fn remove(&mut self, id: &Id<H>) {
        if let Some(pos) = self.position(id) {
            if let Some(slot) = self.slots.get_mut(&pos)
                && slot.take().is_some()
            {
                self.live -= 1;
            }
        } else {
            self.overflow.remove(id);
        }
    }

    fn place(&mut self, id: Id<H>) -> Option<usize> {
        let Some(pos) = self.position(&id) else {
            self.overflow.insert(id);
            return None;
        };
        if self.slots.insert(pos, Some(id)).flatten().is_none() {
            self.live += 1;
        }
        Some(pos)
    }

    pub(super) fn insert(&mut self, id: Id<H>) {
        if self.slots.len() + self.overflow.len() >= (self.buckets * 77 + 50) / 100 {
            if self.live + self.overflow.len() >= self.buckets / 2 {
                self.buckets *= 2;
            }
            self.live = 0;
            let mut old = std::mem::take(&mut self.slots);
            let extra = std::mem::take(&mut self.overflow);
            while let Some((_, mut next)) = old.pop_first() {
                // A key landing on an unvisited old slot displaces that key immediately.
                while let Some(key) = next {
                    next = self.place(key).and_then(|pos| old.remove(&pos)).flatten();
                }
            }
            for key in extra {
                self.place(key);
            }
        }
        self.place(id);
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &Id<H>> {
        self.slots.values().flatten().chain(&self.overflow)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fori_core::Sha1;

    fn id(n: u32) -> Id<Sha1> {
        let mut bytes = [0; 20];
        bytes[..4].copy_from_slice(&n.to_ne_bytes());
        Id::from_bytes(&bytes).unwrap()
    }

    #[test]
    fn growth_visits_displaced_keys_before_the_next_slot() {
        let mut set = Omitted { buckets: 8, ..Omitted::new() };
        for n in [0, 1, 2, 6, 22, 23, 15] {
            set.insert(id(n));
        }
        assert_eq!(set.buckets, 16);
        assert!(set.iter().copied().eq([0, 1, 2, 22, 23, 6, 15].map(id)));
    }

    #[test]
    fn duplicates_probe_past_deletions_and_new_keys_reuse_the_last_hole() {
        let mut set = Omitted { buckets: 16, ..Omitted::new() };
        for n in [0, 16, 32, 48] {
            set.insert(id(n));
        }
        set.remove(&id(0));
        set.remove(&id(32));
        set.insert(id(48));
        set.insert(id(64));
        assert!(set.iter().copied().eq([16, 64, 48].map(id)));
        assert_eq!(set.live, 3);
    }

    #[test]
    fn long_collision_chains_preserve_membership() {
        let mut set = Omitted::new();
        for n in 0..150 {
            set.insert(id(n << 14));
        }
        for n in 0..150 {
            let key = id(n << 14);
            assert!(set.contains(&key));
            set.remove(&key);
            assert!(!set.contains(&key));
        }
        assert_eq!(set.iter().count(), 0);
    }
}
