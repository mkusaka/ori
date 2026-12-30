use super::{Position, Targets, Visited, unique_parents};
use std::collections::{BTreeSet, HashSet};

thread_local! {
    pub(super) static SCANNED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[test]
fn narrow_merge_targets_need_no_hash_table() {
    let mut edges = vec![Position(1), Position(0)];
    let start = edges.len();
    let mut targets = Targets::default();
    for i in 0..256 {
        let p = Position(i % 3);
        assert_eq!(targets.index(&mut edges, start, p), start + p.0 as usize);
    }
    assert_eq!(edges.len(), start + 3);
    eprintln!("256 edges, 3 distinct targets: hash capacity {}", targets.0.capacity());
    assert_eq!(targets.0.capacity(), 0);
}

#[test]
fn merge_target_indexes_stay_absolute_across_growth_and_promotion() {
    let mut edges = Vec::new();
    for width in [0, 1, 2, 7, 8, 9, 10, 65, 129, 2] {
        let start = edges.len();
        let mut targets = Targets::default();
        let mut expected = Vec::new();
        for i in (0..width).chain((0..width).rev()).chain(0..width) {
            let p = Position(u32::MAX - i * 17);
            let relative = expected.iter().position(|&v| v == p).unwrap_or_else(|| {
                expected.push(p);
                expected.len() - 1
            });
            let index = targets.index(&mut edges, start, p);
            assert_eq!(index, start + relative);
            assert_eq!(edges.get(index), Some(&p));
        }
        assert_eq!(edges.get(start..), Some(expected.as_slice()));
        if width > 8 {
            assert_eq!(targets.0.len(), width as usize);
        }
    }
}

#[test]
fn wide_parent_projection_bounds_linear_searches() {
    SCANNED.set(0);
    let mut parents = Vec::new();
    unique_parents(&mut parents, (0..129).map(Position));
    assert_eq!(parents.len(), 129);
    eprintln!("129 distinct parents: {} positions offered to linear searches", SCANNED.get());
    assert!(SCANNED.get() <= 36);
}

#[test]
fn parent_projection_keeps_first_occurrences_and_resets_at_each_row() {
    let mut parents = Vec::new();
    for width in [0, 1, 2, 7, 8, 9, 10, 63, 64, 65, 129, 3, 0] {
        for shift in [0u32, 1, 31, u32::MAX] {
            let candidates: Vec<_> = (0..width)
                .chain((0..width).rev())
                .chain(0..width)
                .map(|i| Position(shift.wrapping_add(i * 17)))
                .collect();
            let mut seen = BTreeSet::new();
            let expected = candidates.iter().copied().filter(|p| seen.insert(*p)).collect::<Vec<_>>();
            unique_parents(&mut parents, candidates.into_iter());
            assert_eq!(parents, expected);
        }
    }
    SCANNED.set(0);
    unique_parents(&mut parents, (0..256).map(|i| Position(i % 3)));
    assert_eq!(parents, [Position(0), Position(1), Position(2)]);
    assert!(SCANNED.get() <= 3 * 256);
}

#[test]
fn active_marks_release_dense_bits_and_sparse_exceptions_independently() {
    let mut active = Visited::default();
    for i in 0..129 {
        assert!(active.insert(Position(i)));
    }
    assert_eq!(active.words.len(), 3);
    assert_eq!(active.sparse.capacity(), 0);
    for i in (0..129).rev() {
        let pos = Position(i);
        assert!(active.contains(pos));
        assert!(active.remove(pos));
        assert!(!active.remove(pos));
        assert!(!active.contains(pos));
        assert_eq!(active.len(), i as usize);
    }
    let mut expected = BTreeSet::new();
    for round in 0..4 {
        for i in 0..512 {
            let pos = Position(match i % 11 {
                0 => u32::MAX,
                1 => 4096,
                _ => (i * 37 + round) % 257,
            });
            assert_eq!(active.contains(pos), expected.contains(&pos));
            if (i + round) % 3 == 0 {
                assert_eq!(active.remove(pos), expected.remove(&pos));
            } else {
                assert_eq!(active.insert(pos), expected.insert(pos));
            }
            assert_eq!(active.len(), expected.len());
        }
    }
    for pos in expected {
        assert!(active.remove(pos));
    }
    assert_eq!(active.len(), 0);
    // Once all sparse exceptions are gone the next adjacent word is safe.
    assert!(active.insert(Position(192)));
    assert!(active.contains(Position(192)));
    assert_eq!(active.sparse.len(), 0);
    let mut seeded = Visited::from(HashSet::from([Position(1), Position(64)]));
    assert!(seeded.remove(Position(1)));
    assert!(!seeded.contains(Position(1)));
    assert!(seeded.contains(Position(64)));
    assert_eq!(seeded.len(), 1);
}
