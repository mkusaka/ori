use super::*;
use crate::ObjectStore;
use fori_core::{FileMode, HashKind, ObjectKind, Sha1, Sha256, TempFile};

fn check(input: Vec<u64>, expected_radix: bool) {
    let mut expected = input.clone();
    expected.sort_unstable();
    let mut rows = input.clone();
    let used = radix(&mut rows);
    assert_eq!(used, expected_radix);
    if used {
        assert_eq!(rows, expected, "changed the multiplicity of a position");
    } else {
        assert_eq!(rows, input, "fallback received a partially sorted batch");
    }
    expected.dedup();
    let mut actual = input;
    unique(&mut actual);
    assert_eq!(actual, expected);
}

#[test]
fn distances_use_the_full_pack_position_at_every_digit_width() {
    let mut state = 17u64;
    for width in 1..=27 {
        let span = (1u64 << width) - 1;
        let mut rows = vec![span, 0];
        while rows.len() < MIN_ROWS {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            rows.push((state >> 32) & span);
        }
        let eligible = width <= 2 * MAX_BITS;
        check(rows.clone(), eligible);
        // Crossing the 32-bit boundary and ending at the largest possible
        // corrupt offset both require reconstructing an exact u64.
        for base in [u64::from(u32::MAX), u64::MAX - span] {
            check(rows.iter().map(|&n| base + n).collect(), eligible);
        }
    }
}

#[test]
fn stable_scatter_keeps_low_digits_inside_each_high_bucket() {
    // Order the low digits backwards and interleave high digits. A second
    // scatter that walks its input backwards would reverse each group.
    let step = 1u64 << MAX_BITS;
    let mut rows = Vec::new();
    for low in (0..step).rev() {
        for high in [step - 1, 0, step / 2] {
            rows.push(12 + high * step + low);
        }
    }
    check(rows.clone(), true);
    rows.push(12 + step * step);
    check(rows, false);
}

#[test]
fn count_limits_include_repeated_requests_before_deduplication() {
    for n in [0, 1, MIN_ROWS - 1, MIN_ROWS, MIN_ROWS + 1, 65534, 65535, 65536] {
        let eligible = (MIN_ROWS..=65535).contains(&n);
        let ascending = (0..n as u64).map(|i| i + 12).collect::<Vec<_>>();
        check(ascending.clone(), false);
        check(ascending.into_iter().rev().collect(), eligible);
        check(vec![u64::MAX; n], false);
        let mut descending: Vec<_> = (0..n).map(|i| u64::MAX - (i / 2) as u64).collect();
        unique(&mut descending);
        assert_eq!(descending.len(), n.div_ceil(2));
        assert!(descending.windows(2).all(|pair| pair[0] + 1 == pair[1]));
        // Maximal occupancy of one low bucket, then one high bucket.
        for step in [1, 8192] {
            let mut rows = vec![12; n];
            if n >= 2 {
                rows[0] += step;
            }
            check(rows, eligible);
        }
    }
}

#[test]
fn distant_and_invalid_positions_are_never_truncated_or_removed() {
    let mut rows = vec![12; MIN_ROWS];
    rows[..8].copy_from_slice(&[u64::MAX, 11, 12, 1 << 63, 0, 1 << 32, (1 << 32) + 12, 13]);
    check(rows, false);
    let mut local = vec![13; MIN_ROWS];
    local[..5].copy_from_slice(&[12, 0, 11, 13, 1]);
    check(local, true);
}

#[test]
fn deduplication_can_move_a_batch_below_the_worker_threshold() {
    // Repeated incoming edges can straddle the sorting and scan thresholds.
    for distinct in [MIN_ROWS - 1, MIN_ROWS, MIN_ROWS + 1] {
        let mut rows: Vec<_> = (0..distinct as u64).rev().map(|i| 12 + i * 97).collect();
        rows.extend_from_within(0..281);
        let before = rows.len();
        assert!(radix(&mut rows.clone()));
        unique(&mut rows);
        assert_eq!(rows.len(), distinct);
        assert!(rows.windows(2).all(|pair| pair[0] + 97 == pair[1]));
        eprintln!("{before} edges -> {distinct} ordered offsets");
    }
}

#[test]
fn dense_edges_still_check_each_distinct_physical_header() -> Result<(), Box<dyn std::error::Error>> {
    fn verify<H: HashKind>() -> Result<(), Box<dyn std::error::Error>> {
        let guard = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
        let root = guard.path().with_extension("objects");
        std::fs::create_dir(&root)?;
        let store = ObjectStore::<H>::open(&root, &Default::default())?;
        let mut pack = store.open_pack(&Default::default(), 1024)?;
        let mut blobs = Vec::new();
        for n in 0..31u8 {
            blobs.push(pack.append(ObjectKind::Blob, &[n])?);
        }
        let body = [b"100644 file\0".as_slice(), blobs[0].as_bytes()].concat();
        let tree = pack.append(ObjectKind::Tree, &body)?;
        pack.finish(&Default::default())?;
        let mut edges: Vec<_> = blobs.iter().rev().copied().cycle().take(13718).collect();
        assert_eq!(store.packed_blob_headers(&edges)?, Some(blobs.len()));
        let last = edges.last_mut().ok_or("empty edge list")?;
        *last = tree;
        assert_eq!(store.packed_blob_headers(&edges)?, None);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    verify::<Sha1>()?;
    verify::<Sha256>()
}
