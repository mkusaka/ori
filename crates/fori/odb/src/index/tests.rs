use super::*;
use crate::midx::MultiIndex;
use fori_core::{Sha1, Sha256};
use std::fs;

mod dense;
mod inline;
mod physical;

type Test = std::result::Result<(), Box<dyn std::error::Error>>;
const COUNT: u32 = 32768;
fn id<H: HashKind>(row: u32) -> Result<Id<H>> {
    let mut bytes = H::Bytes::default();
    bytes.as_mut().get_mut(..2).ok_or_else(invalid)?.copy_from_slice(&((row * 2) as u16).to_be_bytes());
    Id::from_bytes(bytes.as_ref()).ok_or_else(invalid)
}
fn checksum<H: HashKind>(data: &mut Vec<u8>) {
    data.extend_from_slice(Id::<H>::null().as_bytes());
    let mut hash = H::File::default();
    hash.update(data);
    data.extend_from_slice(hash.finish().as_bytes());
}
#[test]
fn resident_index_fanout_uses_the_original_wire_bytes() -> Test {
    fn check<H: HashKind>(v2: bool) -> Test {
        let mut bytes = Vec::new();
        if v2 {
            bytes.extend_from_slice(b"\xfftOc\0\0\0\x02");
        }
        let first = bytes.len();
        let name = |bucket: u8| Id::<H>::from_bytes(&vec![bucket; H::LEN]).ok_or_else(invalid);
        for n in 1..=256u32 {
            bytes.extend_from_slice(&n.to_be_bytes());
        }
        for i in 0..=255u8 {
            if !v2 {
                bytes.extend_from_slice(&(u32::from(i) + 12).to_be_bytes());
            }
            bytes.extend_from_slice(name(i)?.as_bytes());
        }
        if v2 {
            bytes.extend_from_slice(&[0; 1024]);
            for n in 12..268u32 {
                bytes.extend_from_slice(&n.to_be_bytes());
            }
        }
        checksum::<H>(&mut bytes);
        let index = Index::<H>::parse(PathBuf::new(), bytes.clone())?;
        index.verify_checksum()?;
        index.verify_names()?;
        let mut raw = H::Bytes::default();
        raw.as_mut()[0] = 42;
        let misplaced = Id::<H>::from_bytes(raw.as_ref()).ok_or_else(invalid)?;
        let candidates = [name(1)?, misplaced].into_iter().collect();
        let mut marked = std::collections::HashSet::new();
        index.mark_members(&candidates, &mut marked)?;
        assert_eq!(marked, [name(1)?].into_iter().collect());
        let mut malformed = bytes[..bytes.len() - 2 * H::LEN].to_vec();
        malformed[index.first..index.first + H::LEN].copy_from_slice(misplaced.as_bytes());
        checksum::<H>(&mut malformed);
        let broken = Index::<H>::parse(PathBuf::new(), malformed)?;
        assert!(broken.verify_names().is_err());
        broken.mark_members(&candidates, &mut marked)?;
        assert_eq!(marked, candidates);
        for i in 0..=255u8 {
            assert_eq!(index.find(&name(i)?)?, Some(u64::from(i) + 12));
        }
        let extra = index.fan.owned_bytes();
        eprintln!("{} fanout at {first}, {} names, {extra} extra bytes", H::FORMAT.name(), index.count());
        assert_eq!(extra, 0);
        Ok(())
    }
    for version in [false, true] {
        check::<Sha1>(version)?;
        check::<Sha256>(version)?;
    }
    Ok(())
}

