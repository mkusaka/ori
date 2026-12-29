use std::collections::HashSet;

/// OFS chains strictly decrease. REF chains can run in either direction.
#[derive(Default)]
pub(super) struct Offsets {
    ordered: Vec<u64>,
    mixed: HashSet<u64>,
}

impl Offsets {
    pub(super) fn clear(&mut self) {
        self.ordered.clear();
        self.mixed.clear();
    }

    pub(super) fn len(&self) -> usize {
        self.ordered.len() + self.mixed.len()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.ordered.is_empty()
    }

    pub(super) fn insert(&mut self, pos: u64) -> bool {
        let offsets = &mut self.ordered;
        let (Some(&first), Some(&last)) = (offsets.first(), offsets.last()) else {
            // Allocate only for deltas. Reuse one small buffer across ordinary chains.
            offsets.reserve(64);
            offsets.push(pos);
            return true;
        };
        if self.mixed.is_empty() && ((first >= last && last > pos) || (first <= last && last < pos)) {
            offsets.push(pos);
            return true;
        }
        // Freeze the sorted prefix at the first turn. A later link can
        // revisit any prefix entry, not just the turning point.
        let duplicate =
            if first > last { offsets.binary_search_by(|probe| pos.cmp(probe)) } else { offsets.binary_search(&pos) };
        duplicate.is_err() && self.mixed.insert(pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monotone_chains_do_not_hash() {
        let mut offsets = Offsets::default();
        for pos in (12..=512).rev() {
            assert!(offsets.insert(pos));
        }
        assert_eq!(offsets.len(), 501);
        assert_eq!(offsets.mixed.capacity(), 0);
        for pos in [12, 512, 225] {
            assert!(!offsets.insert(pos));
        }
        assert_eq!(offsets.mixed.capacity(), 0);
        assert!(offsets.insert(600));
        assert!(!offsets.insert(225));
        assert!(!offsets.insert(600));
        assert_eq!(offsets.len(), 502);
        offsets.clear();
        assert!(offsets.is_empty());
        for pos in 12..=512 {
            assert!(offsets.insert(pos));
        }
        assert!(offsets.mixed.is_empty());
        assert!(!offsets.insert(12));
        assert!(offsets.insert(10));
        assert!(!offsets.insert(511));
    }

    #[test]
    fn turns_and_revisits_match_a_set() {
        let mut offsets = Offsets::default();
        let mut reference = HashSet::new();
        for sequence in 0..4usize.pow(6) {
            offsets.clear();
            reference.clear();
            for shift in (0..12).step_by(2) {
                let pos = [12, 13, 1000, u64::MAX][(sequence >> shift) & 3];
                assert_eq!(offsets.insert(pos), reference.insert(pos));
                assert_eq!(offsets.len(), reference.len());
                assert_eq!(offsets.is_empty(), reference.is_empty());
            }
        }
    }
}
