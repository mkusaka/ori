use super::*;
use crate::midx::MultiIndex;
use fori_core::{Sha1, Sha256};
use std::fs;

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
    assert_eq!(index.bytes.bytes_read(), first + 4);
    // A neighbor in the next bucket still needs exactly one scalar read.
    let bucket = COUNT / 256;
    let outside = (row / bucket + 1) * bucket;
    assert_eq!(index.id(outside as usize)?, id::<H>(outside)?);
    assert_eq!(index.bytes.bytes_read(), first + 4 + H::LEN);
    assert_eq!(index.crc(row as usize)?, v2.then_some(row));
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
    let midx = Index::encode_multi_pack_index(std::iter::once(&eager), 1, None)?;
    fs::write(dir.join("multi-pack-index"), &midx)?;
    let slots = [crate::pack::Slot::<H>::new(index.path.clone())];
    let multi = MultiIndex::load(&dir, &slots)?.ok_or("missing midx")?;
    assert_eq!(multi.find(&key)?, Some((0, pos)));
    assert!(slots[0].loaded().is_none());
    assert!(multi.bytes_read() < 8192);
    eprintln!(
        "{} v{}: single .idx {first}/{}, .rev {rev_bytes}/{}, MIDX {}/{}, repeated .idx +4",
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
    file.write_all(b"unexpected trailing byte")?;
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
    let fan = Fanout::parse(&counts)?;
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
