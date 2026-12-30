use super::*;

#[test]
fn physical_bounds_match_every_sorted_position_and_gap() {
    for count in 0..=65 {
        let order: Vec<_> = (0..count).map(|rank| (2 * rank as u64 + 1, count - rank - 1)).collect();
        for pos in 0..=2 * count as u64 + 1 {
            let mut seen = [false; 65];
            let got = locate(count, pos, |i| {
                assert!(!std::mem::replace(&mut seen[i], true), "duplicate rank {i} in {count} for {pos}");
                Ok(order[i])
            });
            assert_eq!(got.ok(), Index::<fori_core::Sha1>::position(&order, pos).ok());
        }
    }
    let order = [(0, 2), (1, 0), (u64::MAX, 1)];
    for pos in [0, 1, 2, u64::MAX - 1, u64::MAX] {
        assert_eq!(
            locate(order.len(), pos, |i| Ok(order[i])).ok(),
            Index::<fori_core::Sha1>::position(&order, pos).ok()
        );
    }
}

#[test]
fn physical_bounds_preserve_local_validation_on_unsorted_rows() {
    // The paged path checks the two neighbours of its first hit, not the
    // ordering of every remote page. Model the original search independently.
    for count in 1..=7 {
        for mut encoding in 0..3usize.pow(count as u32) {
            let mut offsets = [0; 7];
            for offset in &mut offsets[..count] {
                *offset = (encoding % 3) as u64;
                encoding /= 3;
            }
            let offsets = &offsets[..count];
            for pos in 0..=2 {
                let mut candidates = 0..count;
                let expected = loop {
                    if candidates.is_empty() {
                        break None;
                    }
                    let mid = candidates.start + candidates.len() / 2;
                    if offsets[mid] < pos {
                        candidates.start = mid + 1;
                    } else if offsets[mid] > pos {
                        candidates.end = mid;
                    } else {
                        let next = offsets.get(mid + 1).copied();
                        let valid = (mid == 0 || offsets[mid - 1] < pos) && next.is_none_or(|end| end > pos);
                        break valid.then_some((mid, next));
                    }
                };
                let got = locate(count, pos, |i| Ok((offsets[i], i)));
                assert_eq!(got.ok(), expected, "{offsets:?} {pos}");
            }
        }
    }
}

#[test]
fn missing_probe_or_neighbour_never_supplies_a_position() -> Result<()> {
    for rank in 0..17 {
        let pos = rank as u64 * 10;
        let mut probes = Vec::new();
        locate(17, pos, |i| {
            probes.push(i);
            Ok((i as u64 * 10, i))
        })?;
        for failed in probes {
            let mut stopped = false;
            let result = locate(17, pos, |i| {
                assert!(!stopped);
                if i == failed {
                    stopped = true;
                    return Err(Error::corrupt("unreadable offset"));
                }
                Ok((i as u64 * 10, i))
            });
            assert!(matches!(result.map_err(|e| e.to_string()), Err(message) if message.contains("unreadable offset")));
        }
    }
    Ok(())
}
