use super::{HashKind, ObjectStore, Repo, Sha1, Sha256, Test};
use fori_odb::PackIndex;
use std::fs;

#[test]
fn incremental_lookup_reopens_the_chain_and_checks_each_layer() -> Test {
    fn check<H: HashKind>() -> Test {
        let repo = Repo::new::<H>("midx-chain")?;
        let objects = repo.objects().canonicalize()?;
        let dir = objects.join("pack/multi-pack-index.d");
        let chain = dir.join("multi-pack-index-chain");
        let mut wanted = Vec::new();
        for data in [b"first".as_slice(), b"second"] {
            let hex = repo.git(&["hash-object", "-w", "--stdin"], data);
            let id = fori_core::Id::<H>::parse(hex.trim_ascii_end())?;
            repo.git(&["pack-objects", ".git/objects/pack/pack"], &hex);
            repo.git(&["prune-packed"], &[]);
            repo.git(&["multi-pack-index", "write", "--incremental"], &[]);
            wanted.push((id, data));
            let store = ObjectStore::<H>::open(&objects, &Default::default())?;
            let mut layers = Vec::new();
            let paths = store.multi_pack_layout(&objects, |_, objects, packs| layers.push((objects, packs)))?;
            assert_eq!(paths.len(), wanted.len());
            assert_eq!(layers, vec![(1, 1); wanted.len()]);
            let mut bytes = Vec::new();
            for (id, expected) in &wanted {
                assert_eq!(store.read(id, &mut bytes)?, fori_core::ObjectKind::Blob);
                assert_eq!(&bytes, expected);
            }
        }
        let good = fs::read(&chain)?;
        let store = ObjectStore::<H>::open(&objects, &Default::default())?;
        fs::write(&chain, b"invalid\n")?;
        assert!(store.verify_multi_pack_index(&objects).is_err());
        // An optional accelerator failure does not prevent a verified pack read.
        let mut bytes = Vec::new();
        store.read(&wanted[1].0, &mut bytes)?;
        assert_eq!(bytes, wanted[1].1);
        fs::write(&chain, good)?;
        store.verify_multi_pack_index(&objects)?;
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn alternate_layers_keep_global_slots_across_unindexed_stores_and_refresh() -> Test {
    fn check<H: HashKind>() -> Test {
        let local = Repo::new::<H>("local-midx")?;
        let gap = Repo::new::<H>("no-midx")?;
        let chain = Repo::new::<H>("chain-midx")?;
        let last = Repo::new::<H>("last-midx")?;
        let pack = |repo: &Repo, bytes: &[u8]| -> Result<fori_core::Id<H>, Box<dyn std::error::Error>> {
            let hex = repo.git(&["hash-object", "-w", "--stdin"], bytes);
            repo.git(&["pack-objects", ".git/objects/pack/pack"], &hex);
            repo.git(&["prune-packed"], &[]);
            Ok(fori_core::Id::parse(hex.trim_ascii_end())?)
        };
        let shared = pack(&local, b"shared")?;
        local.git(&["multi-pack-index", "write"], &[]);
        let plain = pack(&gap, b"plain")?;
        let first = pack(&chain, b"first")?;
        chain.git(&["multi-pack-index", "write", "--incremental"], &[]);
        let second = pack(&chain, b"second")?;
        chain.git(&["multi-pack-index", "write", "--incremental"], &[]);
        // Identical pack basenames must remain scoped to their directories.
        assert_eq!(pack(&last, b"shared")?, shared);
        let tail = pack(&last, b"last")?;
        last.git(&["multi-pack-index", "write"], &[]);
        let options = fori_odb::StoreOptions {
            alternates: vec![gap.objects(), chain.objects(), last.objects()],
            ..Default::default()
        };
        let store = ObjectStore::<H>::open(local.objects(), &options)?;
        let mut reader = store.reader();
        let mut body = Vec::new();
        for (id, data) in
            [(tail, b"last".as_slice()), (second, b"second"), (plain, b"plain"), (shared, b"shared"), (first, b"first")]
        {
            assert_eq!(reader.read(&id, &mut body)?, fori_core::ObjectKind::Blob);
            assert_eq!(body, data);
        }
        for (repo, count) in [(&local, 1), (&gap, 0), (&chain, 2), (&last, 2)] {
            let dir = repo.objects().canonicalize()?.join("pack");
            let paths = store.visit_multi_pack_paths(&repo.objects(), |_, _| {})?;
            assert_eq!(paths.len(), count);
            assert!(paths.iter().all(|p| p.parent() == Some(dir.as_path())));
        }
        let added = pack(&gap, b"new")?;
        gap.git(&["multi-pack-index", "write"], &[]);
        assert_eq!(reader.read(&added, &mut body)?, fori_core::ObjectKind::Blob);
        assert_eq!(body, b"new");
        assert_eq!(reader.read(&tail, &mut body)?, fori_core::ObjectKind::Blob);
        assert_eq!(body, b"last");
        store.verify_multi_pack_index(&gap.objects())?;
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn bitmap_sources_and_expiry_distinguish_equal_pack_checksums() -> Test {
    fn check<H: HashKind>() -> Test {
        let repo = Repo::new::<H>("bitmap-owners")?;
        let objects = repo.objects().canonicalize()?;
        let dir = objects.join("pack");
        let mut shared = Vec::new();
        for i in 0..3u8 {
            shared.extend(repo.git(&["hash-object", "-w", "--stdin"], &[i]));
        }
        let extra = repo.git(&["hash-object", "-w", "--stdin"], b"extra");
        let extra_id = fori_core::Id::<H>::parse(extra.trim_ascii_end())?;
        let pack = |prefix: &str, ids: &[u8]| -> Result<_, Box<dyn std::error::Error>> {
            let sum = repo.git(&["pack-objects", &format!(".git/objects/pack/{prefix}")], ids);
            let stem = format!("{prefix}-{}", std::str::from_utf8(sum.trim_ascii_end())?);
            let path = dir.join(&stem).with_extension("pack");
            let index = PackIndex::<H>::parse(path.clone(), fs::read(path.with_extension("idx"))?)?;
            Ok((stem, path, index))
        };
        let a = pack("pack-a", &shared)?;
        let z = pack("pack-z", &shared)?;
        shared.extend(extra);
        let mixed = pack("pack-m", &shared)?;
        assert_eq!(a.2.checksum(), z.2.checksum());
        let target = dir.join("multi-pack-index");
        for (preferred, unused) in [(&z, &a), (&a, &z)] {
            let (image, inverse) = PackIndex::encode_bitmapped_multi_pack_index(
                [&mixed.2, &a.2, &z.2].into_iter(),
                2,
                preferred.0.as_bytes(),
            )?;
            fs::write(&target, image)?;
            repo.git(&["multi-pack-index", "verify"], &[]);
            let store = ObjectStore::<H>::open(&objects, &Default::default())?;
            let mut names = Vec::new();
            let (_, count) = store.visit_bitmap_sources(&dir, |id, sum, first| {
                assert_eq!(first, id != extra_id);
                assert_eq!(sum, if first { preferred.2.checksum() } else { mixed.2.checksum() });
                names.push(id);
            })?;
            assert_eq!(count, 4);
            assert_eq!(names.len(), count);
            let mut order = Vec::new();
            store.visit_multi_pack_base(&objects, None, Some(&mut order), |_, _| {}, |_, _| {})?;
            assert_eq!(order.len(), count);
            assert_eq!(order.last(), Some(&extra_id));
            assert_eq!(inverse.len(), count);
            for (id, row) in order.iter().zip(inverse) {
                assert_eq!(names.get(row), Some(id));
            }
            // Flat RIDX positions cannot be appended as a second incremental layer.
            let mut prior = order.clone();
            assert!(store.visit_multi_pack_base(&objects, None, Some(&mut prior), |_, _| {}, |_, _| {}).is_err());
            assert_eq!(prior, order);
            let (packs, paths) = store.unused_multi_pack_paths(&dir)?;
            assert_eq!(packs, 3);
            assert_eq!(paths.len(), 1);
            assert!(paths.contains(&unused.1));
            fs::remove_file(&target)?;
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn write_and_verify() -> Test {
    compare::<Sha1>()?;
    compare::<Sha256>()
}

fn compare<H: HashKind>() -> Test {
    let repo = Repo::new::<H>("midx")?;
    let objects = repo.objects().canonicalize()?;
    let dir = objects.join("pack");
    let target = dir.join("multi-pack-index");
    let mut ids = Vec::new();
    let mut indexes = Vec::new();
    let mut preferred = String::new();
    for data in [b"one".as_slice(), b"two", b"three"] {
        ids.extend(repo.git(&["hash-object", "-w", "--stdin"], data));
        let sum = String::from_utf8(repo.git(&["pack-objects", ".git/objects/pack/pack"], &ids))?;
        let name = format!("pack-{}", sum.trim());
        if indexes.is_empty() {
            preferred.clone_from(&name);
        }
        let path = dir.join(name).with_extension("pack");
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000 + indexes.len() as u64);
        fs::File::open(&path)?.set_modified(time)?;
        indexes.push(PackIndex::<H>::parse(path.clone(), fs::read(path.with_extension("idx"))?)?);
    }
    repo.git(&["prune-packed"], &[]);
    for version in [1, 2] {
        repo.git(
            &[
                "-c",
                &format!("midx.version={version}"),
                "multi-pack-index",
                "write",
                &format!("--preferred-pack={preferred}.idx"),
            ],
            &[],
        );
        let ours = PackIndex::encode_multi_pack_index(indexes.iter(), version, Some(preferred.as_bytes()))?;
        assert!(ours == fs::read(&target)?, "MIDX v{version} differs");
        fs::remove_file(&target)?;
        fs::write(&target, ours)?;
        repo.git(&["multi-pack-index", "verify"], &[]);
        let store = ObjectStore::<H>::open(&objects, &Default::default())?;
        store.verify_multi_pack_index(&objects)?;
        repo.compare_all(&store, "midx")?;
        fs::remove_file(&target)?;
    }
    Ok(())
}
