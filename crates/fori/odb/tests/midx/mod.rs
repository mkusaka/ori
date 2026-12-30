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