fn lookup<H: HashKind>(v2: bool) -> Test {
    let dir = std::env::temp_dir().join(format!("fori-lazy-index-{}-{}-{v2}", std::process::id(), H::FORMAT.name()));
    fs::create_dir(&dir)?;
    let pack = dir.join(format!("pack-{}.pack", Id::<H>::null()));
    fs::write(&pack, [])?;
    let mut raw = Vec::new();
    if v2 {
        raw.extend_from_slice(b"\xfftOc\0\0\0\x02");
    }
    for i in 1..=256u32 {
        raw.extend_from_slice(&(i * (COUNT / 256)).to_be_bytes());
    }
    let offset = |i: u32| 12 + 32 * (COUNT - 1 - i);
    for row in 0..COUNT {
        if !v2 {
            raw.extend_from_slice(&offset(row).to_be_bytes());
        }
        raw.extend_from_slice(id::<H>(row)?.as_bytes());
    }
    if v2 {
        for row in 0..COUNT {
            raw.extend_from_slice(&row.to_be_bytes());
        }
        for row in 0..COUNT {
            raw.extend_from_slice(&offset(row).to_be_bytes());
        }
    }
    checksum::<H>(&mut raw);
    let path = pack.with_extension("idx");
    fs::write(&path, &raw)?;
    let mut rev = b"RIDX\0\0\0\x01".to_vec();
    rev.extend_from_slice(&(if H::LEN == 20 { 1u32 } else { 2 }).to_be_bytes());
    rev.extend((0..COUNT).rev().flat_map(u32::to_be_bytes));
    checksum::<H>(&mut rev);
    fs::write(pack.with_extension("rev"), &rev)?;
    let index = Index::<H>::open(pack.clone(), &path)?.ok_or("missing index")?;
    // Even a long batch can miss immediately. Never promote a cold index
    // to construct the direct table; the first miss needs only one bucket.
    let cold = Index::<H>::open(pack.clone(), &path)?.ok_or("missing index")?;
    let mut absent = H::Bytes::default();
    absent.as_mut()[1] = 1;
    let absent = Id::from_bytes(absent.as_ref()).ok_or_else(invalid)?;
    let mut offsets = Vec::new();
    assert_eq!(cold.boundary_offsets(&vec![absent; COUNT as usize / 2], &mut offsets)?, None);
    assert!(offsets.is_empty());
    assert!(cold.bytes.bytes_read() < 8192);
    let wide = Index::<H>::open(pack.clone(), &path)?.ok_or("missing index")?;
    let prepared = wide.prepare_lookups((0..128).map(Some))?;
    // Both SHA-256 layouts exceed the one-cache limit; keep lazy paging.
    if H::LEN == 32 {
        assert_eq!(prepared, None);
        assert_eq!(wide.bytes.bytes_read(), 1032 + H::LEN);
    } else {
        assert_eq!(prepared, Some(raw.len()));
        assert_eq!(wide.bytes.bytes_read(), 1032 + H::LEN + raw.len());
    }
    let row = 17391;
    let key = id::<H>(row)?;
    let pos = u64::from(offset(row));
    assert_eq!(index.bytes.bytes_read(), 1032 + H::LEN);
    assert_eq!(index.find(&key)?, Some(pos));
    let first = index.bytes.bytes_read();
    assert!(first < 8192);
    // Abbreviation checks read both neighbors of the lower bound.
    for neighbor in [row - 1, row + 1] {
        assert_eq!(index.id(neighbor as usize)?, id::<H>(neighbor)?);
    }
    assert_eq!(index.bytes.bytes_read(), first);
    assert_eq!(index.find(&key)?, Some(pos));
    let repeated = if v2 { 4 } else { 0 };
    assert_eq!(index.bytes.bytes_read(), first + repeated);
    // A neighbor in the next bucket still needs exactly one scalar read.
    let bucket = COUNT / 256;
    let outside = (row / bucket + 1) * bucket;
    assert_eq!(index.id(outside as usize)?, id::<H>(outside)?);
    assert_eq!(index.bytes.bytes_read(), first + repeated + H::LEN);
    assert_eq!(index.crc(row as usize)?, v2.then_some(row));
    if v2 {
        let columns = Index::<H>::open(pack.clone(), &path)?.ok_or("missing index")?;
        assert_eq!(columns.find(&key)?, Some(pos));
        let first = columns.bytes.bytes_read();
        for _ in 1..16 {
            assert_eq!(columns.find(&key)?, Some(pos));
        }
        assert_eq!(columns.bytes.bytes_read(), first + 15 * 4);
        assert_eq!(columns.find(&key)?, Some(pos));
        let warmed = columns.bytes.bytes_read();
        assert_eq!(warmed, first + 15 * 4 + 4 * COUNT as usize);
        assert_eq!(columns.find(&key)?, Some(pos));
        assert_eq!(columns.bytes.bytes_read(), warmed);
        assert!(!columns.resident());

        let clipped = dir.join("clipped.idx");
        fs::write(&clipped, &raw)?;
        let short = Index::<H>::open(pack.clone(), &clipped)?.ok_or("missing clipped index")?;
        for _ in 0..16 {
            assert_eq!(short.find(&key)?, Some(pos));
        }
        let table = short.offsets.ok_or("missing offset table")?;
        fs::OpenOptions::new().write(true).open(&clipped)?.set_len((table + 4 * (row as usize + 1)) as u64)?;
        assert_eq!(short.find(&key)?, Some(pos));
        assert!(matches!(short.offset_column.get(), Some(None)));
    }
    assert_eq!(index.physical(pos)?, (row as usize, Some(pos + 32)));
    let rev_bytes = index.rev.get().and_then(Option::as_ref).ok_or("missing rev")?.bytes_read();
    assert!(rev_bytes < 16384);
    // A successful display lookup must never repair the strict cache.
    let damaged = dir.join("display.pack");
    fs::write(damaged.with_extension("rev"), b"RIDX")?;
    let display = Index::<H>::open(damaged, &path)?.ok_or("missing index")?;
    assert_eq!(display.storage_position(pos, false, Some(|_| ()))?, (row as usize, Some(pos + 32)));
    assert_eq!(display.storage_position(pos + 32, false, Some(|_| ()))?.0, row as usize - 1);
    assert!(display.storage_position(pos, false, None).is_err());
    assert!(display.reverse().is_err());
    let eager = Index::<H>::parse(pack, raw.clone())?;
    eager.verify_names()?;
    eager.check_offset_pointers()?;
    if let Some((at, words)) = eager.offset_words(&raw) {
        let remaining = raw.len() - at - 4 * words.len();
        // The last eight bytes are never an addressable indirect offset.
        for (back, valid) in [(16, true), (8, false), (0, false)] {
            let slot = u32::try_from((remaining - back) / 8)?;
            let mut bytes = raw.clone();
            bytes[at..at + 4].copy_from_slice(&(0x8000_0000 | slot).to_be_bytes());
            let probe = Index::<H>::parse(path.clone(), bytes)?;
            assert_eq!(probe.check_offset_pointers().is_ok(), valid);
            assert!(probe.offset(0).is_err());
        }
    }
    assert_eq!(eager.storage_position(pos, true, None)?, (row as usize, Some(pos + 32)));
    assert!(eager.rev.get().is_none());
    for damage in 0..3 {
        let mut broken = raw.clone();
        broken.truncate(broken.len() - 2 * H::LEN);
        let (first, next) = (eager.first, eager.first + eager.stride);
        match damage {
            0 => broken.copy_within(first..first + H::LEN, next),
            1 => broken.swap(first + 1, next + 1),
            _ => {
                let fan = if v2 { 8 } else { 0 };
                broken.get_mut(fan..fan + 4).ok_or_else(invalid)?.copy_from_slice(&127u32.to_be_bytes());
            }
        }
        checksum::<H>(&mut broken);
        let corrupted = Index::<H>::parse(path.clone(), broken)?;
        corrupted.verify_checksum()?;
        assert!(corrupted.verify_names().is_err());
    }
    let midx = Index::encode_multi_pack_index(std::iter::once(&eager), 1, None, None)?;
    fs::write(dir.join("multi-pack-index"), &midx)?;
    let slots = [crate::pack::Slot::<H>::new(index.path.clone())];
    let multi = MultiIndex::load(&dir, &slots)?.ok_or("missing midx")?;
    assert_eq!(multi.find(&key, false)?, Some((0, pos)));
    assert!(slots[0].loaded().is_none());
    assert!(multi.bytes_read() < 8192);
    eprintln!(
        "{} v{}: single .idx {first}/{}, .rev {rev_bytes}/{}, MIDX {}/{}, repeated .idx +{repeated}",
        H::FORMAT.name(),
        if v2 { 2 } else { 1 },
        raw.len(),
        rev.len(),
        multi.bytes_read(),
        midx.len()
    );
    // Pinned lookups continue to use the original inode after replacement.
    fs::remove_file(&path)?;
    fs::write(&path, b"replacement")?;
    for bucket in 0..64 {
        let key = id::<H>(bucket * 128)?;
        assert_eq!(index.find(&key)?, eager.find(&key)?);
    }
    assert!(index.bytes.bytes_read() >= raw.len());
    index.verify_checksum()?;
    assert_eq!(index.reverse()?, eager.reverse()?);
    fs::remove_dir_all(dir)?;
    Ok(())
}
#[test]
fn dense_boundary_lookups_require_full_names_and_preserve_offsets() -> Test {
    fn check<H: HashKind>(v2: bool) -> Test {
        use std::sync::atomic::Ordering;

        const N: usize = 4096;
        let mut raw = Vec::new();
        if v2 {
            raw.extend_from_slice(b"\xfftOc\0\0\0\x02");
        }
        for bucket in 1..=256u32 {
            raw.extend_from_slice(&(bucket * 16).to_be_bytes());
        }
        // Two names share a prefix and differ only in their last byte.
        let mut names = Vec::new();
        let first = raw.len() + if v2 { 0 } else { 4 };
        for i in 0..N {
            let mut name = vec![0; H::LEN];
            let prefix = ((i / 2) as u16 * 32) | 31;
            name[..2].copy_from_slice(&prefix.to_be_bytes());
            name[H::LEN - 1] = (i % 2) as u8;
            names.push(Id::<H>::from_bytes(&name).ok_or_else(invalid)?);
            if !v2 {
                raw.extend_from_slice(&(12 + i as u32).to_be_bytes());
            }
            raw.extend_from_slice(&name);
        }
        let table = raw.len() + N * 4;
        if v2 {
            raw.resize(table, 0);
            for i in 0..N - 1 {
                raw.extend_from_slice(&(12 + i as u32).to_be_bytes());
            }
            raw.extend_from_slice(&0x8000_0000u32.to_be_bytes());
            raw.extend_from_slice(&(1u64 << 34).to_be_bytes());
        }
        checksum::<H>(&mut raw);
        let index = Index::<H>::parse(PathBuf::new(), raw.clone())?;
        let mut ids: Vec<_> = names.iter().rev().copied().collect();
        ids.push(ids[0]);
        let mut result = vec![7];
        let counts = index.boundary_offsets(&ids, &mut result)?;
        // Both members of every colliding pair must bypass binary search.
        assert_eq!(counts, Some((N, N + 1)));
        assert_eq!(index.searches.load(Ordering::Relaxed), 0);
        let mut expected = vec![7];
        for id in &ids {
            expected.push(index.find(id)?.ok_or_else(invalid)?);
        }
        assert_eq!(result, expected);
        assert_eq!(result[1], if v2 { 1 << 34 } else { 12 + N as u64 - 1 });
        assert_eq!(index.boundary_offsets(&ids[..N / 2 - 1], &mut Vec::new())?, Some((0, 0)));
        assert_eq!(index.boundary_offsets(&ids[..N / 2], &mut Vec::new())?, Some((N, N / 2)));
        eprintln!("{} v{}: {counts:?} for {} requests", H::FORMAT.name(), if v2 { 2 } else { 1 }, ids.len());

        let mut missing = ids[0].as_bytes().to_vec();
        missing[H::LEN - 1] = 2;
        ids[1] = Id::from_bytes(&missing).ok_or_else(invalid)?;
        let mut found = Vec::new();
        assert_eq!(index.boundary_offsets(&ids, &mut found)?, None);
        assert_eq!(found, &expected[1..2]);
        if v2 {
            let mut bad = raw.clone();
            bad[table + N * 4 - 1] = 1;
            let broken = Index::<H>::parse(PathBuf::new(), bad)?;
            assert!(broken.find(&ids[0]).is_err());
            assert!(broken.boundary_offsets(&ids, &mut Vec::new()).is_err());
        }
        // A duplicate must still resolve to the first row, not the last
        // row written to the direct table. A late defect invalidates it all.
        let last = first + (N - 1) * index.stride;
        raw[last + H::LEN - 1] = 0;
        let duplicate = Index::<H>::parse(PathBuf::new(), raw)?;
        let mut found = Vec::new();
        assert_eq!(duplicate.boundary_offsets(&names[..N - 1], &mut found)?, Some((0, 0)));
        assert_eq!(found.last(), Some(&(12 + N as u64 - 2)));
        Ok(())
    }
    for v2 in [false, true] {
        check::<Sha1>(v2)?;
        check::<Sha256>(v2)?;
    }
    Ok(())
}

