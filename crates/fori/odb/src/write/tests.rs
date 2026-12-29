use super::*;
use fori_core::Sha256;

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
    fs::remove_dir(dir)?;
    store.publish_pending(&id, source, &dest)?;
    let mut data = Vec::new();
    super::super::loose::read(&dest, &id, Some(&mut data))?;
    assert_eq!(data, b"pending");
    fs::remove_file(&dest)?;
    fs::write(&dest, b"foreign")?;
    assert!(store.publish_pending(&id, source, &dest).is_err());
    assert_eq!(fs::read(&dest)?, b"foreign");
    fs::remove_file(&dest)?;
    fs::remove_dir(dir)?;
    fs::remove_file(source)?;
    fs::write(source, b"damaged")?;
    assert!(store.publish_pending(&id, source, &dest).is_err());
    assert!(!dir.exists());
    drop(batch);
    fs::remove_dir(root)?;
    Ok(())
}
