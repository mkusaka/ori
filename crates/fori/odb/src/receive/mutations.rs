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
        let retained: usize = cache.bodies.values().map(|bytes| bytes.capacity() + Bases::ENTRY).sum();
        assert_eq!(cache.bodies.len(), cache.queue.len());
        assert_eq!(retained, cache.bytes);
        assert!(retained <= limit);
    }
    cache.remember(32, Arc::new(vec![1; limit + 1]), limit);
    assert_eq!(cache.queue.back(), Some(&31));
    assert!(cache.queue.iter().all(|&key| key > 0));
    let before = cache.bytes;
    cache.remember(31, Arc::new(Vec::with_capacity(400)), limit);
    assert_eq!(cache.bytes, before);
    assert!(cache.bodies.contains_key(&30));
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
#[test]
fn loose_thin_repair_checks_the_local_base_and_publishes_the_wire_object() -> Result<()> {
    use crate::{ObjectStore, ReceiveOptions};
    use fori_core::{FileMode, TempFile};
    let guard = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let root = guard.path().with_extension("objects");
    std::fs::create_dir(&root).map_err(|e| fori_core::Error::io("create", &root, e))?;
    let store = ObjectStore::<Sha256>::open(&root, &Default::default())?;
    let base = hash_object::<Sha256>(ObjectKind::Blob, b"base")?;
    let new = hash_object::<Sha256>(ObjectKind::Blob, b"new")?;
    let mut pack = b"PACK\0\0\0\x02\0\0\0\x01\x76".to_vec();
    pack.extend_from_slice(base.as_bytes());
    pack.extend(compressed(b"\x04\x03\x03new")?);
    checksum::<Sha256>(&mut pack);
    let result = (|| {
        let verify = |retain_loose| {
            let options = ReceiveOptions { fix_thin: true, retain_loose, ..Default::default() };
            store.receive(pack.as_slice(), &options)?.verify(&mut &store)
        };
        assert!(verify(true).is_err());
        assert!(!store.stored(&new)?);
        store.write(ObjectKind::Blob, b"base")?;
        for retain in [true, false] {
            verify(retain)?.install_loose()?;
            let mut body = Vec::new();
            assert_eq!(store.read(&new, &mut body)?, ObjectKind::Blob);
            assert_eq!(body, b"new");
        }
        Ok(())
    })();
    std::fs::remove_dir_all(&root).map_err(|e| fori_core::Error::io("remove", &root, e))?;
    result
}

#[test]
fn promisor_clone_requires_wire_tips_and_an_empty_local_store() -> Result<()> {
    use crate::{ObjectStore, ReceiveOptions};
    use fori_core::{FileMode, TempFile};
    let guard = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let root = guard.path().with_extension("objects");
    std::fs::create_dir(&root).map_err(|e| fori_core::Error::io("create", &root, e))?;
    let store = ObjectStore::<Sha1>::open(&root, &Default::default())?;
    let missing = hash_object::<Sha1>(ObjectKind::Tree, b"missing")?;
    let mut tree = b"40000 missing\0".to_vec();
    tree.extend_from_slice(missing.as_bytes());
    let tip = hash_object::<Sha1>(ObjectKind::Tree, &tree)?;
    let mut pack = b"PACK\0\0\0\x02\0\0\0\x01".to_vec();
    crate::produce::output::header_bytes(2, tree.len(), &mut pack);
    pack.extend(compressed(&tree)?);
    checksum::<Sha1>(&mut pack);
    let options = ReceiveOptions { promisor: Some(Vec::new()), ..Default::default() };
    let result = (|| {
        let receive = || store.receive(pack.as_slice(), &options);
        assert!(receive()?.verify_promisor_clone(&mut &store, &[tip]).is_ok());
        assert!(receive()?.verify_promisor_clone(&mut &store, &[missing]).is_err());
        assert!(receive()?.verify_tips(&mut &store, &[tip]).is_err());
        store.write(ObjectKind::Blob, b"local")?;
        assert!(receive()?.verify_promisor_clone(&mut &store, &[tip]).is_err());
        Ok(())
    })();
    std::fs::remove_dir_all(&root).map_err(|e| fori_core::Error::io("remove", &root, e))?;
    result
}