#[test]
fn boundary_fanout_sizes_follow_the_index_not_the_request_count() -> Test {
    for count in [0, 4095, 65536, usize::MAX] {
        assert!(BoundaryRows::new(count, usize::MAX).is_none());
    }
    for (count, bits) in [
        (4096usize, 13),
        (4097, 14),
        (8192, 14),
        (8193, 15),
        (16384, 15),
        (16385, 16),
        (32768, 16),
        (32769, 16),
        (65535, 16),
    ] {
        let minimum = count.div_ceil(2);
        assert!(BoundaryRows::new(count, minimum - 1).is_none());
        let mut rows = BoundaryRows::new(count, minimum).ok_or("missing fanout")?;
        assert_eq!(rows.ends.len(), 1 << bits);
        assert_eq!(rows.shift, 16 - bits);
        assert_eq!(rows.bucket(&[0, 0]), 0);
        assert_eq!(rows.bucket(&[255, 255]), rows.ends.len() - 1);
        assert!(rows.ends.iter().all(|&end| end == 0));
        rows.record(count - 1, &[255, 255]);
        assert_eq!(rows.ends.last().copied(), Some(u16::try_from(count)?));
        assert_eq!(BoundaryRows::new(count, usize::MAX).ok_or("missing fanout")?.ends.len(), rows.ends.len());
    }
    Ok(())
}

