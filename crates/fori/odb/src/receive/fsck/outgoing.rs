//! Git probes outgoing links in oidset slot order. The first miss refreshes
//! its pack list and makes subsequent incoming objects appear marked.

#[derive(Clone, Copy)]
struct Link {
    hash: u32,
    index: u32,
}

#[derive(Default)]
pub(super) struct Order {
    slots: Vec<Option<Link>>,
    used: usize,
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

    pub(super) fn insert(&mut self, index: usize, bytes: &[u8]) -> Option<()> {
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
        let hash = u32::from_ne_bytes(*bytes.first_chunk()?);
        self.place(Link { hash, index: index.try_into().ok()? })?;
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
            assert!(order.insert(row, &prefix.to_ne_bytes()).is_some());
        }
        assert_eq!(order.slots.len(), 4);
        // Moving row 2 from bucket 0 to 3 displaces row 1 ahead of row 0.
        assert!(order.insert(0, &2_u32.to_ne_bytes()).is_some());
        assert_eq!(order.slots.len(), 8);
        assert_eq!(order.rows().collect::<Vec<_>>(), [1, 2, 0]);
    }

    #[test]
    fn repeated_prefix_work_is_bounded() {
        let mut order = Order::default();
        for row in 0..64 {
            assert!(order.insert(row, &[0; 4]).is_some());
        }
        assert!(order.insert(64, &[0; 4]).is_none());
    }
}
