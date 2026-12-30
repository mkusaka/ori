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
        // Metadata discovery must not make the malformed index usable.
        assert!(store.indexes(false).is_err());
        fs::remove_dir_all(root)?;
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}