#[test]
fn partial_prefixes_never_substitute_for_a_complete_name() -> Test {
    // Keep the name bytes constant. Only the table width changes which
    // of these eight adjacent 16-bit prefixes share a candidate range.
    for count in [4096, 4097, 8193, 16385] {
        let mut rows = BoundaryRows::new(count, count).ok_or("missing fanout")?;
        let mut data = Vec::new();
        for row in 0..8 {
            let name = [255, 248 + row, 0, 1];
            rows.record(usize::from(row), &name);
            data.extend_from_slice(&name);
            data.extend_from_slice(&[0x55; 4]);
        }
        let width = 1usize << rows.shift;
        for (i, bytes) in data.as_chunks::<8>().0.iter().enumerate() {
            let name = &bytes[..4];
            let expected = (width - i % width <= 4).then_some(i);
            assert_eq!(rows.find(&data, 8, name), expected);
            for byte in 0..name.len() {
                let mut absent = name.to_vec();
                absent[byte] ^= 0x80;
                assert_eq!(rows.find(&data, 8, &absent), None);
            }
        }
        assert_eq!(rows.find(&data[..59], 8, &data[56..60]), None);
    }
    Ok(())
}

#[test]
fn dense_boundary_collisions_have_bounded_probes_and_exact_fallback() -> Test {
    use std::sync::atomic::Ordering;
    fn check<H: HashKind>(v2: bool) -> Test {
        // Different run lengths at the first and last keys and across the
        // fanout byte. In each run only the low bytes distinguish names.
        let runs = [(0u16, 1), (8, 2), (16, 3), (24, 4), (32, 5), (255, 7), (256, 8), (65535, 4066)];
        let mut names = Vec::new();
        let mut fanout = [0u32; 256];
        let mut direct = 0;
        for (prefix, count) in runs {
            direct += count.min(4);
            fanout[usize::from(prefix >> 8)] += u32::try_from(count)?;
            for i in 0..count {
                let mut name = H::Bytes::default();
                name.as_mut()[..2].copy_from_slice(&prefix.to_be_bytes());
                name.as_mut()[H::LEN - 2..].copy_from_slice(&u16::try_from(2 * i)?.to_be_bytes());
                names.push(Id::<H>::from_bytes(name.as_ref()).ok_or_else(invalid)?);
            }
        }
        assert_eq!(names.len(), 4096);
        let mut raw = Vec::new();
        if v2 {
            raw.extend_from_slice(b"\xfftOc\0\0\0\x02");
        }
        let mut total = 0u32;
        for count in fanout {
            total += count;
            raw.extend_from_slice(&total.to_be_bytes());
        }
        let offset = |i: usize| (12 + (i * 73) % 4096) as u32;
        for (i, name) in names.iter().enumerate() {
            if !v2 {
                raw.extend_from_slice(&offset(i).to_be_bytes());
            }
            raw.extend_from_slice(name.as_bytes());
        }
        if v2 {
            raw.resize(raw.len() + 4 * names.len(), 0);
            raw.extend((0..names.len()).flat_map(|i| offset(i).to_be_bytes()));
        }
        checksum::<H>(&mut raw);
        let index = Index::<H>::parse(PathBuf::new(), raw)?;
        let mut offsets = Vec::new();
        assert_eq!(index.boundary_offsets(&names, &mut offsets)?, Some((4096, direct)));
        assert_eq!(index.searches.load(Ordering::Relaxed), 4096 - direct);
        assert!(offsets.iter().enumerate().all(|(i, &pos)| pos == u64::from(offset(i))));
        for row in [0, 1, 5, 14, 21, 22, 30, 4091, 4092, 4095] {
            let mut missing = names[row].as_bytes().to_vec();
            missing[H::LEN - 1] |= 1;
            let mut ids = names.clone();
            ids[1] = Id::from_bytes(&missing).ok_or_else(invalid)?;
            let mut partial = Vec::new();
            assert_eq!(index.boundary_offsets(&ids, &mut partial)?, None);
            assert_eq!(partial, [12]);
        }
        Ok(())
    }
    for v2 in [false, true] {
        check::<Sha1>(v2)?;
        check::<Sha256>(v2)?;
    }
    Ok(())
}

