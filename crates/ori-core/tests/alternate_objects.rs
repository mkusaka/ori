use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use ori_core::hash::HashKind;
use ori_core::object::{GitObject, ObjectKind, write_loose};
use ori_core::repo::{InitOptions, Repository, init_at};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct TempTree(PathBuf);

impl TempTree {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "ori-alternate-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn reads_and_abbreviates_objects_from_alternate_stores() {
    let temp = TempTree::new();
    let primary = temp.0.join("primary");
    let alternate = temp.0.join("alternate-objects");
    fs::create_dir_all(&alternate).unwrap();
    init_at(
        &primary,
        &InitOptions {
            quiet: true,
            ..InitOptions::default()
        },
    )
    .unwrap();
    let repo = Repository::open(primary.join(".git"), Some(primary.clone())).unwrap();
    let object = GitObject {
        kind: ObjectKind::Blob,
        data: b"stored only in alternate\n".to_vec(),
    };
    let oid = write_loose(&alternate, &object, HashKind::Sha1).unwrap();
    fs::write(
        repo.objects_dir().join("info/alternates"),
        format!("{}\n", alternate.display()),
    )
    .unwrap();

    assert_eq!(repo.read_object(&oid).unwrap().data, object.data);
    assert_eq!(
        repo.resolve_object_prefix(&oid.to_hex()[..10]).unwrap(),
        oid
    );
    assert!(repo.all_object_ids().unwrap().contains(&oid));
}

#[test]
fn replace_refs_redirect_object_reads() {
    let temp = TempTree::new();
    let root = temp.0.join("repo");
    init_at(
        &root,
        &InitOptions {
            quiet: true,
            ..InitOptions::default()
        },
    )
    .unwrap();
    let repo = Repository::open(root.join(".git"), Some(root.clone())).unwrap();
    let original = repo
        .write_object(&GitObject {
            kind: ObjectKind::Blob,
            data: b"before\n".to_vec(),
        })
        .unwrap();
    let replacement = repo
        .write_object(&GitObject {
            kind: ObjectKind::Blob,
            data: b"after\n".to_vec(),
        })
        .unwrap();
    let ref_path = repo.common_dir.join("refs/replace").join(original.to_hex());
    fs::create_dir_all(ref_path.parent().unwrap()).unwrap();
    fs::write(ref_path, format!("{replacement}\n")).unwrap();

    assert_eq!(repo.read_object(&original).unwrap().data, b"after\n");
}
