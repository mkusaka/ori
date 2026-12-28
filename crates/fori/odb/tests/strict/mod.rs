use super::{Repo, Test};
use fori_core::{HashKind, Id, ObjectKind, Sha1, Sha256};
use fori_odb::{FsckScope, ObjectStore, ReceiveOptions};
use std::fs;

fn check<H: HashKind>() -> Test {
    let source = Repo::new::<H>("strict-source")?;
    let target = Repo::new::<H>("strict-target")?;
    let store = ObjectStore::<H>::open(target.objects(), &Default::default())?;
    let tree = source.git(&["mktree"], b"");
    let tree = Id::<H>::parse(tree.trim_ascii())?;
    let who = "A <a@example.org> 1000000000 +0000";
    let commit = format!("tree {tree}\nauthor {who}\ncommitter {who}\n\nmessage\n");
    let raw = source.git(&["hash-object", "-t", "commit", "-w", "--stdin"], commit.as_bytes());
    let commit = Id::<H>::parse(raw.trim_ascii())?;
    let pack = source.git(&["pack-objects", "--stdout"], &raw);
    let mut opts = ReceiveOptions { strict: true, ..Default::default() };
    assert!(store.receive_pack(&pack[..], &opts).is_err());
    assert!(store.receive(&pack[..], &Default::default())?.verify_tips(&mut &store, &[commit]).is_err());
    assert_eq!(fs::read_dir(target.objects().join("pack"))?.count(), 0);
    assert_eq!(store.write(ObjectKind::Tree, b"")?, tree);
    assert!(store.receive(&pack[..], &Default::default())?.verify_tips(&mut &store, &[Id::null()]).is_err());
    let checked = store.receive(&pack[..], &opts)?.verify_tips(&mut &store, &[commit, tree])?;
    assert!(checked.contains(&commit));
    assert!(!checked.contains(&tree));
    checked.install()?;
    assert_eq!(store.header(&commit)?.0, ObjectKind::Commit);
    let missing = format!("tree {tree}\ncommitter {who}\n\nno author\n");
    let id = source.git(&["hash-object", "--literally", "-t", "commit", "-w", "--stdin"], missing.as_bytes());
    let bad = source.git(&["pack-objects", "--stdout"], &id);
    let verified = store.receive(&bad[..], &Default::default())?.verify_tips(&mut &store, &[])?;
    drop(verified);
    assert!(store.receive_pack(&bad[..], &opts).is_err());
    let config = [
        (b"fsck.missingauthor".as_slice(), Some(b"error".as_slice())),
        (b"receive.fsck.missingauthor", Some(b"ignore")),
    ];
    opts.fsck.configure::<H>(FsckScope::Fetch, &target.0, config)?;
    assert!(store.receive_pack(&bad[..], &opts).is_err());
    opts.fsck.configure::<H>(FsckScope::Receive, &target.0, config)?;
    store.receive_pack(&bad[..], &opts)?;
    opts.fsck.configure::<H>(FsckScope::Local, &target.0, config)?;
    assert!(store.receive_pack(&bad[..], &opts).is_err());
    fs::write(target.0.join("skip"), &id)?;
    opts.fsck.setting::<H>(b"skiplist", b"skip", &target.0)?;
    store.receive_pack(&bad[..], &opts)?;
    let tree = [b"040000 subtree\0".as_slice(), tree.as_bytes()].concat();
    let raw = source.git(&["hash-object", "--literally", "-t", "tree", "-w", "--stdin"], &tree);
    let padded = source.git(&["pack-objects", "--stdout"], &raw);
    assert!(store.receive_pack(&padded[..], &opts).is_err());
    opts.fsck.set("zeroPaddedFilemode", "ignore")?;
    opts.fsck.set("largePathname", "error:6")?;
    assert!(store.receive_pack(&padded[..], &opts).is_err());
    opts.fsck.set("largePathname", "error:7")?;
    store.receive_pack(&padded[..], &opts)?;
    source.git(&["index-pack", "--stdin", "--strict=zeroPaddedFilemode=ignore,largePathname=error:7"], &padded);
    Ok(())
}
#[test]
fn sha1() -> Test {
    check::<Sha1>()
}
#[test]
fn sha256() -> Test {
    check::<Sha256>()
}