#[test]
fn verify_pinned_pack_ignores_path_replacement_and_cursor() -> Test {
    use fori_core::{FileMode, TempFile};
    use std::io::{Seek, Write};

    let mut file = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let content = b"PACK\0\0\0\x02\0\0\0\0";
    let mut hash = <Sha256 as HashKind>::File::default();
    hash.update(content);
    let id = hash.finish();
    file.write_all(content)?;
    file.write_all(id.as_bytes())?;
    let mut raw = vec![0; 1024];
    raw.extend_from_slice(id.as_bytes());
    let mut hash = <Sha256 as HashKind>::File::default();
    hash.update(&raw);
    raw.extend_from_slice(hash.finish().as_bytes());
    let replacement = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let index = Index::<Sha256>::parse(replacement.path().to_owned(), raw)?;
    let before = file.file_mut().stream_position()?;
    index.verify_file(file.file())?;
    assert!(index.verified.get().is_some());
    index.verify_file(file.file())?;
    assert_eq!(file.file_mut().stream_position()?, before);
    assert!(index.verify_file(replacement.file()).is_err());
    assert!(index.verify_contents().is_err());
    // A refreshed time leaves the checked bytes in place; other bytes do not.
    let checked = PackStamp::from(file.file().metadata()?);
    file.file().set_modified(std::time::UNIX_EPOCH)?;
    assert!(index.same_bytes(&checked, file.file())?);
    let end = checked.size - 32;
    std::os::unix::fs::FileExt::write_all_at(file.file(), &[0; 32], end)?;
    assert!(!index.same_bytes(&checked, file.file())?);
    std::os::unix::fs::FileExt::write_all_at(file.file(), id.as_bytes(), end)?;
    file.write_all(b"unexpected trailing byte")?;
    assert!(!index.same_bytes(&checked, file.file())?);
    assert!(index.verify_file(file.file()).is_err());
    Ok(())
}

