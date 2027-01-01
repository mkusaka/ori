#![forbid(unsafe_code)]
use fori_core::Sha1;
use fori_index::Image;
use fori_repo::Repository;
use fori_work::{Cleaner, ObservedRead};
use std::{fs, os::unix::fs::symlink, path::Path};

type Test = Result<(), Box<dyn std::error::Error>>;

fn fixture(case: &str, test: impl FnOnce(&Path, &mut Cleaner<'_, Sha1>) -> Test) -> Test {
    let root = std::env::temp_dir().join(format!("fori-observed-{case}-{}", std::process::id()));
    fs::create_dir_all(root.join(".git/objects"))?;
    fs::create_dir(root.join(".git/refs"))?;
    fs::write(root.join(".git/HEAD"), b"ref: refs/heads/main\n")?;
    fs::create_dir(root.join("dir"))?;
    fs::write(root.join("dir/file"), b"old bytes")?;
    let repo = Repository::discover(&root, &[])?;
    let index = Image::empty();
    let result = test(&root, &mut Cleaner::new(&repo, &index)?);
    fs::remove_dir_all(root)?;
    result
}

#[test]
fn vanished_file_is_missing_only_for_observation() -> Test {
    fixture("file", |root, cleaner| {
        let stat = cleaner.stat(b"dir/file")?.ok_or("old file")?;
        fs::remove_file(root.join("dir/file"))?;
        let mut bytes = vec![1];
        assert!(cleaner.read(b"dir/file", &stat, &mut bytes).is_err());
        assert!(matches!(cleaner.read_observed(b"dir/file", &stat, &mut bytes)?, ObservedRead::Missing));
        assert!(bytes.is_empty());
        Ok(())
    })
}

#[test]
fn vanished_parent_does_not_reuse_its_open_descriptor() -> Test {
    fixture("parent", |root, cleaner| {
        let stat = cleaner.stat(b"dir/file")?.ok_or("old file")?;
        fs::rename(root.join("dir"), root.join("old"))?;
        symlink("old", root.join("dir"))?;
        let mut bytes = Vec::new();
        assert!(matches!(cleaner.read_observed(b"dir/file", &stat, &mut bytes)?, ObservedRead::Missing));
        assert!(bytes.is_empty());
        Ok(())
    })
}

#[test]
fn replaced_parent_reopens_after_caching_its_identity() -> Test {
    fixture("swapped-parent", |root, cleaner| {
        let stat = cleaner.stat(b"dir/file")?.ok_or("old file")?;
        let mut bytes = Vec::new();
        assert!(matches!(cleaner.read_observed(b"dir/file", &stat, &mut bytes)?, ObservedRead::Content(_)));
        assert_eq!(bytes, b"old bytes");
        fs::rename(root.join("dir"), root.join("old"))?;
        fs::create_dir(root.join("dir"))?;
        fs::write(root.join("dir/file"), b"new bytes")?;
        assert!(matches!(cleaner.read_observed(b"dir/file", &stat, &mut bytes)?, ObservedRead::Content(_)));
        assert_eq!(bytes, b"new bytes");
        Ok(())
    })
}

#[test]
fn replacement_type_is_read_without_following_its_link() -> Test {
    fixture("type", |root, cleaner| {
        let stat = cleaner.stat(b"dir/file")?.ok_or("old file")?;
        fs::remove_file(root.join("dir/file"))?;
        symlink("nonexistent", root.join("dir/file"))?;
        let mut bytes = Vec::new();
        assert!(cleaner.read(b"dir/file", &stat, &mut bytes).is_err());
        let ObservedRead::Content(read) = cleaner.read_observed(b"dir/file", &stat, &mut bytes)? else {
            return Err("expected a symlink observation".into());
        };
        assert_eq!(read.stat.mode & 0o170000, 0o120000);
        assert_eq!(bytes, b"nonexistent");
        Ok(())
    })
}

#[test]
fn resized_file_yields_the_observed_bytes_and_size() -> Test {
    fixture("size", |root, cleaner| {
        let stat = cleaner.stat(b"dir/file")?.ok_or("old file")?;
        fs::write(root.join("dir/file"), b"new")?;
        let mut bytes = Vec::new();
        let ObservedRead::Content(read) = cleaner.read_observed(b"dir/file", &stat, &mut bytes)? else {
            return Err("expected the resized file".into());
        };
        assert_eq!(read.stat.stat.size, 3);
        assert_eq!(bytes, b"new");
        Ok(())
    })
}
