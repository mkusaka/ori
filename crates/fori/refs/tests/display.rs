#![forbid(unsafe_code)]
use fori_core::{Id, Sha1};
use fori_refs::{Files, Query, RefName, RefPage, RefStore, Target};
use std::fs;

#[test]
fn display_notices_replacement_between_queries() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("fori-display-{}", std::process::id()));
    fs::create_dir(&root)?;
    let store = Files::<Sha1>::new(&root, &root).for_display();
    let name = RefName::new(b"refs/heads/x")?;
    let literal = RefName::new(b"x")?;
    assert!(store.read(name)?.is_none());
    assert!(store.read(literal)?.is_none());
    let mut page = RefPage::default();
    for hex in ["aa", "bb"] {
        let id = Id::<Sha1>::parse(hex.repeat(20).as_bytes())?;
        fs::write(root.join("new"), format!("# pack-refs with: sorted\n{id} refs/heads/x\n{id} x\n"))?;
        fs::rename(root.join("new"), root.join("packed-refs"))?;
        store.read_batch(Query::Prefix { prefix: b"refs/", after: None }, &mut page)?;
        assert_eq!(page.rows().next().map(|row| row.id), Some(id));
        assert!(matches!(store.read(name)?, Some(Target::Direct(actual, _)) if id == actual));
        assert_eq!(store.resolve(literal)?.id, Some(id));
        let loose = Id::parse("cc".repeat(20).as_bytes())?;
        fs::write(root.join("x"), format!("{loose}\n"))?;
        assert_eq!(store.resolve(literal)?.id, Some(loose));
        fs::remove_file(root.join("x"))?;
        assert_eq!(store.resolve(literal)?.id, Some(id));
        store.read_batch(Query::Candidates(&[name]), &mut page)?;
        assert_eq!(page.rows().next().map(|row| row.id), Some(id));
    }
    fs::remove_file(root.join("packed-refs"))?;
    assert!(store.read(name)?.is_none());
    assert!(store.read(literal)?.is_none());
    fs::remove_dir_all(root)?;
    Ok(())
}
