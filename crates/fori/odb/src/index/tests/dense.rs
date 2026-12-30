use super::*;
use std::sync::atomic::Ordering;

const ROWS: usize = 4096;
const FIRST: usize = 1032;

// Every pair shares its bucket. Vary the first differing byte across
// both sides of the word boundary, with the remaining bytes reversed.
fn pair<H: HashKind>(row: usize) -> Result<Id<H>> {
    let mut bytes = H::Bytes::default();
    let raw = bytes.as_mut();
    raw[..2].copy_from_slice(&(((row / 2) * 32) as u16).to_be_bytes());
    let split = 2 + (row / 2) % (H::LEN - 2);
    let (byte, fill) = if row.is_multiple_of(2) { (127, 255) } else { (128, 0) };
    raw[split] = byte;
    raw[split + 1..].fill(fill);
    Id::from_bytes(raw).ok_or_else(invalid)
}

fn image<H: HashKind>(word: impl Fn(usize) -> u32, large: &[u64]) -> Result<Vec<u8>> {
    let mut data = b"\xfftOc\0\0\0\x02".to_vec();
    for bucket in 1..=256u32 {
        data.extend_from_slice(&(bucket * 16).to_be_bytes());
    }
    for row in 0..ROWS {
        data.extend_from_slice(pair::<H>(row)?.as_bytes());
    }
    // The CRC column must not be mistaken for the small offsets.
    data.resize(data.len() + ROWS * 4, 0xff);
    for row in 0..ROWS {
        data.extend_from_slice(&word(row).to_be_bytes());
    }
    for &offset in large {
        data.extend_from_slice(&offset.to_be_bytes());
    }
    checksum::<H>(&mut data);
    Ok(data)
}

#[test]
fn dense_words_follow_request_order_and_large_slot_indirection() -> Test {
    fn check<H: HashKind>() -> Test {
        let large = [1 << 33, u64::MAX, 1 << 63];
        let word = |row| match row {
            0 => 0x8000_0002,
            1 => 0x7fff_ffff,
            1023 => 0x8000_0000,
            4094 => 0x8000_0002,
            4095 => 0x8000_0001,
            _ => 12 + row as u32,
        };
        let index = Index::<H>::parse(PathBuf::new(), image::<H>(word, &large)?)?;
        index.verify_names()?;
        let data = index.bytes.all()?;
        let (at, words) = index.offset_words(data).ok_or_else(invalid)?;
        assert_eq!(at, FIRST + ROWS * (H::LEN + 4));
        assert_eq!(words.len(), ROWS);
        assert_eq!(words.as_flattened().as_ptr(), data[at..].as_ptr());
        let end = at + ROWS * 4;
        assert!(index.offset_words(&data[..end - 1]).is_none());
        assert_eq!(index.offset_words(&data[..end]), Some((at, words)));
        let mut requests = Vec::new();
        let mut expected = vec![999];
        for i in 0..ROWS + 2 {
            let row = i * 73 % ROWS;
            requests.push(pair::<H>(row)?);
            let value = match row {
                0 | 4094 => 1 << 63,
                1 => 0x7fff_ffff,
                1023 => 1 << 33,
                4095 => u64::MAX,
                _ => 12 + row as u64,
            };
            expected.push(value);
        }
        let mut actual = vec![999];
        assert_eq!(index.boundary_offsets(&requests, &mut actual)?, Some((ROWS, requests.len())));
        assert_eq!(index.searches.load(Ordering::Relaxed), 0);
        assert_eq!(actual, expected);
        for (id, &offset) in requests.iter().zip(&actual[1..]) {
            assert_eq!(index.find(id)?, Some(offset));
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn bad_large_slots_fail_only_at_the_requested_row() -> Test {
    fn check<H: HashKind>() -> Test {
        for bad in [0x8000_0001, 0x8000_0002, u32::MAX] {
            let data = image::<H>(|i| if i == ROWS - 1 { bad } else { 12 }, &[1 << 35])?;
            let index = Index::<H>::parse(PathBuf::new(), data)?;
            let mut requests = vec![pair::<H>(0)?; ROWS / 2];
            let mut actual = Vec::new();
            assert_eq!(index.boundary_offsets(&requests, &mut actual)?, Some((ROWS, requests.len())));
            assert_eq!(actual, vec![12; requests.len()]);
            let broken = pair::<H>(ROWS - 1)?;
            let scalar = index.find(&broken).expect_err("bad large slot");
            requests[3] = broken;
            actual.clear();
            let err = index.boundary_offsets(&requests, &mut actual).expect_err("invalid direct offset");
            assert_eq!(err.to_string(), scalar.to_string());
            assert_eq!(actual, [12; 3]);
            // A missing name before the broken slot still terminates the batch.
            requests[1] = Id::null();
            actual.clear();
            assert_eq!(index.boundary_offsets(&requests, &mut actual)?, None);
            assert_eq!(actual, [12]);
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn checksum_bytes_never_supply_a_missing_large_offset() -> Test {
    fn check<H: HashKind>() -> Test {
        let data = image::<H>(|i| if i == 0 { 0x8000_0000 } else { 0x7fff_ffff }, &[])?;
        let index = Index::<H>::parse(PathBuf::new(), data)?;
        index.verify_checksum()?;
        let mut requests = vec![pair::<H>(1)?; ROWS / 2];
        requests.push(pair::<H>(0)?);
        let mut actual = vec![99];
        let err = index.boundary_offsets(&requests, &mut actual).expect_err("large table absent");
        assert_eq!(err.to_string(), invalid().to_string());
        assert_eq!(index.searches.load(Ordering::Relaxed), 0);
        assert_eq!(actual.len(), ROWS / 2 + 1);
        assert_eq!(actual[0], 99);
        assert!(actual[1..].iter().all(|&off| off == 0x7fff_ffff));
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn disorder_in_either_word_or_suffix_disables_the_whole_shortcut() -> Test {
    fn check<H: HashKind>() -> Test {
        let data = image::<H>(|i| i as u32 + 12, &[])?;
        let requests = vec![pair::<H>(0)?; ROWS / 2];
        for split in [2, 7, 8, H::LEN - 1] {
            let row = (0..ROWS / 2).rev().find(|i| 2 + i % (H::LEN - 2) == split).ok_or_else(invalid)? * 2;
            let at = FIRST + row * H::LEN;
            for byte in [0, split] {
                let mut corrupt = data.clone();
                if byte == 0 {
                    corrupt[at] ^= 1;
                } else {
                    corrupt.swap(at + byte, at + H::LEN + byte);
                }
                let index = Index::<H>::parse(PathBuf::new(), corrupt)?;
                assert!(index.verify_names().is_err());
                let mut actual = Vec::new();
                assert_eq!(index.boundary_offsets(&requests, &mut actual)?, Some((0, 0)));
                assert_eq!(index.searches.load(Ordering::Relaxed), requests.len());
                assert_eq!(actual, vec![12; requests.len()]);
            }
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}
