use super::*;
use std::os::unix::fs::FileExt;

// Compare actual ordered reads, not the partitioner's estimated cost. Each
// probe consumes a byte like a single-byte whole-object header.
fn reads(offsets: &[u64], ends: &[usize]) -> io::Result<(u64, u64, u64)> {
    let file = File::open(std::env::current_exe()?)?;
    let end = file.metadata()?.len();
    let mut start = 0;
    let (mut calls, mut total, mut largest) = (0, 0, 0);
    for &stop in ends {
        let mut scan = Scan::buffered(&file, end);
        let rows = &offsets[start..stop];
        for (row, &pos) in rows.iter().enumerate() {
            scan.position(pos, &rows[row + 1..]);
            let mut expected = [0];
            file.read_exact_at(&mut expected, pos)?;
            assert_eq!(scan.fill_buf()?.first(), expected.first());
            scan.consume(1);
        }
        calls += scan.calls;
        total += scan.bytes;
        largest = largest.max(scan.bytes);
        start = stop;
    }
    assert_eq!(start, offsets.len());
    Ok((calls, total, largest))
}

const CLUSTER: [u64; 9] = [12, 16012, 32012, 48012, 64012, 66012, 82012, 98012, 110012];

#[test]
fn paired_reads_skip_the_widest_feasible_gap() -> io::Result<()> {
    assert_eq!(plan(CLUSTER[0], &CLUSTER[1..]), (48012, Some(110012)));
    // Forcing the old greedy cut gives the original two read requests.
    let greedy = reads(&CLUSTER, &[5, 9])?;
    let paired = reads(&CLUSTER, &[9])?;
    eprintln!("ordered bytes {} -> {} in {} calls", greedy.1, paired.1, paired.0);
    assert_eq!((greedy.0, greedy.1), (2, 108000 + 2 * PREFIX as u64));
    assert_eq!((paired.0, paired.1), (2, greedy.1 - 14000));
    Ok(())
}

#[test]
fn paired_endpoints_match_all_legal_splits() {
    // Independent greedy endpoints, followed by exhaustive two-span cuts.
    fn greedy(rows: &[u64]) -> usize {
        let mut count = 1;
        while count < rows.len()
            && rows[count] - rows[0] + PREFIX as u64 <= SPAN as u64
            && rows[count] - rows[count - 1] <= MAX_GAP
        {
            count += 1;
        }
        count
    }
    let mut state = 13u64;
    let mut moved = 0;
    for n in 1..=96 {
        for _ in 0..32 {
            let mut rows = vec![12];
            for i in 1..n {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                let step = match state >> 60 {
                    0 => 1,
                    1 => PREFIX as u64 - 1,
                    2 => PREFIX as u64,
                    3 => MAX_GAP,
                    4 => MAX_GAP + 1,
                    _ => 1 + state % MAX_GAP,
                };
                rows.push(rows[i - 1] + step);
            }
            let count = greedy(&rows);
            let last = rows[count - 1];
            let expected = if count == n || !(PREFIX as u64..MAX_GAP).contains(&(rows[count] - last)) {
                (last, None)
            } else {
                let stop = count + greedy(&rows[count..]);
                let cut = (1..=count)
                    .filter(|&at| greedy(&rows[at..stop]) == stop - at)
                    .max_by_key(|&at| rows[at] - rows[at - 1])
                    .expect("greedy split fits");
                moved += usize::from(cut != count);
                (rows[cut - 1], Some(rows[stop - 1]))
            };
            assert_eq!(plan(rows[0], &rows[1..]), expected);
            let shift = u64::MAX - rows[n - 1];
            for pos in &mut rows {
                *pos += shift;
            }
            assert_eq!(plan(rows[0], &rows[1..]), (expected.0 + shift, expected.1.map(|end| end + shift)));
        }
    }
    eprintln!("{moved} improved splits in 3072 layouts");
    assert!(moved > 0);
}

#[test]
fn a_header_in_the_prefix_does_not_force_a_second_span() -> io::Result<()> {
    let mut rows = [12, 16012, 32012, 48012, 64012, 65420, 65547];
    assert_eq!(plan(rows[0], &rows[1..]), (65420, None));
    assert_eq!(reads(&rows, &[rows.len()])?.0, 1);
    rows[6] += 1;
    assert_eq!(plan(rows[0], &rows[1..]), (48012, Some(65548)));
    assert_eq!(reads(&rows, &[rows.len()])?.0, 2);
    Ok(())
}

