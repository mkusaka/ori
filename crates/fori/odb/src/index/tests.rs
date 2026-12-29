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
    let row = 17391;
    let key = id::<H>(row)?;
    let pos = u64::from(offset(row));
    assert_eq!(index.bytes.bytes_read(), 1032 + H::LEN);
    assert_eq!(index.find(&key)?, Some(pos));
    let first = index.bytes.bytes_read();
    assert!(first < 8192);
    assert_eq!(index.find(&key)?, Some(pos));
    assert_eq!(index.bytes.bytes_read(), first + 4);
    assert_eq!(index.crc(row as usize)?, v2.then_some(row));
    assert_eq!(index.physical(pos)?, (row as usize, Some(pos + 32)));
    let rev_bytes = index.rev.get().and_then(Option::as_ref).ok_or("missing rev")?.bytes_read();
    assert!(rev_bytes < 16384);
    let eager = Index::<H>::parse(pack, raw.clone())?;
    let midx = Index::encode_multi_pack_index(std::iter::once(&eager), 1, None)?;
    fs::write(dir.join("multi-pack-index"), &midx)?;
    let multi = MultiIndex::load(&dir, std::slice::from_ref(&index))?.ok_or("missing midx")?;
    assert_eq!(multi.find(&key)?, Some((0, pos)));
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
fn sparse_and_bulk_index_reads() -> Test {
    lookup::<Sha1>(false)?;
    lookup::<Sha1>(true)?;
    lookup::<Sha256>(false)?;
    lookup::<Sha256>(true)
}