#[test]
fn small_leaf_inherits_reconstruction_peak() -> Result<()> {
    use fori_core::{FileMode, TempFile};
    let file = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let mut sender = super::flight::Producer::<Sha1>::new(file.file(), 3, 8);
    let mut pack = b"PACK\0\0\0\x02\0\0\0\x03\x3c".to_vec();
    pack.extend(compressed(b"large parent")?);
    for (base, byte) in [(b"large parent".as_slice(), b'a'), (b"a", b'b')] {
        pack.push(0x74);
        pack.extend_from_slice(hash_object::<Sha1>(ObjectKind::Blob, base)?.as_bytes());
        pack.extend(compressed(&[base.len() as u8, 1, 1, byte])?);
    }
    checksum::<Sha1>(&mut pack);
    let mut batch = super::scan_pages(pack.as_slice(), file.file(), false, Some(&mut sender), false, None)?;
    assert!(sender.close().finish()?.is_none());
    let mut resolver = super::Resolver {
        file: file.file(),
        limit: 8,
        offsets: Default::default(),
        ids: Default::default(),
        cache: Default::default(),
    };
    assert!(resolver.resolve(&mut batch.items, 3)?);
    assert_eq!(batch.items.last().map(|item| item.work), Some(12 + 4 + 1));
    Ok(())
}

#[test]
fn loose_bodies_respect_both_limits() -> Result<()> {
    for count in [100u32, 101] {
        let mut pack = b"PACK\0\0\0\x02".to_vec();
        pack.extend(count.to_be_bytes());
        for i in 0..count {
            let extra = u8::from(i == 0);
            pack.extend([0xb0 + extra, 0x80, 2]);
            pack.extend(compressed(&vec![i as u8; 4096 + usize::from(extra)])?);
        }
        checksum::<Sha1>(&mut pack);
        let batch = super::scan_pages::<Sha1>(pack.as_slice(), io::sink(), false, None, true, None)?;
        if count == 100 {
            let slots = batch.loose.ok_or_else(super::invalid)?;
            assert_eq!(slots.len(), 100);
            assert!(slots.first().is_some_and(|slot| slot.get().is_none()));
            assert_eq!(slots.last().and_then(|slot| slot.get()), Some(&vec![99; 4096]));
        } else {
            assert!(batch.loose.is_none());
        }
    }
    Ok(())
}

#[test]
fn loose_delta_uses_resolved_body_in_wire_order() -> Result<()> {
    use crate::{ObjectStore, ReceiveOptions};
    use fori_core::{FileMode, TempFile};
    let guard = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let root = guard.path().with_extension("objects");
    std::fs::create_dir(&root).map_err(|e| fori_core::Error::io("create", &root, e))?;
    let mut pack = b"PACK\0\0\0\x02\0\0\0\x02\x74".to_vec();
    pack.extend_from_slice(hash_object::<Sha1>(ObjectKind::Blob, b"a")?.as_bytes());
    pack.extend(compressed(&[1, 1, 1, b'b'])?);
    pack.push(0x31);
    pack.extend(compressed(b"a")?);
    checksum::<Sha1>(&mut pack);
    let store = ObjectStore::<Sha1>::open(&root, &Default::default())?;
    let options = ReceiveOptions { retain_loose: true, ..Default::default() };
    let result = (|| {
        store.receive(pack.as_slice(), &options)?.verify(&mut &store)?.install_loose()?;
        let mut data = Vec::new();
        for byte in [b'a', b'b'] {
            let id = hash_object::<Sha1>(ObjectKind::Blob, &[byte])?;
            assert_eq!(store.reader().read(&id, &mut data)?, ObjectKind::Blob);
            assert_eq!(data, [byte]);
        }
        Ok(())
    })();
    std::fs::remove_dir_all(&root).map_err(|e| fori_core::Error::io("remove", &root, e))?;
    result
}