#[test]
fn continuation_covering_the_next_header_keeps_the_remaining_plan() -> io::Result<()> {
    let file = File::open(std::env::current_exe()?)?;
    let end = 110012 + 31;
    let mut scan = Scan::buffered(&file, end);
    scan.position(CLUSTER[0], &CLUSTER[1..]);
    scan.fill_buf()?;
    scan.position(48012, &CLUSTER[4..]);
    // A long prefix ends just before the next target; its final refill
    // already includes the next header, but not the rest of that span.
    let mut prefix = vec![0; 15999];
    scan.read_exact(&mut prefix)?;
    let calls = scan.calls;
    for (i, &pos) in CLUSTER.iter().enumerate().skip(4) {
        scan.position(pos, &CLUSTER[i + 1..]);
        let mut expected = [0; 31];
        let mut actual = [0; 31];
        file.read_exact_at(&mut expected, pos)?;
        scan.read_exact(&mut actual)?;
        assert_eq!(actual, expected);
        assert_eq!(scan.calls, calls + u64::from(i != 4));
    }
    assert!(scan.fill_buf()?.is_empty());
    Ok(())
}

#[test]
fn shifted_splits_keep_delta_continuations_and_worker_boundaries() -> Result<(), Box<dyn std::error::Error>> {
    use fori_core::{FileMode, Sha1, TempFile};
    let file = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let mut data = vec![0; 240_000];
    let mut offsets = Vec::new();
    let mut expected = Vec::new();
    for base in [0, 120_000] {
        for pos in CLUSTER {
            let at = base + pos;
            offsets.push(at);
            if pos == 48012 {
                // A requested REF delta exactly at the shortened first endpoint.
                // Empty stored blocks carry its size prefix past two refills.
                let mut entry = vec![0x74];
                entry.extend_from_slice(&[0x55; 20]);
                entry.extend_from_slice(b"\x78\x01");
                entry.extend_from_slice(&[0, 0, 0, 255, 255].repeat(900));
                entry.extend_from_slice(b"\x01\x04\0\xfb\xff\x01\x01\x01b\0\x6f\0\x66");
                data[at as usize..][..entry.len()].copy_from_slice(&entry);
                expected.push(Link::Ref(64012));
            } else {
                data[at as usize] = 0x30;
                expected.push(Link::Whole(ObjectKind::Blob));
            }
        }
    }
    file.file().write_all_at(&data, 0)?;
    let parse = || {
        let mut scan = Scan::buffered(file.file(), data.len() as u64);
        let slots = scan.parallel::<Sha1>(&offsets, 2, |id| {
            assert_eq!(id.as_bytes(), &[0x55; 20]);
            Ok(64012)
        })?;
        assert_eq!(scan.calls, 8);
        Ok::<_, Error>(slots.into_iter().map(Slot::unvisited).collect::<Vec<_>>())
    };
    assert_eq!(parse()?, expected);
    for pos in [48012 + 21, 64012, 168012 + 21, 184012] {
        file.file().write_all_at(&[0], pos)?;
        assert!(parse().is_err(), "accepted corruption at {pos}");
        file.file().write_all_at(&[data[pos as usize]], pos)?;
    }
    Ok(())
}

#[test]
fn skewed_ranges_reduce_the_largest_scan_in_either_direction() -> io::Result<()> {
    for reverse in [false, true] {
        let mut pos = 12;
        let offsets: Vec<_> = (0..512)
            .map(|i| {
                let row = if reverse { 511 - i } else { i };
                pos += if row < 128 { 4096 } else { 32 };
                pos
            })
            .collect();
        let old = reads(&offsets, &[128, 256, 384, 512])?;
        let ends = range_ends(&offsets, 4);
        let new = reads(&offsets, &ends)?;
        eprintln!("cuts {ends:?}, (calls, bytes, largest) {old:?} -> {new:?}");
        assert!(new.2 < old.2);
        assert!(new.0 <= old.0 + 3);
        assert!(new.1 <= old.1 + 3 * MAX_GAP);
    }
    Ok(())
}

