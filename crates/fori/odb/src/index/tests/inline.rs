use super::*;

// Just beyond the resident limit. Include high offset bits and IDs which
// differ only at the end, so neither can be mistaken for a v2 offset or key.
fn fixture<H: HashKind>(duplicate: bool) -> Result<Vec<u8>> {
    let mut raw = Vec::new();
    for bucket in 1..=256u32 {
        raw.extend_from_slice(&(bucket * 12).to_be_bytes());
    }
    for row in 0..3072u32 {
        raw.extend_from_slice(&(u32::MAX - row).to_be_bytes());
        let key = if duplicate && row % 12 == 6 { row - 1 } else { row };
        raw.extend_from_slice(name::<H>(key)?.as_bytes());
    }
    checksum::<H>(&mut raw);
    Ok(raw)
}

fn name<H: HashKind>(row: u32) -> Result<Id<H>> {
    let mut bytes = H::Bytes::default();
    bytes.as_mut()[0] = (row / 12) as u8;
    bytes.as_mut()[H::LEN - 1] = (row % 12 * 2) as u8;
    Id::from_bytes(bytes.as_ref()).ok_or_else(invalid)
}

#[test]
fn paged_offsets_share_the_name_lookup() -> Test {
    fn check<H: HashKind>() -> Test {
        let file = fori_core::TempFile::new(&std::env::temp_dir(), fori_core::FileMode::Private)?;
        let raw = fixture::<H>(false)?;
        fs::write(file.path(), &raw)?;
        let open = || Index::<H>::open(PathBuf::new(), file.path());
        let index = open()?.ok_or("missing index")?;
        assert!(!index.resident());
        let start = index.bytes.bytes_read();
        let width = H::LEN + 4;
        for (i, bucket) in [0, 128, 255].into_iter().enumerate() {
            let first = bucket * 12;
            let expected = start + (i + 1) * 12 * width;
            // Both orders use the same bucket, including the first offset.
            if i == 1 {
                assert_eq!(index.lower_bound(&name(first)?)?, (first as usize, true));
            }
            for item in (0..12).rev().chain(0..12) {
                let row = first + item;
                let key = name(row)?;
                assert_eq!(index.find(&key)?, Some(u64::from(u32::MAX - row)));
                assert_eq!(index.lower_bound(&key)?, (row as usize, true));
                assert_eq!(index.id(row as usize)?, key);
                assert_eq!(index.bytes.bytes_read(), expected);
            }
            let mut miss = name::<H>(first)?.as_bytes().to_vec();
            miss[H::LEN - 1] = 11;
            let key = Id::from_bytes(&miss).ok_or_else(invalid)?;
            assert_eq!(index.find(&key)?, None);
            assert_eq!(index.lower_bound(&key)?, (first as usize + 6, false));
            assert_eq!(index.bytes.bytes_read(), expected);
        }
        eprintln!("{}: 72 v1 hits, three buckets, {} bytes", H::FORMAT.name(), index.bytes.bytes_read() - start);
        // Evict the first page and then exercise the transition to a full table.
        for bucket in 1..=48 {
            let row = bucket * 12;
            assert_eq!(index.find(&name(row)?)?, Some(u64::from(u32::MAX - row)));
            if bucket == 33 {
                assert!(!index.resident());
                let before = index.bytes.bytes_read();
                assert_eq!(index.find(&name(0)?)?, Some(u64::from(u32::MAX)));
                assert_eq!(index.bytes.bytes_read(), before + 12 * width);
            }
        }
        assert!(index.resident());
        index.verify_names()?;
        index.verify_checksum()?;
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn paged_v2_offsets_still_check_the_large_table() -> Test {
    fn check<H: HashKind>() -> Test {
        let file = fori_core::TempFile::new(&std::env::temp_dir(), fori_core::FileMode::Private)?;
        let mut raw = b"\xfftOc\0\0\0\x02".to_vec();
        for bucket in 1..=256u32 {
            raw.extend_from_slice(&(bucket * 12).to_be_bytes());
        }
        for row in 0..3072 {
            raw.extend_from_slice(name::<H>(row)?.as_bytes());
        }
        raw.extend_from_slice(&[0xff; 3072 * 4]);
        for row in 0..3072u32 {
            let word = match row {
                0 => 0x8000_0000,
                1 => 0x8000_0001,
                _ => 12 + row,
            };
            raw.extend_from_slice(&word.to_be_bytes());
        }
        let large = 1u64 << 42;
        raw.extend_from_slice(&large.to_be_bytes());
        checksum::<H>(&mut raw);
        fs::write(file.path(), &raw)?;
        let index = Index::<H>::open(PathBuf::new(), file.path())?.ok_or("missing v2 index")?;
        assert!(!index.resident());
        let start = index.bytes.bytes_read();
        assert_eq!(index.find(&name(0)?)?, Some(large));
        let first = start + 12 * H::LEN + 4 + 8;
        assert_eq!(index.bytes.bytes_read(), first);
        assert!(index.find(&name(1)?).is_err());
        assert_eq!(index.bytes.bytes_read(), first + 4);
        assert_eq!(index.find(&name(2)?)?, Some(14));
        assert_eq!(index.bytes.bytes_read(), first + 8);
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn paged_duplicate_offsets_follow_the_first_exact_name() -> Test {
    fn check<H: HashKind>() -> Test {
        let file = fori_core::TempFile::new(&std::env::temp_dir(), fori_core::FileMode::Private)?;
        let raw = fixture::<H>(true)?;
        fs::write(file.path(), &raw)?;
        let index = Index::<H>::open(PathBuf::new(), file.path())?.ok_or("missing index")?;
        let eager = Index::<H>::parse(PathBuf::new(), raw)?;
        for row in [5, 17, 3065] {
            let key = name(row)?;
            assert_eq!(index.find(&key)?, Some(u64::from(u32::MAX - row)));
            assert_eq!(index.find(&key)?, eager.find(&key)?);
            assert_eq!(index.find(&name(row + 1)?)?, None);
        }
        assert!(index.verify_names().is_err());
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}
