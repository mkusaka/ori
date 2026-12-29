use super::*;
use fori_core::Sha256;

#[test]
fn blob_pages_keep_order_and_publish_only_on_commit() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let guard = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let root = guard.path().with_extension("objects");
    fs::create_dir(&root)?;
    let store = ObjectStore::<Sha256>::open(&root, &Default::default())?;
    let data = (0..128).map(|i| vec![i % 47; 512]).collect::<Vec<_>>();
    let ids = data.iter().map(|b| hash_object::<Sha256>(ObjectKind::Blob, b)).collect::<Result<Vec<_>>>()?;
    let input: Vec<_> = data.iter().zip(&ids).map(|(b, id)| (b.as_slice(), (b[0] == 0).then_some(*id))).collect();
    for publish in [false, true] {
        let mut batch = store.transaction();
        assert_eq!(batch.write_blobs(&input)?, ids);
        assert_eq!(batch.pending.len(), 46);
        assert!(ids.iter().all(|id| !loose_path(&root, id).exists()));
        if publish {
            batch.commit()?;
        }
    }
    assert!(!loose_path(&root, &ids[0]).exists());
    for (id, expected) in ids.iter().zip(&data).skip(1).take(46) {
        let mut bytes = Vec::new();
        super::super::loose::read(&loose_path(&root, id), id, Some(&mut bytes))?;
        assert_eq!(&bytes, expected);
    }
    assert!(fs::read_dir(&root)?.all(|e| e.is_ok_and(|e| e.file_name().len() == 2)));
    // A fresh mtime does not protect a loose hit from an immediate prune.
    let mut retry = store.transaction();
    assert_eq!(retry.write_blobs(&input)?, ids);
    assert!(retry.pending.is_empty());
    fs::remove_file(loose_path(&root, &ids[1]))?;
    assert!(retry.commit().is_err());
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn private_directory_cleanup_warns_only_for_a_leftover() -> Result<()> {
    let file = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let path = file.path().to_owned();
    let mut warnings = Vec::new();
    remove_private_dir(&path, &mut warnings);
    assert!(warnings.starts_with(b"warning: unable to remove '"));
    drop(file);
    remove_private_dir(&path, &mut warnings);
    assert_eq!(String::from_utf8_lossy(&warnings).lines().count(), 1);
    Ok(())
}

#[test]
fn pruned_fanout() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let guard = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let mut root = guard.path().as_os_str().to_owned();
    root.push("-objects");
    let root = PathBuf::from(root);
    fs::create_dir(&root)?;
    let store = ObjectStore::<Sha256>::open(&root, &Default::default())?;
    let mut batch = store.transaction();
    let id = batch.write(ObjectKind::Blob, b"pending")?;
    let source = batch.pending.get(&id).ok_or("not staged")?;
    let dest = store.destination(&id)?;
    let dir = dest.parent().ok_or("missing fanout")?;
    let mut cached = None;
    store.publish_in(&id, source, &dest, true, Some(&mut cached))?;
    fs::remove_file(&dest)?;
    fs::remove_dir(dir)?;
    // A peer substitutes a link after destination selection. Neither path may publish through it.
    let elsewhere = root.join("elsewhere");
    fs::create_dir(&elsewhere)?;
    std::os::unix::fs::symlink(&elsewhere, dir)?;
    assert!(store.publish_pending(&id, source, &dest, true).is_err());
    assert!(store.publish_in(&id, source, &dest, true, Some(&mut cached)).is_err());
    assert!(store.write(ObjectKind::Blob, b"pending").is_err());
    assert!(fs::read_dir(&elsewhere)?.next().is_none());
    fs::remove_file(dir)?;
    fs::remove_dir(elsewhere)?;
    store.publish_pending(&id, source, &dest, true)?;
    let file = fs::File::open(&dest)?;
    let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(100);
    file.set_modified(old)?;
    assert!(!store.publish_pending(&id, source, &dest, false)?);
    assert_eq!(file.metadata()?.modified()?, old);
    assert!(!store.publish_pending(&id, source, &dest, true)?);
    assert!(file.metadata()?.modified()? > old);
    let mut data = Vec::new();
    super::super::loose::read(&dest, &id, Some(&mut data))?;
    assert_eq!(data, b"pending");
    fs::remove_file(&dest)?;
    fs::write(&dest, b"foreign")?;
    assert!(store.publish_pending(&id, source, &dest, true).is_err());
    assert_eq!(fs::read(&dest)?, b"foreign");
    fs::remove_file(&dest)?;
    fs::remove_dir(dir)?;
    // Resume a direct writer stopped after mkdir, before opening its temporary file.
    let bytes = b"pending";
    store.destination(&id)?;
    fs::remove_dir(dir)?;
    store.encode(ObjectKind::Blob, bytes, id, &dest, None, None)?;
    data.clear();
    super::super::loose::read(&dest, &id, Some(&mut data))?;
    assert_eq!(data, bytes);
    fs::remove_file(&dest)?;
    fs::remove_dir(dir)?;
    fs::remove_file(source)?;
    fs::write(source, b"damaged")?;
    assert!(store.publish_pending(&id, source, &dest, true).is_err());
    assert!(!dir.exists());
    drop(batch);
    fs::remove_dir(root)?;
    Ok(())
}
