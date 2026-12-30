use super::{HashKind, ObjectKind, ObjectStore, Repo, Sha1, Sha256, Test, hash_object};
use fori_odb::ReceiveOptions;
use std::fs;
use std::os::unix::fs::PermissionsExt;

fn check<H: HashKind>() -> Test {
    let repo = Repo::new::<H>("open-pack")?;
    let dir = repo.objects().join("pack");
    let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
    let start = || store.open_pack(&Default::default(), 32768);
    let opts = ReceiveOptions { keep: Some(b"test".to_vec()), ..Default::default() };
    let mut broken = start()?;
    assert!(broken.append_reader(ObjectKind::Blob, Some(u64::MAX), &b"incomplete"[..]).is_err());
    assert!(broken.finish(&opts).is_err());
    assert_eq!(fs::read_dir(&dir)?.count(), 0);
    let mut short = start()?;
    short.append(ObjectKind::Blob, b"ok")?;
    assert!(short.append_reader(ObjectKind::Blob, Some(4), &b"cut"[..]).is_err());
    assert!(short.append(ObjectKind::Blob, b"ok").is_err());
    drop(short);
    assert_eq!(fs::read_dir(&dir)?.count(), 0);
    let mut pack = start()?;
    let large: Vec<u8> = (0..200_000u32).flat_map(u32::to_le_bytes).collect();
    let id = pack.append_reader(ObjectKind::Blob, None, large.as_slice())?;
    assert_eq!(id, hash_object(ObjectKind::Blob, &large)?);
    assert_eq!(id, pack.append(ObjectKind::Blob, &large)?);
    let mut bytes = Vec::new();
    assert_eq!(pack.header(&id)?, (ObjectKind::Blob, large.len() as u64));
    assert_eq!(pack.copy_blob(&id, &mut bytes)?, large.len() as u64);
    assert_eq!(bytes, large);
    let mut data = large.get(..16000).ok_or("short data")?.to_vec();
    pack.append(ObjectKind::Blob, &data)?;
    pack.append(ObjectKind::Tree, b"")?;
    data.extend_from_slice(b"more");
    let mut source = data.as_slice();
    let delta = pack.append_reader(ObjectKind::Blob, Some(data.len() as u64), &mut source)?;
    assert!(source.is_empty());
    assert_eq!(pack.header(&delta)?, (ObjectKind::Blob, data.len() as u64));
    assert_eq!(pack.read(&delta, &mut bytes)?, ObjectKind::Blob);
    assert_eq!(bytes, data);
    assert!(store.all_ids()?.is_empty());
    for file in fs::read_dir(&dir)? {
        assert_eq!(file?.metadata()?.permissions().mode() & 0o077, 0);
    }
    let installed = pack.finish(&opts)?;
    assert_eq!(installed.count, 4);
    let path = dir.join(format!("pack-{}", installed.checksum));
    assert!(path.with_extension("keep").exists());
    drop(installed);
    assert!(!path.with_extension("keep").exists());
    let mut duplicate = start()?;
    duplicate.append(ObjectKind::Blob, &large)?;
    data.truncate(16000);
    duplicate.append(ObjectKind::Blob, &data)?;
    duplicate.append(ObjectKind::Tree, b"")?;
    data.extend_from_slice(b"more");
    duplicate.append(ObjectKind::Blob, &data)?;
    let existing = duplicate.finish(&opts)?;
    assert_eq!(path, dir.join(format!("pack-{}", existing.checksum)));
    assert!(!existing.kept && !path.with_extension("keep").exists());
    let report = repo.git(&["verify-pack", "-v", path.with_extension("idx").to_str().ok_or("invalid path")?], &[]);
    assert!(
        String::from_utf8_lossy(&report)
            .lines()
            .any(|line| line.starts_with(&delta.to_string()) && line.split_whitespace().count() == 7)
    );
    repo.compare_all(&store, "open pack")
}

#[test]
fn staged_headers_leave_the_compressed_body_and_next_entry_intact() -> Test {
    fn check<H: HashKind>() -> Test {
        let repo = Repo::new::<H>("open-headers")?;
        let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
        let mut pack = store.open_pack(&Default::default(), 32768)?;
        let mut items = Vec::new();
        for size in [15, 16, 2047, 2048, 0] {
            let body: Vec<_> = (0..size).map(|i| (i % 239) as u8).collect();
            let id = pack.append(ObjectKind::Blob, &body)?;
            assert_eq!(id, hash_object(ObjectKind::Blob, &body)?);
            // At first this is the last entry. Later reads may have the
            // following header in their read-ahead buffer as well.
            assert_eq!(pack.header(&id)?, (ObjectKind::Blob, size as u64));
            items.push((id, body));
        }
        let mut bytes = Vec::new();
        for (id, body) in items.iter().rev() {
            assert_eq!(pack.header(id)?, (ObjectKind::Blob, body.len() as u64));
            assert_eq!(pack.read(id, &mut bytes)?, ObjectKind::Blob);
            assert_eq!(&bytes, body);
            bytes.clear();
            assert_eq!(pack.copy_blob(id, &mut bytes)?, body.len() as u64);
            assert_eq!(&bytes, body);
        }
        assert!(store.all_ids()?.is_empty());
        assert!(pack.finish_import(&ReceiveOptions::default(), 5)?.is_none());
        for (id, body) in items {
            assert_eq!(repo.git(&["cat-file", "blob", &id.to_string()], &[]), body);
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn open_pack() -> Test {
    check::<Sha1>()?;
    check::<Sha256>()
}
