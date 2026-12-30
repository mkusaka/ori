use super::*;
use fori_core::{FileMode, TempFile};

// The forward index is paged, while the reverse sidecar fits in memory.
// Rank and name order run in opposite directions. Use large offsets even
// for small ranks to make every redundant offset lookup cost two reads.
fn fixture<H: HashKind>(count: u32, wide: bool) -> Result<(Vec<u8>, Vec<u8>)> {
    let mut raw = b"\xfftOc\0\0\0\x02".to_vec();
    for bucket in 1..=256 {
        raw.extend_from_slice(&(count * bucket / 256).to_be_bytes());
    }
    for row in 0..count {
        let mut name = H::Bytes::default();
        name.as_mut()[0] = (row * 256 / count) as u8;
        name.as_mut()[H::LEN - 4..].copy_from_slice(&row.to_be_bytes());
        raw.extend_from_slice(name.as_ref());
    }
    raw.extend((0..count).flat_map(u32::to_be_bytes));
    for rank in (0..count).rev() {
        let word = if wide { 0x8000_0000 | rank } else { 12 + rank * 13 };
        raw.extend_from_slice(&word.to_be_bytes());
    }
    if wide {
        for rank in 0..count {
            raw.extend_from_slice(&(1u64 << 34 | u64::from(12 + rank * 13)).to_be_bytes());
        }
    }
    checksum::<H>(&mut raw);
    let mut rev = b"RIDX\0\0\0\x01".to_vec();
    rev.extend_from_slice(&(if H::LEN == 20 { 1u32 } else { 2 }).to_be_bytes());
    rev.extend((0..count).rev().flat_map(u32::to_be_bytes));
    checksum::<H>(&mut rev);
    Ok((raw, rev))
}

#[test]
fn only_duplicate_probes_can_skip_an_index_directory() -> Test {
    fn check<H: HashKind>() -> Test {
        let path = std::env::temp_dir();
        let pack = path.join("example.pack");
        assert!(Index::<H>::open_duplicate(pack.clone(), &path)?.is_none());
        assert!(Index::<H>::open(pack, &path).is_err());
        assert!(crate::read_pack_index(&path).is_err_and(|e| e.kind() == std::io::ErrorKind::IsADirectory));
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn paged_physical_search_reads_each_neighbour_at_most_once() -> Test {
    fn check<H: HashKind>(wide: bool) -> Test {
        const N: usize = 2560;
        let (raw, rev) = fixture::<H>(N as u32, wide)?;
        let file = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
        fs::write(file.path(), &raw)?;
        assert_eq!(crate::read_pack_index(file.path())?, raw);
        assert!(Index::<H>::open_duplicate("example.pack".into(), &file.path().join("child")).is_err());
        let index = Index::<H>::open("example.pack".into(), file.path())?.ok_or("missing index")?;
        assert!(!index.resident());
        assert!(index.rev.set(Some(Table::memory(rev))).is_ok());
        let offset = |rank: usize| (if wide { 1u64 << 34 } else { 0 }) + 12 + rank as u64 * 13;
        let mut probes = 0;
        let mut old = 0;
        for rank in [0, 1, 2, 254, 255, 256, 257, 511, 512, 1023, N / 2, N - 3, N - 2, N - 1] {
            let mut visited = Vec::new();
            let (mut lo, mut hi) = (0, N);
            loop {
                let mid = (lo + hi) / 2;
                visited.push(mid);
                match rank.cmp(&mid) {
                    std::cmp::Ordering::Less => hi = mid,
                    std::cmp::Ordering::Greater => lo = mid + 1,
                    std::cmp::Ordering::Equal => break,
                }
            }
            if rank > 0 {
                visited.push(rank - 1);
            }
            if rank + 1 < N {
                visited.push(rank + 1);
            }
            old += visited.len();
            visited.sort_unstable();
            visited.dedup();
            probes += visited.len();
            let before = index.bytes.bytes_read();
            let next = (rank + 1 < N).then(|| offset(rank + 1));
            assert_eq!(index.physical(offset(rank))?, (N - rank - 1, next));
            let read = index.bytes.bytes_read() - before;
            assert_eq!(read, visited.len() * if wide { 12 } else { 4 }, "rank {rank}");
            assert!(index.reverse.get().is_none());
            assert!(index.display_order.get().is_none());
        }
        eprintln!("{} wide={wide}: {old} offset probes -> {probes}", H::FORMAT.name());
        assert!(probes < old);
        assert!(index.physical(offset(1) + 1).is_err());
        assert!(index.physical(0).is_err());
        assert!(index.physical(u64::MAX).is_err());
        assert_eq!(index.reverse()?.len(), N);
        assert_eq!(index.physical(offset(255))?, (N - 256, Some(offset(256))));
        Ok(())
    }
    check::<Sha1>(false)?;
    check::<Sha256>(true)
}
