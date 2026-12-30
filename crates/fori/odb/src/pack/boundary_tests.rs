use super::*;
use fori_core::{FileDigest, FileMode, Sha1, Sha256, TempFile};
use std::time::SystemTime;

type Test = std::result::Result<(), Box<dyn std::error::Error>>;

fn incoming<H: HashKind>() -> Result<Vec<u8>> {
    let mut wire = b"PACK\0\0\0\x02\0\0\0\x01\x33".to_vec();
    let mut state = zlib_rs::Deflate::new(1, true, 15);
    crate::write::compress(&mut state, b"new", &mut wire)?;
    crate::write::compress(&mut state, &[], &mut wire)?;
    let mut hash = H::File::default();
    hash.update(&wire);
    wire.extend_from_slice(hash.finish().as_bytes());
    Ok(wire)
}

#[test]
fn loose_install_starts_one_fresh_boundary_snapshot() -> Test {
    fn check<H: HashKind>(retire: bool) -> Test {
        let guard = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
        let root = guard.path().with_extension("objects");
        fs::create_dir(&root)?;
        let store = ObjectStore::<H>::open(&root, &Default::default())?;
        let mut pack = store.open_pack(&Default::default(), 1024)?;
        let old = pack.append(ObjectKind::Blob, b"old")?;
        pack.finish(&Default::default())?;
        let wire = incoming::<H>()?;
        let verified = store.receive(wire.as_slice(), &Default::default())?.verify(&mut &store)?;
        // The private pack is still present during collision checks. Force a
        // distinct timestamp even on filesystems with coarse directory clocks.
        let directory = File::open(root.join("pack"))?;
        directory.set_modified(SystemTime::UNIX_EPOCH)?;
        let before = store.indexes(true)?;
        let mut pinned = store.reader();
        assert_eq!(pinned.stored_header(&old)?, (ObjectKind::Blob, 3));
        if retire {
            // An old reader can still use its descriptor. Even a directory
            // clock collision must not lend that pin to a new walk.
            let index = before.iter().next().ok_or("missing pack")?;
            fs::remove_file(index.path.with_extension("idx"))?;
            fs::remove_file(&index.path)?;
            directory.set_modified(SystemTime::UNIX_EPOCH)?;
        }
        verified.install_loose()?;
        if retire {
            directory.set_modified(SystemTime::UNIX_EPOCH)?;
        }
        let mut walk = store.reader();
        let new = hash_object::<H>(ObjectKind::Blob, b"new")?;
        assert_eq!(walk.stored_header(&new)?, (ObjectKind::Blob, 3));
        if retire {
            assert_eq!(pinned.stored_header(&old)?, (ObjectKind::Blob, 3));
            assert!(matches!(walk.stored_header(&old).unwrap_err().reason(), fori_core::Reason::Missing(_)));
            assert_eq!(store.packed_blob_headers(&[old])?, None);
            fs::remove_dir_all(root)?;
            return Ok(());
        }
        assert_eq!(walk.stored_header(&old)?, (ObjectKind::Blob, 3));
        let ordinary = walk.catalog.as_ref().ok_or("no walk snapshot")?;
        assert_eq!(store.packed_blob_headers(&[old])?, Some(1));
        let batched = store.indexes(false)?;
        assert!(Arc::ptr_eq(&before, pinned.catalog.as_ref().ok_or("lost pin")?));
        fs::remove_dir_all(root)?;
        assert!(Arc::ptr_eq(ordinary, &batched), "batch reopened the ordinary walk's index");
        assert!(!Arc::ptr_eq(&before, ordinary));
        Ok(())
    }
    for retire in [false, true] {
        check::<Sha1>(retire)?;
        check::<Sha256>(retire)?;
    }
    Ok(())
}
