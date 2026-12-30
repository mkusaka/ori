use crate::Position;
use fori_core::{Error, Result};
use std::collections::HashMap;

// Both child counts and link offsets are bounded by the length of an
// allocated edge vector. Zero is a real count and a real link offset.
const ABSENT: usize = usize::MAX;

#[derive(Default)]
pub(super) struct ChildSlots {
    dense: Vec<usize>,
    sparse: HashMap<Position, usize>,
}

impl ChildSlots {
    pub(super) fn is_empty(&self) -> bool {
        self.dense.is_empty() && self.sparse.is_empty()
    }

    fn insert(&mut self, pos: Position, value: usize) -> usize {
        // Freeze at the first gap, as for Visited. An earlier walk may have
        // interned many unrelated names between the current tips.
        const BLOCK: usize = 32;
        let i = pos.0 as usize;
        if i >= self.dense.len() && i - self.dense.len() < BLOCK && self.sparse.is_empty() {
            self.dense.resize(self.dense.len() + BLOCK, ABSENT);
        }
        match self.dense.get_mut(i) {
            Some(slot) => std::mem::replace(slot, value),
            None => self.sparse.insert(pos, value).unwrap_or(ABSENT),
        }
    }

    pub(super) fn select(&mut self, pos: Position, children: usize) {
        self.insert(pos, children);
    }

    pub(super) fn get(&self, pos: Position) -> Option<usize> {
        self.dense.get(pos.0 as usize).or_else(|| self.sparse.get(&pos)).copied().filter(|&n| n != ABSENT)
    }

    pub(super) fn get_mut(&mut self, pos: Position) -> Option<&mut usize> {
        self.dense.get_mut(pos.0 as usize).or_else(|| self.sparse.get_mut(&pos)).filter(|n| **n != ABSENT)
    }
}

// Git prepends each child. Store links by position rather than allocating a
// vector per parent or copying two full object IDs per edge.
#[derive(Default)]
pub(super) struct ChildEdges {
    heads: ChildSlots,
    links: Vec<(Position, usize)>,
}

impl ChildEdges {
    pub(super) fn prepend(&mut self, parent: Position, child: Position) {
        self.links.push((child, self.heads.insert(parent, self.links.len())));
    }

    pub(super) fn visit(&self, parent: Position, mut visit: impl FnMut(Position) -> Result<()>) -> Result<()> {
        let mut next = self.heads.get(parent).unwrap_or(ABSENT);
        while next != ABSENT {
            let &(child, prior) = self.links.get(next).ok_or_else(|| Error::corrupt("child link"))?;
            visit(child)?;
            next = prior;
        }
        Ok(())
    }
}

#[test]
fn compact_child_links_and_dense_heads() {
    let mut edges = ChildEdges::default();
    for i in 0..129 {
        edges.prepend(Position(i), Position(i + 1));
    }
    let stride = std::mem::size_of_val(edges.links.first().expect("one child"));
    let hashed = edges.heads.sparse.capacity();
    eprintln!("129 children: {stride} bytes per link, hash capacity {hashed}");
    assert_eq!(hashed, 0);
    assert_eq!(edges.heads.dense.len(), 160);
    assert!(stride <= 2 * std::mem::size_of::<usize>());
}

#[test]
fn selection_and_zero_counts_survive_holes_and_distant_positions() {
    let mut slots = ChildSlots::default();
    assert!(slots.is_empty());
    let mut expected = std::collections::BTreeMap::new();
    for i in [31, 0, 32, u32::MAX, 4096, 95, 64].into_iter().chain((0..130).rev()) {
        let count = (i % 2) as usize;
        slots.select(Position(i), count);
        expected.insert(i, count);
        assert!(!slots.is_empty());
        for parent in [0, i, i / 2, 63, 64, 65, 4096, u32::MAX] {
            let pos = Position(parent);
            assert_eq!(slots.get(pos), expected.get(&parent).copied());
            if let Some(n) = slots.get_mut(pos) {
                *n += 1;
            }
            if let Some(n) = expected.get_mut(&parent) {
                *n += 1;
            }
            assert_eq!(slots.get(pos), expected.get(&parent).copied());
        }
    }
    assert_eq!(slots.dense.len(), 64);
    for (i, n) in expected {
        assert_eq!(slots.get(Position(i)), Some(n));
    }
    let mut distant = ChildSlots::default();
    distant.select(Position(u32::MAX), 0);
    assert!(!distant.is_empty());
    assert_eq!(distant.dense.capacity(), 0);
}

#[test]
fn child_chains_keep_link_zero_duplicates_and_errors() -> Result<()> {
    let mut edges = ChildEdges::default();
    for child in [0, 1, 0, 7] {
        edges.prepend(Position(0), Position(child));
        edges.prepend(Position(u32::MAX), Position(child));
    }
    for parent in [Position(0), Position(u32::MAX)] {
        let mut ids = Vec::new();
        edges.visit(parent, |child| {
            ids.push(child.0);
            Ok(())
        })?;
        assert_eq!(ids, [7, 0, 1, 0]);
    }
    edges.visit(Position(1), |_| unreachable!())?;
    edges.links.clear();
    assert!(edges.visit(Position(0), |_| unreachable!()).is_err());
    Ok(())
}
