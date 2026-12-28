use super::{Bases, scan};
use crate::{index::Index, loose, write::compress};
use fori_core::{
    FileDigest, Format, HashKind, Id, ObjectDigest, ObjectKind, Reason, Result, Sha1, Sha256, hash_object,
};
use std::io;
use std::path::Path;
use std::sync::Arc;
use zlib_rs::Deflate;

#[test]
fn receive_cache_evicts_by_capacity_and_skips_oversized_bases() {
    let mut cache = Bases::default();
    let limit = 1024;
    for key in 0..32 {
        cache.remember(key, Arc::new(Vec::with_capacity(400)), limit);
        let retained: usize =
            cache.queue.iter().map(|(_, bytes)| bytes.capacity() + size_of::<(usize, Arc<Vec<u8>>)>()).sum();
        assert_eq!(retained, cache.bytes);
        assert!(retained <= limit);
    }
    cache.remember(32, Arc::new(vec![1; limit + 1]), limit);
    assert_eq!(cache.queue.back().map(|entry| entry.0), Some(31));
    assert!(cache.queue.iter().all(|entry| entry.0 > 0));
}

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
// Inject the error at the digest boundary, independently for the object and the transport.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Probe<const PACK: bool>;
#[derive(Default, Clone)]
struct Reject<const PACK: bool>(Vec<u8>);
impl<const PACK: bool> HashKind for Probe<PACK> {
    type Bytes = [u8; 20];
    type Object = Reject<PACK>;
    type File = Self;
    const FORMAT: Format = Format::Sha1;
    const LEN: usize = 20;
}
impl<const PACK: bool> FileDigest<Self> for Probe<PACK> {
    fn update(&mut self, _: &[u8]) {
        panic!("incoming data must not use H::File")
    }
    fn finish(self) -> Id<Self> {
        panic!("incoming data must not use H::File")
    }
}
impl<const PACK: bool> ObjectDigest<Probe<PACK>> for Reject<PACK> {
    fn update(&mut self, data: &[u8]) {
        self.0.extend_from_slice(data);
    }
    fn finish(self) -> Result<Id<Probe<PACK>>> {
        if self.0.starts_with(b"PACK") == PACK {
            return Err(Reason::Collision.into());
        }
        Ok(Id::null())
    }
}
#[test]
fn collision_errors_propagate_from_both_received_pack_and_object_digest() -> Result<()> {
    let mut bytes = b"PACK\0\0\0\x02\0\0\0\x01\x3b".to_vec();
    bytes.extend(compressed(b"hello world")?);
    bytes.extend([0; 20]);
    assert!(
        matches!(scan::<Probe<true>>(bytes.as_slice(),io::sink(),false),Err(e) if matches!(e.reason(),Reason::Collision))
    );
    assert!(
        matches!(scan::<Probe<false>>(bytes.as_slice(),io::sink(),false),Err(e) if matches!(e.reason(),Reason::Collision))
    );
    assert!(
        matches!(hash_object::<Probe<false>>(ObjectKind::Blob,b"hello world"),Err(e) if matches!(e.reason(),Reason::Collision))
    );
    eprintln!(
        "SHA-1 H::Object={}, H::File={}",
        std::any::type_name::<<Sha1 as HashKind>::Object>(),
        std::any::type_name::<<Sha1 as HashKind>::File>()
    );
    Ok(())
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
