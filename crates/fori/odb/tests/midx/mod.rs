use super::{HashKind, ObjectStore, Repo, Sha1, Sha256, Test};
use fori_odb::PackIndex;
use std::fs;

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
