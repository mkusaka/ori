use super::*;
use fori_core::{FileMode, Sha1, Sha256, TempFile};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

type Test = std::result::Result<(), Box<dyn std::error::Error>>;

#[test]
fn catalog_filters_names_before_joining_without_changing_pack_spelling() {
    for dir in ["pack", "objects/pack", "objects/pack/"] {
        let dir = Path::new(dir);
        for raw in [
            b"pack-a.idx".as_slice(),
            b".tmp-a.idx",
            b".idx",
            b"..idx",
            b"...idx",
            b".idx.idx",
            b"many.dots.idx",
            b"odd\xff.idx",
            b"pack.idx.lock",
            b"pack.idx.",
            b"pack.IDX",
            b"pack.pack",
            b"pack.rev",
            b"pack.bitmap",
            b"multi-pack-index",
            b"multi-pack-index.d",
        ] {
            let name = OsStr::from_bytes(raw);
            let full = dir.join(name);
            let expected = (full.extension() == Some(OsStr::new("idx"))).then(|| full.with_extension("pack"));
            let actual = indexed_pack(dir, name);
            assert_eq!(actual.as_deref().map(Path::as_os_str), expected.as_deref().map(Path::as_os_str));
        }
    }
}

#[test]
fn pack_name_scratch_reuses_space_and_preserves_exact_diagnostic_paths() {
    let dir = Path::new("objects/pack");
    let mut path = std::path::PathBuf::new();
    set_pack_path(&mut path, dir, OsStr::new(&format!("pack-{}.idx", "a".repeat(64))));
    let allocation = path.as_os_str().as_bytes().as_ptr();
    let mut saved = Vec::new();
    for raw in [b"pack-a.idx".as_slice(), b"pack-b.pack", b"odd\xff.idx", b"short", b"two.dots.idx"] {
        let name = OsStr::from_bytes(raw);
        set_pack_path(&mut path, dir, name);
        assert_eq!(path.as_os_str(), dir.join(name).with_extension("pack").as_os_str());
        assert_eq!(path.as_os_str().as_bytes().as_ptr(), allocation);
    }
    for name in [".", "..", "..idx", "...idx", ".idx", ".tmp.idx", "normal.idx"] {
        set_pack_path(&mut path, dir, OsStr::new(name));
        saved.push((name, std::mem::take(&mut path)));
    }
    for (name, path) in saved {
        assert_eq!(path.as_os_str(), dir.join(name).with_extension("pack").as_os_str());
    }
}

