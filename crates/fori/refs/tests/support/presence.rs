use crate::{Files, RefName, RefStore};
use std::fs;

#[test]
fn raw_presence_survives_packing_and_keeps_dangling_aliases() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("fori-ref-presence-{}", std::process::id()));
    fs::create_dir(&root)?;
    let store = Files::<fori_core::Sha1>::new(&root, &root);
    fs::create_dir_all(root.join("refs/heads"))?;
    let missing = RefName::new(b"refs/heads/missing")?;
    let alias = RefName::new(b"refs/heads/alias")?;
    let x = RefName::new(b"refs/heads/x")?;
    let names = [missing, alias, x, missing, x];
    fs::write(root.join("refs/heads/alias"), b"ref: refs/heads/missing\n")?;
    fs::write(root.join("refs/heads/x"), format!("{}\n", "ab".repeat(20)))?;
    let present = store.presence(&names, || {
        let old = store.packed()?;
        store.pack_refs(|_| Ok(None))?;
        Ok(old)
    })?;
    assert_eq!(present, [false, true, true, false, true]);
    assert!(!root.join("refs/heads/x").exists());
    assert_eq!(store.present(&names)?, present);
    fs::write(root.join("packed-refs"), b"bad\n")?;
    assert_eq!(store.present(&[alias])?, [true]);
    assert!(store.present(&names).is_err());
    fs::remove_dir_all(root)?;
    Ok(())
}
