use crate::{Files, Query, RefName, RefPage, RefStore};
use std::fs;

#[test]
fn prefix_keeps_alias_targets_and_checks_skipped_records() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("fori-ref-prefix-{}", std::process::id()));
    fs::create_dir(&root)?;
    fs::create_dir_all(root.join("refs/heads"))?;
    let store = Files::<fori_core::Sha1>::new(&root, &root);
    let mut page = RefPage::default();
    let query = Query::Prefix { prefix: b"refs/heads/", after: Some(b"refs/heads/b") };
    let id = "ab".repeat(20);
    let header = "# pack-refs with: sorted\n";
    let a = format!("{id} refs/heads/a\n");
    let b = format!("{id} refs/heads/b\n");
    let tag = format!("{id} refs/tags/v1\n");
    let image = format!("{header}{a}{b}{tag}");
    store.observe(query, &mut page, || Ok(image.as_bytes()))?;
    assert_eq!(page.rows().count(), 0);
    for bad in [
        format!("{header}{a}{a}"),
        format!("{header}{b}{a}"),
        format!("{header}{tag}^bad\n"),
        format!("{header}{tag}bad\n"),
        format!("{tag}{a}{tag}"),
    ] {
        assert!(store.observe(query, &mut page, || Ok(bad.as_bytes())).is_err());
    }
    fs::write(root.join("refs/heads/c"), b"ref: refs/heads/a\n")?;
    fs::write(root.join("refs/heads/d"), b"ref: refs/tags/v1\n")?;
    store.observe(query, &mut page, || Ok(image.as_bytes()))?;
    assert_eq!(
        page.rows().map(|r| (r.name, r.packed)).collect::<Vec<_>>(),
        [(b"refs/heads/c".as_slice(), true), (b"refs/heads/d".as_slice(), true)]
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn empty_prefix_result_still_observes_packed_errors_and_clears_prior_rows() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("fori-empty-prefix-{}", std::process::id()));
    fs::create_dir(&root)?;
    let store = Files::<fori_core::Sha1>::new(&root, &root);
    let mut page = RefPage::default();
    let query = Query::Prefix { prefix: b"refs/replace/", after: None };
    let key = format!("refs/replace/{}", "cd".repeat(20));
    let packed = format!("{} {key}\n", "ab".repeat(20));
    store.observe(query, &mut page, || Ok(packed.as_bytes()))?;
    assert_eq!(page.rows().next().map(|row| row.name), Some(key.as_bytes()));
    page.report_broken(b"refs/replace/broken");
    page.report_dangling(b"refs/replace/dangling");
    let mut observed = false;
    let next = store.observe(query, &mut page, || {
        observed = true;
        Ok(b"".as_slice())
    })?;
    assert!(observed && next == crate::Next::Done);
    assert_eq!(page.rows().count() + page.broken().count() + page.dangling().count(), 0);
    assert!(store.observe(query, &mut page, || Ok(b"bad\n".as_slice())).is_err());
    assert!(store.observe::<Vec<u8>>(query, &mut page, || Err(fori_core::Error::invalid("packed read"))).is_err());
    fs::create_dir_all(root.join("refs/replace"))?;
    fs::write(root.join(&key), b"ref: refs/heads/missing\n")?;
    store.observe(query, &mut page, || Ok(b"".as_slice()))?;
    assert_eq!(page.dangling().collect::<Vec<_>>(), [key.as_bytes()]);
    fs::remove_dir_all(root)?;
    Ok(())
}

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
