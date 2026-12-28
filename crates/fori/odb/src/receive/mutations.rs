use super::scan;
use crate::{index::Index, loose, write::compress};
use fori_core::{FileDigest, HashKind, Id, ObjectKind, Result, Sha1, Sha256, hash_object};
use std::io;
use std::path::Path;
use zlib_rs::Deflate;

fn damaged(src: &[u8], seed: &mut u64) -> Vec<u8> {
    let mut next = || {
        *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        (*seed >> 32) as usize
    };
    let mut bytes = src.to_vec();
    for _ in 0..=next() % 4 {
        let i = next() % bytes.len();
        bytes[i] ^= 1 << (next() % 8);
    }
    match next() % 5 {
        0 => bytes.truncate(next() % bytes.len()),
        1 => bytes.push(next() as u8),
        _ => (),
    }
    bytes
}
fn compressed(data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut z = Deflate::new(1, true, 15);
    compress(&mut z, data, &mut out)?;
    compress(&mut z, &[], &mut out)?;
    Ok(out)
}
fn checksum<H: HashKind>(data: &mut Vec<u8>) -> Id<H> {
    let mut hash = H::File::default();
    hash.update(data);
    let id = hash.finish();
    data.extend_from_slice(id.as_bytes());
    id
}
fn exercise<H: HashKind>() -> Result<()> {
    let data = b"hello world";
    let id = hash_object::<H>(ObjectKind::Blob, data)?;
    let loose = compressed(b"blob 11\0hello world")?;
    let mut pack = b"PACK\0\0\0\x02\0\0\0\x01\x3b".to_vec();
    pack.extend(compressed(data)?);
    let trailer = checksum::<H>(&mut pack);
    let mut idx = b"\xfftOc\0\0\0\x02".to_vec();
    for byte in 0..=255u8 {
        idx.extend_from_slice(&u32::from(byte >= id.as_bytes()[0]).to_be_bytes());
    }
    idx.extend_from_slice(id.as_bytes());
    idx.extend_from_slice(&crc32fast::hash(&pack[12..pack.len() - H::LEN]).to_be_bytes());
    idx.extend_from_slice(&12u32.to_be_bytes());
    idx.extend_from_slice(trailer.as_bytes());
    checksum::<H>(&mut idx);
    let path = Path::new("mutation");
    loose::decode(loose.as_slice(), path, &id, Some(&mut io::sink()))?;
    scan::<H>(pack.as_slice(), io::sink(), false)?;
    assert_eq!(Index::<H>::parse(path.into(), idx.clone())?.find(&id)?, Some(12));
    let mut seed = 0x3891_3e07;
    for round in 0..1024 {
        let bytes = damaged(&loose, &mut seed);
        let _ = loose::decode(bytes.as_slice(), path, &id, Some(&mut io::sink()));
        let bytes = damaged(&pack, &mut seed);
        let _ = scan::<H>(bytes.as_slice(), io::sink(), false);
        let mut bytes = damaged(&idx, &mut seed);
        if round % 2 == 0 && bytes.len() >= H::LEN {
            bytes.truncate(bytes.len() - H::LEN);
            checksum::<H>(&mut bytes);
        }
        if let Ok(index) = Index::<H>::parse(path.into(), bytes) {
            let _ = index.find(&id);
        }
    }
    Ok(())
}
#[test]
fn mutations_3072_sha1() -> Result<()> {
    exercise::<Sha1>()
}
#[test]
fn mutations_3072_sha256() -> Result<()> {
    exercise::<Sha256>()
}
