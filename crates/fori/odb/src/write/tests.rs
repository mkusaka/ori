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
    {
        // The first large page needs the inventory even with only one unique ID.
        let mut batch = store.transaction();
        let repeated = [(&b"repeated"[..], None); 32];
        batch.write_blobs(&repeated)?;
        assert_eq!(batch.pending.len(), 1);
        assert!(batch.fanout.is_some());
    }
    for publish in [false, true] {
        let mut batch = store.transaction();
        assert_eq!(batch.write_blobs(&input)?, ids);
        assert_eq!(batch.pending.len(), 46);
        assert!(batch.fanout.is_some());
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
    assert_eq!(retry.reused_loose.len(), 46);
    fs::remove_file(loose_path(&root, &ids[1]))?;
    assert!(retry.commit().is_err());
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn streamed_blob_keeps_reads_bounded_until_commit() -> std::result::Result<(), Box<dyn std::error::Error>> {
    struct Count(usize);
    impl Read for Count {
        fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
            assert!(into.len() <= 32 * 1024);
            self.0 += 1;
            into.fill(b'x');
            Ok(into.len())
        }
    }
    let guard = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let root = guard.path().with_extension("objects");
    fs::create_dir(&root)?;
    let store = ObjectStore::<Sha256>::open(&root, &Default::default())?;
    let mut tx = store.transaction();
    let mut input = Count(0);
    let size = 64 * 1024 + 1;
    let id = tx.write_blob_stream(size, &mut input)?;
    assert_eq!(input.0, 3);
    assert!(!loose_path(&root, &id).exists());
    tx.commit()?;
    assert_eq!(store.header(&id)?, (ObjectKind::Blob, size));
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn freshening_a_detached_loose_inode_does_not_authorize_reuse() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let guard = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let root = guard.path().with_extension("objects");
    fs::create_dir(&root)?;
    let store = ObjectStore::<Sha256>::open(&root, &Default::default())?;
    let id = store.write(ObjectKind::Blob, b"existing loose bytes")?;
    let path = loose_path(&root, &id);
    let held = fs::File::open(&path)?;
    let mut batch = store.transaction();
    assert_eq!(batch.write(ObjectKind::Blob, b"existing loose bytes")?, id);
    held.set_modified(std::time::UNIX_EPOCH)?;
    assert_eq!(batch.write(ObjectKind::Blob, b"existing loose bytes")?, id);
    assert_eq!(held.metadata()?.modified()?, std::time::UNIX_EPOCH);
    batch.commit()?;
    assert!(held.metadata()?.modified()? > std::time::UNIX_EPOCH);
    assert!(touch_open_loose(&path, &held));
    fs::remove_file(&path)?;
    assert!(renew(&held).is_ok());
    assert!(!touch_open_loose(&path, &held));
    assert_eq!(store.write(ObjectKind::Blob, b"existing loose bytes")?, id);
    assert!(!touch_open_loose(&path, &held));
    assert!(path.is_file());
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn private_directory_cleanup_warns_only_for_a_leftover() -> Result<()> {
    let file = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let path = file.path().to_owned();
    let mut warnings = Vec::new();
    private::warn(&path, fs::remove_dir(&path), &mut warnings);
    assert!(warnings.starts_with(b"warning: unable to remove '"));
    drop(file);
    private::warn(&path, fs::remove_dir(&path), &mut warnings);
    assert_eq!(String::from_utf8_lossy(&warnings).lines().count(), 1);
    Ok(())
}

#[test]
fn staged_replacement_is_not_published_or_removed() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let guard = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let root = guard.path().with_extension("objects");
    fs::create_dir(&root)?;
    let store = ObjectStore::<Sha256>::open(&root, &Default::default())?;
    for replace_dir in [false, true] {
        let mut batch = store.transaction();
        let id = batch.write(ObjectKind::Blob, b"ours")?;
        assert!(batch.fanout.is_none());
        let dir = batch.private_dir()?.to_owned();
        let source = fs::read_dir(&dir)?.next().ok_or("empty staging directory")??.path();
        let peer = vec![b'x'; source.metadata()?.len() as usize];
        let saved = root.join("saved");
        if replace_dir {
            fs::rename(&dir, &saved)?;
            fs::create_dir(&dir)?;
        } else {
            fs::rename(&source, &saved)?;
        }
        fs::write(&source, &peer)?;
        let inode = source.metadata()?.ino();
        let result = batch.commit();
        assert!(!loose_path(&root, &id).exists(), "published a peer file");
        assert!(result.is_err());
        assert_eq!(source.metadata()?.ino(), inode);
        assert_eq!(fs::read(&source)?, peer);
        fs::remove_dir_all(dir)?;
        if replace_dir {
            fs::remove_dir_all(saved)?;
        } else {
            fs::remove_file(saved)?;
        }
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn staged_edit_requires_valid_object_bytes() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let guard = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let root = guard.path().with_extension("objects");
    fs::create_dir(&root)?;
    let store = ObjectStore::<Sha256>::open(&root, &Default::default())?;
    let mut batch = store.transaction();
    let id = batch.write(ObjectKind::Blob, b"first")?;
    let path = batch.pending.get(&id).ok_or("not staged")?.path.clone();
    let peer = vec![0; path.metadata()?.len() as usize];
    fs::set_permissions(&path, Permissions::from_mode(0o600))?;
    fs::write(&path, &peer)?;
    fs::File::open(&path)?.set_modified(std::time::UNIX_EPOCH)?;
    assert!(batch.commit().is_err());
    assert!(!loose_path(&root, &id).exists());
    assert_eq!(fs::read(&path)?, peer);
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn abort_keeps_a_replacement_directory() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let guard = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let root = guard.path().with_extension("objects");
    fs::create_dir(&root)?;
    let store = ObjectStore::<Sha256>::open(&root, &Default::default())?;
    let mut batch = store.transaction();
    let id = batch.write(ObjectKind::Blob, b"aborted")?;
    let path = batch.private_dir()?.to_owned();
    let moved = root.join("moved");
    fs::rename(&path, &moved)?;
    fs::create_dir(&path)?;
    let peer = path.metadata()?.ino();
    drop(batch);
    assert_eq!(path.metadata()?.ino(), peer);
    assert!(!loose_path(&root, &id).exists());
    // The pinned directory, not the replacement, held the private file.
    fs::remove_dir(moved)?;
    fs::remove_dir(path)?;
    fs::remove_dir(root)?;
    Ok(())
}

#[test]
fn exclusive_publication_does_not_replace_existing_object_names() -> std::result::Result<(), Box<dyn std::error::Error>>
{
    let guard = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let root = guard.path().with_extension("objects");
    fs::create_dir(&root)?;
    let store = ObjectStore::<Sha256>::open(&root, &Default::default())?;
    let mut batch = store.transaction();
    let id = batch.write(ObjectKind::Blob, b"ours")?;
    let source = batch.pending.get(&id).ok_or("not staged")?;
    let path = source.path.clone();
    let dest = store.destination(&id)?;
    let mode = Publish::Move { freshen: true };
    fs::write(&dest, b"peer")?;
    assert!(store.publish_in(&id, source, &dest, mode, None).is_err());
    assert_eq!(fs::read(&dest)?, b"peer");
    fs::remove_file(&dest)?;
    assert!(store.publish_in(&id, source, &dest, mode, None)?);
    let moved = source.moved();
    if moved {
        assert!(!path.exists());
        fs::write(&path, b"replacement")?;
    }
    drop(batch);
    if moved {
        assert_eq!(fs::read(path)?, b"replacement");
    }
    let mut actual = Vec::new();
    assert_eq!(store.read(&id, &mut actual)?, ObjectKind::Blob);
    assert_eq!(actual, b"ours");
    fs::remove_dir_all(root)?;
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
    let inode = dir.symlink_metadata()?.ino();
    // Publication must use the directory a concurrent writer already made.
    assert_eq!(store.open_bucket(dir)?.metadata()?.ino(), inode);
    let mut cached = None;
    store.publish_in(&id, source, &dest, Publish::Link { freshen: true }, Some(&mut cached))?;
    fs::remove_file(&dest)?;
    fs::remove_dir(dir)?;
    // A peer substitutes a link after destination selection. Neither path may publish through it.
    let elsewhere = root.join("elsewhere");
    fs::create_dir(&elsewhere)?;
    std::os::unix::fs::symlink(&elsewhere, dir)?;
    assert!(store.publish_pending(&id, source, &dest, true).is_err());
    assert!(store.publish_in(&id, source, &dest, Publish::Link { freshen: true }, Some(&mut cached)).is_err());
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
    let staged = source.path.clone();
    fs::remove_file(&staged)?;
    fs::write(&staged, b"damaged")?;
    assert!(store.publish_pending(&id, source, &dest, true).is_err());
    assert!(!dest.exists());
    fs::remove_dir(dir)?;
    drop(batch);
    assert_eq!(fs::read(&staged)?, b"damaged");
    fs::remove_file(&staged)?;
    fs::remove_dir(staged.parent().ok_or("missing staging directory")?)?;
    fs::remove_dir(root)?;
    Ok(())
}
