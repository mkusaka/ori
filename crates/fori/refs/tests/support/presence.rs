use super::Image;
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
    let mut image = Image::new(format!("{header}{a}{b}{tag}").into_bytes());
    store.observe(query, &mut page, |aliases| {
        assert!(!aliases);
        Ok(&mut image)
    })?;
    assert_eq!(page.rows().count(), 0);
    for bad in [
        format!("{header}{a}{a}"),
        format!("{header}{b}{a}"),
        format!("{header}{tag}^bad\n"),
        format!("{header}{tag}bad\n"),
        format!("{tag}{a}{tag}"),
    ] {
        let mut invalid = Image::new(bad.into_bytes());
        assert!(store.observe(query, &mut page, |_| Ok(&mut invalid)).is_err());
    }
    fs::write(root.join("refs/heads/c"), b"ref: refs/heads/a\n")?;
    fs::write(root.join("refs/heads/d"), b"ref: refs/tags/v1\n")?;
    store.observe(query, &mut page, |aliases| {
        assert!(aliases);
        Ok(&mut image)
    })?;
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
    let mut image = Image::new(packed.into_bytes());
    store.observe(query, &mut page, |_| Ok(&mut image))?;
    assert_eq!(page.rows().next().map(|row| row.name), Some(key.as_bytes()));
    page.report_broken(b"refs/replace/broken");
    page.report_dangling(b"refs/replace/dangling");
    let mut observed = false;
    let mut empty = Image::default();
    let next = store.observe(query, &mut page, |_| {
        observed = true;
        Ok(&mut empty)
    })?;
    assert!(observed && next == crate::Next::Done);
    assert_eq!(page.rows().count() + page.broken().count() + page.dangling().count(), 0);
    let mut invalid = Image::new(b"bad\n".to_vec());
    assert!(store.observe(query, &mut page, |_| Ok(&mut invalid)).is_err());
    assert!(store.observe::<&mut Image>(query, &mut page, |_| Err(fori_core::Error::invalid("packed read"))).is_err());
    fs::create_dir_all(root.join("refs/replace"))?;
    fs::write(root.join(&key), b"ref: refs/heads/missing\n")?;
    store.observe(query, &mut page, |_| Ok(&mut empty))?;
    assert_eq!(page.dangling().collect::<Vec<_>>(), [key.as_bytes()]);
    fs::remove_dir_all(root)?;
    Ok(())
}

#[cfg(unix)]
#[test]
fn display_pages_seek_and_revalidate_the_packed_image() -> Result<(), Box<dyn std::error::Error>> {
    use crate::{Next, packed::DECODED};
    use std::fmt::Write;
    let root = std::env::temp_dir().join(format!("fori-page-seek-{}", std::process::id()));
    fs::create_dir(&root)?;
    fs::create_dir_all(root.join("refs/heads"))?;
    let store = Files::<fori_core::Sha1>::new(&root, &root).for_display();
    let packed = root.join("packed-refs");
    let a = "ab".repeat(20);
    let b = "cd".repeat(20);
    let mut image = String::from("# pack-refs with: sorted\n");
    for i in 0..515 {
        writeln!(image, "{a} refs/heads/p{i:03}")?;
    }
    fs::write(&packed, &image)?;
    let mut page = RefPage::default();
    let prefix = b"refs/heads/";
    DECODED.set(0);
    assert_eq!(store.read_batch(Query::Prefix { prefix, after: None }, &mut page)?, Next::More);
    assert_eq!(page.rows().count(), 512);
    let last = page.rows().next_back().ok_or("empty page")?.name.to_vec();
    assert_eq!(last, b"refs/heads/p511");
    let tail = Query::Prefix { prefix, after: Some(&last) };
    DECODED.set(0);
    assert_eq!(store.read_batch(tail, &mut page)?, Next::Done);
    assert_eq!(page.rows().count(), 3);
    assert_eq!(DECODED.get(), 3);
    let first = RefName::new(b"refs/heads/p000")?;
    let end = RefName::new(b"refs/heads/p514")?;
    let candidates = [end, first, end];
    DECODED.set(0);
    store.read_batch(Query::Candidates(&candidates), &mut page)?;
    assert!(page.rows().map(|r| r.name).eq(candidates.map(|key| key.as_bytes())));
    assert_eq!(DECODED.get(), 3);

    // A loose shadow and an alias behind the cursor must not invalidate the packed index.
    fs::write(root.join("refs/heads/p513"), format!("{b}\n"))?;
    fs::write(root.join("refs/heads/z"), b"ref: refs/heads/p000\n")?;
    DECODED.set(0);
    store.read_batch(tail, &mut page)?;
    assert_eq!(page.rows().map(|r| r.packed).collect::<Vec<_>>(), [true, false, true, true]);
    assert_eq!(DECODED.get(), 4);
    let draft = root.join("new");
    fs::write(&draft, image.replace(&a, &b))?;
    fs::rename(&draft, &packed)?;
    store.read_batch(tail, &mut page)?;
    assert_eq!(page.rows().count(), 4);
    assert!(page.rows().all(|r| r.id.hex().as_str() == b));
    fs::write(&draft, format!("{image}bad tail\n"))?;
    fs::rename(&draft, &packed)?;
    assert!(store.read_batch(tail, &mut page).is_err());
    assert_eq!(page.rows().count(), 0);
    assert!(store.read_batch(Query::Candidates(&candidates), &mut page).is_err());
    fs::remove_file(&packed)?;
    store.read_batch(tail, &mut page)?;
    assert_eq!(page.rows().count(), 1);
    assert_eq!(page.dangling().collect::<Vec<_>>(), [b"refs/heads/z".as_slice()]);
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
