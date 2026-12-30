use super::*;

#[test]
fn dense_paint_needs_no_hash_table_and_never_crosses_a_gap() {
    let mut marks = Marks::default();
    for i in 0..129 {
        let slot = marks.slot(Position(i));
        assert!(slot.is_none());
        *slot = Some(Mark { side: Side::Left, queued: true });
    }
    assert_eq!(marks.sparse.capacity(), 0);
    assert_eq!(marks.counts(), Counts { ahead: 129, behind: 0 });
    let len = marks.dense.len();
    assert!((129..=160).contains(&len));
    assert!(size_of::<Option<Mark>>() <= 2);
    eprintln!("129 positions: {len} slots, {} bytes, no hash table", len * size_of::<Option<Mark>>());

    for i in [u32::MAX, 4096, len as u32, len as u32 - 1] {
        let slot = marks.slot(Position(i));
        assert!(slot.is_none());
        *slot = Some(Mark { side: Side::Right, queued: false });
    }
    // Filling the intervening blocks cannot shadow an earlier sparse mark.
    for i in len as u32 + 1..4096 {
        *marks.slot(Position(i)) = Some(Mark { side: Side::Older, queued: false });
    }
    assert_eq!(marks.dense.len(), len);
    assert_eq!(marks.counts(), Counts { ahead: 129, behind: 4 });
    for i in [u32::MAX, 4096, len as u32, len as u32 - 1] {
        assert!(matches!(marks.get_mut(Position(i)), Some(Mark { side: Side::Right, queued: false })));
    }
}

#[test]
fn shuffled_updates_match_a_single_position_map() {
    let mut marks = Marks::default();
    let mut expected = std::collections::BTreeMap::new();
    let mut seed = 71u32;
    for step in 0..4096 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let pos = Position(match step {
            0..64 => step,
            64 => u32::MAX,
            _ => (seed >> 8) % 257,
        });
        let side = [Side::Left, Side::Right, Side::Common, Side::Older][(seed >> 30) as usize];
        let queued = seed & 1 == 0;
        let old = expected.insert(pos, (side, queued));
        let slot = marks.slot(pos);
        assert!(slot.map(|m| (m.side, m.queued)) == old);
        *slot = Some(Mark { side, queued });
        if step % 31 == 0 {
            let count = |side| expected.values().filter(|&&(s, _)| s == side).count();
            assert_eq!(marks.counts(), Counts { ahead: count(Side::Left), behind: count(Side::Right) });
        }
    }
    for (pos, (side, queued)) in expected {
        let mark = marks.get_mut(pos).expect("inserted");
        assert!(mark.side == side && mark.queued == queued);
    }
    assert!(marks.get_mut(Position(4096)).is_none());
}