#[test]
fn failed_alternate_listing_never_installs_a_partial_catalog() -> Test {
    let guard = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let root = guard.path().with_extension("inventory");
    fs::create_dir(&root)?;
    let root = root.canonicalize()?;
    let other = root.join("other");
    let local = root.join("pack");
    fs::create_dir(&other)?;
    fs::create_dir(&local)?;
    let options = crate::StoreOptions { alternates: vec![other.clone()], ..Default::default() };
    let store = ObjectStore::<Sha1>::open(&root, &options)?;
    let add = |dir: &Path, name: &OsStr| -> Test {
        let path = dir.join(name);
        fs::write(&path, [])?;
        fs::write(path.with_extension("pack"), [])?;
        Ok(())
    };
    add(&local, OsStr::new("first.idx"))?;
    let before = store.catalog(false)?;
    assert_eq!(before.indexes.len(), 1);
    // The next refresh sees another local pair before the alternate fails.
    add(&local, OsStr::new("second.idx"))?;
    let alternate = other.join("pack");
    fs::write(&alternate, [])?;
    let Err(error) = store.catalog(true) else { panic!("accepted a regular file as a pack directory") };
    assert!(error.to_string().contains("list"));
    assert!(Arc::ptr_eq(&before, &store.catalog(false)?));
    assert_eq!(before.indexes.len(), 1);

    fs::remove_file(&alternate)?;
    fs::create_dir(&alternate)?;
    let raw = OsStr::from_bytes(if cfg!(target_os = "macos") { b"odd-\n.idx" } else { b"odd-\xff.idx" });
    add(&alternate, raw)?;
    let after = store.catalog(true)?;
    assert_eq!(after.indexes.len(), 3);
    assert_eq!(after.indexes.last().ok_or("missing alternate")?.path, alternate.join(raw).with_extension("pack"));
    assert!(after.indexes.iter().take(2).all(|slot| slot.path.starts_with(&local)));
    assert!(after.indexes.iter().all(|slot| slot.index.get().is_none()));
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn catalog_keeps_store_order_and_observes_missing_pack_directories() -> Test {
    fn check<H: HashKind>() -> Test {
        let guard = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
        let root = guard.path().with_extension("objects");
        fs::create_dir(&root)?;
        let local = root.canonicalize()?;
        let missing = local.join("missing");
        let other = local.join("other");
        for dir in [&missing, &other] {
            fs::create_dir(dir)?;
        }
        let options = crate::StoreOptions { alternates: vec![missing.clone(), other.clone()], ..Default::default() };
        let store = ObjectStore::<H>::open(&root, &options)?;
        let add = |dir: &Path, base: &str, seconds| -> Test {
            let pack = dir.join("pack").join(format!("{base}.pack"));
            fs::write(pack.with_extension("idx"), b"not opened yet")?;
            let time = std::time::UNIX_EPOCH + Duration::from_secs(seconds);
            File::create(pack)?.set_modified(time)?;
            Ok(())
        };
        for dir in [&local, &other] {
            fs::create_dir(dir.join("pack"))?;
        }
        add(&local, "old", 1_600_000_000)?;
        add(&local, "new", 1_600_000_100)?;
        add(&other, "new", 1_600_000_300)?;
        fs::write(local.join("pack/orphan.idx"), [])?;
        fs::write(local.join("pack/orphan.pack.rev"), [])?;
        fs::write(local.join("pack/directory.idx"), [])?;
        fs::create_dir(local.join("pack/directory.pack"))?;
        let before = store.catalog(false)?;
        let paths = |snapshot: &Snapshot<H>| snapshot.indexes.iter().map(|s| s.path.clone()).collect::<Vec<_>>();
        let mut expected = vec![local.join("pack/new.pack"), local.join("pack/old.pack"), other.join("pack/new.pack")];
        assert_eq!(paths(&before), expected);
        assert_eq!(before.directories.len(), 3);
        assert!(!before.changed());
        assert!(!before.has_temporary);
        assert!(before.indexes.iter().all(|s| s.index.get().is_none()));
        assert!(Arc::ptr_eq(&before, &store.catalog(false)?));

        // A formerly absent directory must invalidate even on a coarse clock.
        fs::create_dir(missing.join("pack"))?;
        add(&missing, ".tmp-stage", 1_600_000_200)?;
        assert!(before.changed());
        let after = store.catalog(true)?;
        assert_eq!(paths(&before), expected);
        expected.insert(2, missing.join("pack/.tmp-stage.pack"));
        assert_eq!(paths(&after), expected);
        assert!(after.has_temporary);
        assert!(!after.changed());
        assert!(after.indexes.iter().all(|s| s.index.get().is_none()));
        // Inspection rejects these four malformed indexes without populating any shared slot.
        let inspection = store.inspection_indexes()?;
        assert_eq!(paths(&inspection), expected);
        assert_eq!(inspection.iter().count(), 0);
        assert!(inspection.indexes.iter().all(|slot| matches!(slot.index.get(), Some(None))));
        assert!(Arc::ptr_eq(&after, &store.catalog(false)?));
        assert!(after.indexes.iter().all(|s| s.index.get().is_none()));
        // Metadata discovery must not make the malformed index usable.
        assert!(store.indexes(false).is_err());
        assert!(store.indexes(true).is_err());
        fs::remove_dir_all(root)?;
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}