#[test]
fn promotion_retries_after_truncation() -> Test {
    let file = fori_core::TempFile::new(&std::env::temp_dir(), fori_core::FileMode::Private)?;
    let bytes = vec![7; 65537];
    fs::write(file.path(), &bytes)?;
    let table = Table::open(file.path())?.ok_or("missing table")?;
    fs::write(file.path(), [1; 16])?;
    assert!(table.all().is_err());
    fs::write(file.path(), &bytes)?;
    assert_eq!(table.all()?, bytes);
    drop(file);
    assert_eq!(table.all()?, bytes);
    assert_eq!(table.bytes_read(), bytes.len());
    Ok(())
}

#[test]
fn prepare_counts_only_distinct_nonempty_required_buckets() -> Test {
    let file = fori_core::TempFile::new(&std::env::temp_dir(), fori_core::FileMode::Private)?;
    let bytes = vec![0; 65537];
    fs::write(file.path(), &bytes)?;
    let table = Table::open(file.path())?.ok_or("missing table")?;
    // Only the last 49 buckets have names, including the 0xff endpoint.
    let counts = (1..=256u32).flat_map(|n| n.saturating_sub(207).to_be_bytes()).collect::<Vec<_>>();
    let fan = Fanout::parse(&table, 0, &counts)?;
    assert_eq!(fan.prepare(&table, (207..255).map(Some))?, None);
    assert_eq!(fan.prepare(&table, (0..96).map(Some))?, None);
    assert_eq!(fan.prepare(&table, (0..128).map(|_| Some(255)))?, None);
    assert_eq!(fan.prepare(&table, (207..=255).map(|b| (b != 220).then_some(b)))?, None);
    // A wide tail beyond the lookahead must not turn a narrow start eager.
    assert_eq!(fan.prepare(&table, (0..=255).map(Some))?, None);
    assert_eq!(table.bytes_read(), 0);
    assert_eq!(fan.prepare(&table, (207..=255).map(Some))?, Some(bytes.len()));
    assert_eq!(fan.prepare(&table, (207..=255).map(Some))?, None);
    assert_eq!(table.bytes_read(), bytes.len());
    Ok(())
}

