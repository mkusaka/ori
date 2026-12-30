//! Git's insertion-only oidset traversal order, not a general membership test.

#[derive(Clone, Copy)]
pub(crate) struct Link {
    hash: u32,
    index: u32,
}

impl Link {
    pub(crate) fn new(index: usize, bytes: &[u8]) -> Option<Self> {
        Some(Self { hash: u32::from_ne_bytes(*bytes.first_chunk()?), index: index.try_into().ok()? })
    }
}

/// Reproduce Git's oidset iteration using the caller's existing object table.
/// Each distinct object ID must have a distinct, stable row. The row, not
/// the prefix used for placement, identifies duplicates.
#[derive(Default)]
pub struct OidSetOrder {
    slots: Vec<Option<Link>>,
    used: usize,
}

impl OidSetOrder {
    /// Feed every insertion in order, including duplicates, with raw ID bytes.
    /// Consumes the old layout: a short ID, oversized row, arithmetic overflow
    /// or exhausted probe bound must not expose a partially relocated set.
    pub fn insert(mut self, index: usize, bytes: &[u8]) -> Option<Self> {
        self.insert_link(Link::new(index, bytes)?)?;
        Some(self)
    }

    /// Yield each occupied row once, in ascending slot order.
    pub fn rows(self) -> impl Iterator<Item = usize> {
        self.slots.into_iter().flatten().map(|link| link.index as usize)
    }

    // Bound work on untrusted inputs. Equal prefixes need not mean equal IDs.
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

    pub(crate) fn insert_link(&mut self, link: Link) -> Option<()> {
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
}

#[cfg(test)]
mod tests {
    use super::OidSetOrder;

    #[test]
    fn duplicate_at_capacity_moves_displaced_links_immediately() {
        let mut order = OidSetOrder::default();
        for (row, prefix) in [(0, 2_u32), (1, 2), (2, 3)] {
            order = order.insert(row, &prefix.to_ne_bytes()).expect("initial placement");
        }
        assert_eq!(order.slots.len(), 4);
        // Moving row 2 from bucket 0 to 3 displaces row 1 ahead of row 0.
        order = order.insert(0, &2_u32.to_ne_bytes()).expect("duplicate at capacity");
        assert_eq!(order.slots.len(), 8);
        assert_eq!(order.rows().collect::<Vec<_>>(), [1, 2, 0]);
    }

    #[test]
    fn repeated_prefix_work_is_bounded() {
        let mut order = OidSetOrder::default();
        for row in 0..64 {
            order = order.insert(row, &[0; 4]).expect("within probe bound");
        }
        assert!(order.insert(64, &[0; 4]).is_none());
    }

    #[test]
    fn sparse_rows_are_not_slot_numbers() {
        let mut order = OidSetOrder::default();
        assert!(OidSetOrder::default().rows().next().is_none());
        for row in [u32::MAX as usize, 9, 9, 0, 9] {
            order = order.insert(row, &[0; 4]).expect("same prefix, stable row");
        }
        assert_eq!(order.rows().collect::<Vec<_>>(), [u32::MAX as usize, 9, 0]);
        assert!(OidSetOrder::default().insert(0, &[0; 3]).is_none());
        if let Some(large) = (u32::MAX as usize).checked_add(1) {
            assert!(OidSetOrder::default().insert(large, &[0; 4]).is_none());
        }
    }
}
