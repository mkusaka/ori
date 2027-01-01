use super::*;
use fori_core::{FileMode, Sha1, Sha256, TempFile};
use std::sync::atomic::Ordering;

type Test = std::result::Result<(), Box<dyn std::error::Error>>;

#[test]
fn wide_boundary_prepares_tree_lookups_but_never_supplies_a_kind() -> Test {
    fn check<H: HashKind>() -> Test {
        let guard = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
        let root = guard.path().with_extension("objects");
        fs::create_dir(&root)?;
        let store = ObjectStore::<H>::open(&root, &Default::default())?;
        let mut pack = store.open_pack(&Default::default(), 1024)?;
        // Just over the resident threshold, with a few bytes per object.
        let mut blobs = Vec::new();
        for n in 0..2400u32 {
            blobs.push(pack.append(ObjectKind::Blob, &n.to_be_bytes())?);
        }
        let mut trees = Vec::new();
        for blob in &blobs[..96] {
            let data = [b"100644 file\0".as_slice(), blob.as_bytes()].concat();
            trees.push((pack.append(ObjectKind::Tree, &data)?, data));
        }
        pack.finish(&Default::default())?;
        let batch = &blobs[..96];
        let walk = |prepare: bool| -> std::result::Result<_, Box<dyn std::error::Error>> {
            let store = ObjectStore::<H>::open(&root, &Default::default())?;
            let mut reader = store.reader();
            assert_eq!(reader.prepare_boundary(batch)?, None);
            assert!(reader.catalog.is_none());
            let catalog = store.indexes(false)?;
            let index = catalog.iter().next().ok_or("missing pack")?;
            let probes = || index.searches.load(Ordering::Relaxed);
            // Merely listing the index cannot cause a pack open.
            reader.catalog = Some(catalog.clone());
            assert_eq!(reader.prepare_boundary(batch)?, None);
            assert!(index.opened.get().is_none());
            let mut bytes = Vec::new();
            for (i, (id, data)) in trees.iter().enumerate() {
                assert_eq!(reader.stored_header(id)?, (ObjectKind::Tree, data.len() as u64));
                assert_eq!(reader.read(id, &mut bytes)?, ObjectKind::Tree);
                assert_eq!(&bytes, data);
                if i == 0 {
                    let before = probes();
                    assert_eq!(reader.prepare_boundary(&batch[..48])?, None);
                    assert_eq!(reader.prepare_boundary(&[batch[0]; 96])?, None);
                    assert!(!index.resident());
                    if prepare {
                        let size = index.path.with_extension("idx").metadata()?.len();
                        assert_eq!(reader.prepare_boundary(batch)?, Some(size as usize));
                        assert!(index.resident());
                        assert_eq!(reader.prepare_boundary(batch)?, None);
                    }
                    assert_eq!(probes(), before);
                }
            }
            let counts = (probes(), reader.reused_lookups());
            if prepare {
                let ids = [blobs[1], trees[0].0, blobs[0]];
                let headers = reader.headers_in_pack_order(&ids)?.collect::<Result<Vec<_>>>()?;
                assert_eq!(
                    headers,
                    [(ObjectKind::Blob, 4), (ObjectKind::Tree, trees[0].1.len() as u64), (ObjectKind::Blob, 4)]
                );
                assert_eq!(reader.reused_lookups() - counts.1, ids.len());
                assert_eq!(probes() - counts.0, ids.len());
            }
            assert_eq!(store.packed_blob_headers(batch)?, Some(batch.len()));
            let mut wrong = batch.to_vec();
            wrong[80] = trees[12].0;
            assert_eq!(store.packed_blob_headers(&wrong)?, None);
            assert_eq!(reader.stored_header(&wrong[80])?.0, ObjectKind::Tree);
            Ok(counts)
        };
        let cold = walk(false)?;
        let warm = walk(true)?;
        eprintln!("{} (index searches, body reuses): {cold:?} -> {warm:?}", H::FORMAT.name());
        assert_eq!(warm, (trees.len() + 1, trees.len() - 1));
        assert!(cold.0 > warm.0);
        assert_eq!(cold.0 + cold.1, warm.0 + warm.1);

        // A display reader may ignore a damaged index. A hint must not
        // bypass its ordinary lazy lookup and reporting policy.
        let mut display = ObjectStore::<H>::open(&root, &Default::default())?;
        display.configure_midx_reader(false, |_| panic!("unexpected index diagnostic"))?;
        let mut reader = display.reader();
        reader.stored_header(&trees[0].0)?;
        assert_eq!(reader.prepare_boundary(batch)?, None);
        assert!(display.indexes(false)?.iter().all(|index| !index.resident()));

        // Even a wide batch cannot justify promoting a guessed pack when
        // more than one pack can answer a lookup.
        let mut second = store.open_pack(&Default::default(), 1024)?;
        second.append(ObjectKind::Blob, b"second")?;
        second.finish(&Default::default())?;
        let catalog = store.indexes(true)?;
        assert_eq!(catalog.iter().count(), 2);
        let mut reader = store.reader();
        reader.stored_header(&trees[0].0)?;
        assert_eq!(reader.prepare_boundary(batch)?, None);
        assert!(catalog.iter().any(|index| index.opened.get().is_some() && !index.resident()));

        // A batch answers in request order, each request with its own error,
        // whatever the places of its objects in the packs.
        let loose = store.write(ObjectKind::Blob, b"loose")?;
        let missing = fori_core::hash_object::<H>(ObjectKind::Blob, b"missing")?;
        display.reuse_display_bodies();
        for store in [&store, &display] {
            let read = store.read_all(&[blobs[1], blobs[1], loose, missing, blobs[0], blobs[1]])?;
            let bodies: Vec<_> = read.iter().map(|(kind, data)| kind.is_ok().then_some(data.as_slice())).collect();
            let first = [0, 0, 0, 0];
            let second = [0, 0, 0, 1];
            let want: [Option<&[u8]>; 6] =
                [Some(&second), Some(&second), Some(b"loose"), None, Some(&first), Some(&second)];
            assert_eq!(bodies, want);
        }
        fs::remove_dir_all(root)?;
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}