#[test]
fn incoming_collision_lookup_skips_redundant_bucket_reads() -> Test {
    use fori_core::{FileMode, TempFile, hash_object};

    fn blobs(first: u32, count: u32) -> Result<Vec<u8>> {
        let mut wire = b"PACK\0\0\0\x02".to_vec();
        wire.extend_from_slice(&count.to_be_bytes());
        for i in first..first + count {
            wire.push(0x34);
            let mut state = zlib_rs::Deflate::new(1, true, 15);
            crate::write::compress(&mut state, &i.to_be_bytes(), &mut wire)?;
            crate::write::compress(&mut state, &[], &mut wire)?;
        }
        let mut hash = <Sha1 as HashKind>::File::default();
        hash.update(&wire);
        wire.extend_from_slice(hash.finish().as_bytes());
        Ok(wire)
    }

    let guard = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let root = guard.path().with_extension("objects");
    fs::create_dir(&root)?;
    let store = crate::ObjectStore::<Sha1>::open(&root, &Default::default())?;
    let options = crate::ReceiveOptions::default();
    // Just over the resident cutoff. One incoming object already exists.
    store.receive_pack(blobs(0, 2400)?.as_slice(), &options)?;
    let verified = store.receive(blobs(2399, 128)?.as_slice(), &options)?.verify(&mut &store)?;
    let before = store.indexes(false)?;
    let old = before.iter().next().ok_or("missing existing index")?;
    let size = old.bytes.len();
    let reads = old.bytes.bytes_read();
    assert!(old.bytes.resident());
    let installed = verified.install()?;
    let mut walk = store.reader();
    let header = |n: u32| hash_object::<Sha1>(ObjectKind::Blob, &n.to_be_bytes());
    assert_eq!(walk.stored_header(&header(2400)?)?, (ObjectKind::Blob, 4));
    for n in 0..128 {
        assert_eq!(walk.stored_header(&header(n)?)?, (ObjectKind::Blob, 4));
    }
    let after = store.indexes(false)?;
    let fresh = after.iter().find(|i| i.path == old.path).ok_or("lost existing index")?;
    let walk_reads = fresh.bytes.bytes_read();
    assert!(after.iter().any(|i| i.checksum == installed.checksum));
    assert!(!std::sync::Arc::ptr_eq(&before, &after));
    assert!(fresh.bytes.resident());
    fs::remove_dir_all(root)?;
    eprintln!("index {size} bytes: verification {reads}, refreshed walk {walk_reads}");
    assert_eq!(reads, 1032 + Sha1::LEN + size);
    Ok(())
}

#[test]
fn sparse_and_bulk_index_reads() -> Test {
    lookup::<Sha1>(false)?;
    lookup::<Sha1>(true)?;
    lookup::<Sha256>(false)?;
    lookup::<Sha256>(true)
}