#[test]
fn cuts_stay_bounded_for_uneven_tails_and_sparse_extremes() {
    let mut state = 5u64;
    let mut checked = 0;
    for n in (1..=300).chain([511, 512, 513, 8192, 8193, 13437, 65535, 65536]) {
        let mut pos = 12;
        let mut offsets = Vec::with_capacity(n);
        for _ in 0..n {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            pos += [1, 32, 128, 1024, MAX_GAP, MAX_GAP + 1, SPAN as u64, 1 << 40][(state >> 61) as usize];
            offsets.push(pos);
        }
        for workers in 1..=MAX_WORKERS {
            let ends = range_ends(&offsets, workers);
            let size = n.div_ceil(workers);
            let mut prev = 0;
            for (slot, &end) in ends[..workers].iter().enumerate() {
                let equal = ((slot + 1) * size).min(n);
                assert!(end.abs_diff(equal) <= size / 8);
                assert!(end <= n && (end > prev || prev == n));
                if n >= 8192 {
                    assert!(end - prev <= size + size / 4);
                    assert!(end - prev >= size - size / 4 - (workers - 1));
                }
                prev = end;
            }
            assert_eq!(prev, n);
            // Only relative distances matter, even beside the largest offset.
            let bias = u64::MAX - pos;
            let high: Vec<_> = offsets.iter().map(|&p| p + bias).collect();
            assert_eq!(range_ends(&high, workers), ends);
            checked += 1;
        }
    }
    assert_eq!(checked, 1232);
}

#[test]
fn evenly_spaced_headers_do_not_drift_toward_one_worker() {
    for step in [1, 128, 4096, MAX_GAP, MAX_GAP + 1, 1 << 48] {
        let offsets: Vec<_> = (0..512).map(|i| 12 + i * step).collect();
        assert_eq!(range_ends(&offsets, 4), [128, 256, 384, 512]);
    }
}

#[test]
fn variable_ranges_preserve_row_order_and_reject_errors_on_both_sides() -> Result<(), Box<dyn std::error::Error>> {
    use fori_core::{FileMode, Sha1, TempFile};
    let file = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let offsets: Vec<_> = (0..256u64).map(|i| 12 + i * 32 + i.min(128) * 512).collect();
    let cut = range_ends(&offsets, 2)[0];
    assert!(cut < 128);
    let mut data = vec![0; 80_000];
    let mut expected = Vec::new();
    for (i, &pos) in offsets.iter().enumerate() {
        let (byte, kind) = [(0x10, ObjectKind::Commit), (0x30, ObjectKind::Blob), (0x40, ObjectKind::Tag)][i % 3];
        data[pos as usize] = byte;
        expected.push(Link::Whole(kind));
    }
    // Both sides name the same base in the helper's range. Check the
    // target slots and the work merged after the joins.
    let mut compressed = Vec::new();
    let mut state = zlib_rs::Deflate::new(1, true, 15);
    crate::write::compress(&mut state, &[1, 1, 1, b'x'], &mut compressed)?;
    crate::write::compress(&mut state, &[], &mut compressed)?;
    let name = Id::<Sha1>::from_bytes(&[0x55; 20]).ok_or_else(invalid)?;
    for i in [cut - 1, cut] {
        let start = offsets[i] as usize;
        data[start] = 0x74;
        data[start + 1..start + 21].copy_from_slice(name.as_bytes());
        data[start + 21..start + 21 + compressed.len()].copy_from_slice(&compressed);
        expected[i] = Link::Ref(offsets[cut + 1]);
    }
    file.file().write_all_at(&data, 0)?;
    let parse = || {
        let mut scan = Scan::buffered(file.file(), data.len() as u64);
        let work = Work::default();
        scan.work = Some(&work);
        let rows = scan.parallel::<Sha1>(&offsets, 2, |id| {
            assert_eq!(id, &name);
            Ok(offsets[cut + 1])
        })?;
        assert_eq!(work.prefixes.get(), 2);
        Ok::<_, Error>(rows.into_iter().map(Slot::unvisited).collect::<Vec<_>>())
    };
    assert_eq!(parse()?, expected);
    for (i, skip) in [(0, 0), (cut - 1, 21), (cut, 21), (offsets.len() - 1, 0)] {
        let pos = offsets[i] + skip;
        file.file().write_all_at(&[0], pos)?;
        assert!(parse().is_err(), "accepted damaged entry at row {i}");
        file.file().write_all_at(&[data[pos as usize]], pos)?;
    }
    assert_eq!(parse()?, expected);
    Ok(())
}

#[test]
fn nearby_breaks_keep_clusters_intact() -> io::Result<()> {
    let offsets: Vec<_> = (0..512u64).map(|i| 12 + i * 20 + ((i + 5) / 128).min(3) * 32768).collect();
    let old = reads(&offsets, &[128, 256, 384, 512])?;
    let ends = range_ends(&offsets, 4);
    let new = reads(&offsets, &ends)?;
    eprintln!("cluster cuts {ends:?}, (calls, bytes, largest) {old:?} -> {new:?}");
    assert_eq!(ends, [123, 251, 379, 512]);
    assert_eq!((old.0, new.0), (7, 4));
    assert!(new.1 < old.1);
    Ok(())
}
