use super::*;
use crate::ObjectStore;
use fori_core::{ObjectKind, Sha1, Sha256};
use std::fs;

type Test = std::result::Result<(), Box<dyn std::error::Error>>;

fn compare<H: HashKind>(v1: bool) -> Test {
    let guard = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let dir = guard.path().with_extension("objects");
    fs::create_dir(&dir)?;
    let pack_dir = dir.join("pack");
    fs::create_dir(&pack_dir)?;
    let store = ObjectStore::<H>::open(&dir, &Default::default())?;
    let mut paths = Vec::new();
    for spill in [false, true] {
        let mut pack = store.open_pack(&Default::default(), 4096)?;
        let mut ids = Vec::new();
        for i in 0..41u32 {
            let id = pack.append(ObjectKind::Blob, &i.to_be_bytes())?;
            if spill && i % 5 == 4 {
                pack.entries.spill(&pack_dir)?;
            }
            ids.push(id);
        }
        let mut data = Vec::new();
        for (i, id) in ids.iter().enumerate() {
            let bytes = (i as u32).to_be_bytes();
            assert_eq!(pack.append(ObjectKind::Blob, &bytes)?, *id);
            assert_eq!(pack.read(id, &mut data)?, ObjectKind::Blob);
            assert_eq!(data, bytes);
        }
        // Reinstallation compares the complete .idx and .rev before accepting the shared pack.
        let result = pack.finish(&ReceiveOptions { index_v1: v1, ..Default::default() })?;
        assert_eq!(result.count, 41);
        paths.push(result.checksum);
    }
    assert_eq!(paths.first(), paths.last());
    assert_eq!(fs::read_dir(&pack_dir)?.count(), 3);
    drop(store);
    fs::remove_dir_all(dir)?;
    Ok(())
}
#[test]
fn loose_import_validates_the_batch_before_publication() -> Test {
    let guard = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let dir = guard.path().with_extension("objects");
    fs::create_dir(&dir)?;
    let pack_dir = dir.join("pack");
    fs::create_dir(&pack_dir)?;
    let store = ObjectStore::<Sha1>::open(&dir, &Default::default())?;
    for attempt in 0..3 {
        let mut pack = store.open_pack(&Default::default(), 1)?;
        let first = pack.append_reader(ObjectKind::Blob, None, &b"last"[..])?;
        let last = pack.append_reader(ObjectKind::Blob, Some(5), &b"first"[..])?;
        match attempt {
            // The raw bytes fit, but the zlib trailer is incomplete.
            0 => pack.out.pos -= 1,
            1 => {
                let offset = pack.entries.get(&first)?.ok_or("missing first entry")?.offset;
                pack.entries.hot.get_mut(&last).ok_or("missing last entry")?.offset = offset;
            }
            _ => (),
        }
        // Visit the valid entry before the bad one, independent of hash map order.
        assert!(first < last);
        pack.entries.spill(&pack_dir)?;
        let result = pack.finish_import(&ReceiveOptions::default(), 2);
        if attempt < 2 {
            assert!(result.is_err());
            assert!(!store.contains(&first)? && !store.contains(&last)?);
        } else {
            assert!(result?.is_none());
            assert!(store.contains(&first)? && store.contains(&last)?);
        }
        assert_eq!(fs::read_dir(&pack_dir)?.count(), 0);
        assert!(!fs::read_dir(&dir)?.any(|p| p.is_ok_and(|e| e.file_name().as_encoded_bytes().starts_with(b"tmp"))));
    }
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn replaced_catalog_blocks_import_without_removing_the_peer() -> Test {
    let guard = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let dir = guard.path().with_extension("objects");
    fs::create_dir(&dir)?;
    let pack_dir = dir.join("pack");
    fs::create_dir(&pack_dir)?;
    let store = ObjectStore::<Sha1>::open(&dir, &Default::default())?;
    for (limit, merge) in [(1, false), (0, false), (0, true)] {
        let mut pack = store.open_pack(&Default::default(), 4096)?;
        let id = pack.append(ObjectKind::Blob, b"pending")?;
        pack.entries.spill(&pack_dir)?;
        let path = pack.entries.runs.first().ok_or("missing spill")?.file.path().to_owned();
        let peer = TempFile::new(&pack_dir, FileMode::Private)?;
        fs::copy(&path, peer.path())?;
        let pinned = fs::File::open(peer.path())?;
        fs::rename(peer.path(), &path)?;
        if merge {
            pack.append(ObjectKind::Blob, b"second run")?;
        }
        assert!(pack.finish_import(&ReceiveOptions::default(), limit).is_err());
        assert!(!store.contains(&id)?);
        assert_eq!(fs::read_dir(&pack_dir)?.count(), 1);
        use std::os::unix::fs::MetadataExt;
        assert_eq!(pinned.metadata()?.ino(), fs::metadata(&path)?.ino());
        fs::remove_file(path)?;
    }
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn spilled_catalog() -> Test {
    compare::<Sha1>(false)?;
    compare::<Sha1>(true)?;
    compare::<Sha256>(false)
}