#[test]
fn failed_last_consume_stops_before_delta_page_flush() -> Result<()> {
    struct RejectWrite(usize);
    impl io::Write for RejectWrite {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            self.0 += 1;
            Err(if self.0 == 1 { io::ErrorKind::StorageFull } else { io::ErrorKind::Other }.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    // A stored block crosses the 64 KiB spool boundary on the last
    // inflate. consume cannot report the failed spill directly.
    let body = vec![b'a'; 65536];
    let mut pack = b"PACK\0\0\0\x02\0\0\0\x02\x76".to_vec();
    pack.extend_from_slice(hash_object::<Sha1>(ObjectKind::Blob, &body)?.as_bytes());
    pack.extend(compressed(&[0x80, 0x80, 4, 1, 1, b'b'])?);
    pack.extend([0xb0, 0x80, 0x20]);
    let mut z = Deflate::new(0, true, 15);
    compress(&mut z, &body, &mut pack)?;
    compress(&mut z, &[], &mut pack)?;
    checksum::<Sha1>(&mut pack);
    scan::<Sha1>(&pack[..], io::sink(), false)?;
    let file = fori_core::TempFile::new(&std::env::temp_dir(), fori_core::FileMode::Private)?;
    let mut sender = super::flight::Producer::<Sha1>::new(file.file(), 2, 512);
    let mut target = RejectWrite(0);
    let result = super::scan_pages(&pack[..], &mut target, false, Some(&mut sender), false, None);
    assert_eq!(target.0, 1);
    let Err(error) = result else { panic!("accepted failed spill") };
    assert!(matches!(error.reason(), Reason::Io { source, .. } if source.kind() == io::ErrorKind::StorageFull));
    assert!(sender.close().finish()?.is_none());
    Ok(())
}

#[test]
fn whole_prefix_registered_before_the_last_page() -> Result<()> {
    let file = fori_core::TempFile::new(&std::env::temp_dir(), fori_core::FileMode::Private)?;
    let mut producer = super::flight::Producer::<Sha1>::new(file.file(), 2, 512);
    let (signal, ready) = std::sync::mpsc::channel();
    producer.observed = Some(signal);
    let mut pack = b"PACK\0\0\0\x02\0\0\x01\0".to_vec();
    for byte in 0..=255u8 {
        pack.push(0x31);
        pack.extend(compressed(&[byte])?);
    }
    checksum::<Sha1>(&mut pack);
    super::scan_pages(&pack[..], file.file(), false, Some(&mut producer), false, None)?;
    let work = producer.close().finish()?.ok_or_else(super::invalid)?;
    assert_eq!(ready.into_iter().collect::<Vec<_>>(), [128, 256]);
    assert_eq!(work.items.len(), 256);
    Ok(())
}

#[test]
fn deltas_finish_while_the_sender_is_paused() -> Result<()> {
    use fori_core::{Error, FileMode, TempFile};
    use std::io::Read;
    use std::sync::mpsc;
    use std::time::Duration;

    struct Gate<'a> {
        ready: &'a mpsc::Receiver<usize>,
        expected: usize,
        data: &'a [u8],
    }
    impl Read for Gate<'_> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            if self.expected != 0 {
                let done = self.ready.recv_timeout(Duration::from_secs(30)).map_err(io::Error::other)?;
                assert_eq!(done, self.expected);
                self.expected = 0;
            }
            self.data.read(out)
        }
    }
    let file = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let mut sender = super::flight::Producer::<Sha1>::new(file.file(), 3, 512);
    let (signal, ready) = mpsc::channel();
    sender.observed = Some(signal);
    let mut pack = b"PACK\0\0\0\x02\0\0\0\x81\x31".to_vec();
    pack.extend(compressed(&[0])?);
    // One forward REF waits for the second page. Its siblings must not wait.
    for byte in 1..=127u8 {
        let base = if byte == 1 { 128 } else { 0 };
        let id = hash_object::<Sha1>(ObjectKind::Blob, &[base])?;
        pack.push(0x74);
        pack.extend_from_slice(id.as_bytes());
        pack.extend(compressed(&[1, 1, 1, byte])?);
    }
    let first = pack.len();
    pack.push(0x31);
    pack.extend(compressed(&[128])?);
    let second = pack.len();
    checksum::<Sha1>(&mut pack);
    let input = pack[..first].chain(Gate { ready: &ready, expected: 127, data: &pack[first..second] }).chain(Gate {
        ready: &ready,
        expected: 129,
        data: &pack[second..],
    });
    super::scan_pages(input, file.file(), false, Some(&mut sender), false, None)?;
    let work = sender.close().finish()?.ok_or_else(|| Error::invalid("missing resolver"))?;
    assert!(work.items.iter().all(|item| item.resolved.is_some()));
    assert!(work.cache.into_inner().map_err(|_| super::invalid())?.bytes <= 512);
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
