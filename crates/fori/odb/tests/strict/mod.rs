use super::{Repo, Test};
use fori_core::{HashKind, Id, ObjectKind, Sha1, Sha256};
use fori_odb::{FsckScope, ObjectStore, ReceiveOptions};
use std::fs;

struct Boundary<H: HashKind> {
    tip: Id<H>,
    parent: Id<H>,
}

impl<H: HashKind> fori_odb::Connectivity<H> for Boundary<H> {
    fn check(&mut self, id: &Id<H>, _: ObjectKind) -> fori_core::Result<()> {
        Err(id.missing())
    }
    fn check_parent(&mut self, tip: &Id<H>, parent: &Id<H>) -> fori_core::Result<()> {
        if (tip, parent) == (&self.tip, &self.parent) { Ok(()) } else { Err(parent.missing()) }
    }
}

#[test]
fn blob_none_marker_and_connectivity() -> Test {
    promisor::<Sha1>()?;
    promisor::<Sha256>()
}

fn promisor<H: HashKind>() -> Test {
    let source = Repo::new::<H>("promisor-source")?;
    let target = Repo::new::<H>("promisor-target")?;
    let store = ObjectStore::<H>::open(target.objects(), &Default::default())?;
    let blob = source.git(&["hash-object", "-w", "--stdin"], b"foo");
    let blob = Id::<H>::parse(blob.trim_ascii())?;
    let tree = source.git(&["mktree"], format!("100644 blob {blob}\tfile\n").as_bytes());
    let pack = source.git(&["pack-objects", "--stdout"], &tree);
    let tree = Id::<H>::parse(tree.trim_ascii())?;
    let msg = format!("{tree} refs/tags/snapshot\n").into_bytes();
    let mut opts = ReceiveOptions { strict: true, ..Default::default() };
    assert!(store.receive_pack(pack.as_slice(), &opts).is_err());
    opts.promisor = Some(msg.clone());
    let missing = source.git(&["mktree"], format!("040000 tree {tree}\tdir\n").as_bytes());
    let incomplete = source.git(&["pack-objects", "--stdout"], &missing);
    assert!(store.receive_pack(incomplete.as_slice(), &opts).is_err());
    let dir = target.objects().join("pack");
    assert_eq!(fs::read_dir(&dir)?.count(), 0);
    let verified = store.receive(pack.as_slice(), &opts)?.verify_tips(&mut &store, &[tree])?;
    let result = verified.install()?;
    let marker = dir.join(format!("pack-{}.promisor", result.checksum));
    assert_eq!(fs::read(&marker)?, msg);
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(fs::metadata(&marker)?.permissions().mode() & 0o777, 0o600);
    opts.promisor = Some(Vec::new());
    store.receive_pack(pack.as_slice(), &opts)?;
    assert_eq!(fs::read(&marker)?, msg);
    assert_eq!(store.header(&tree)?.0, ObjectKind::Tree);
    assert!(!store.contains(&blob)?);
    Ok(())
}

fn check<H: HashKind>() -> Test {
    let source = Repo::new::<H>("strict-source")?;
    let target = Repo::new::<H>("strict-target")?;
    let store = ObjectStore::<H>::open(target.objects(), &Default::default())?;
    let who = "A <a@example.org> 1000000000 +0000";
    // The empty tree is virtual. Both receivers must accept a commit
    // referring to it without the tree being sent in the pack.
    let empty = fori_core::hash_object::<H>(ObjectKind::Tree, b"")?;
    let body = format!("tree {empty}\nauthor {who}\ncommitter {who}\n\nempty\n");
    let id = source.git(&["hash-object", "-t", "commit", "-w", "--stdin"], body.as_bytes());
    let pack = source.git(&["pack-objects", "--stdout"], &id);
    let oracle = Repo::new::<H>("strict-virtual")?;
    oracle.git(&["index-pack", "--stdin", "--strict"], &pack);
    let opts = ReceiveOptions { strict: true, ..Default::default() };
    drop(store.receive(&pack[..], &opts)?.verify_tips(&mut &store, &[Id::parse(id.trim_ascii())?])?);
    // Preserve the missing-tree checks below with a real, nonempty tree.
    let linked = Id::<H>::parse(id.trim_ascii())?;
    let entry = [b"160000 sub\0".as_slice(), linked.as_bytes()].concat();
    let tree = source.git(&["hash-object", "-t", "tree", "-w", "--stdin"], &entry);
    let tree = Id::<H>::parse(tree.trim_ascii())?;
    let commit = format!("tree {tree}\nauthor {who}\ncommitter {who}\n\nmessage\n");
    let raw = source.git(&["hash-object", "-t", "commit", "-w", "--stdin"], commit.as_bytes());
    let commit = Id::<H>::parse(raw.trim_ascii())?;
    let pack = source.git(&["pack-objects", "--stdout"], &raw);
    let mut opts = ReceiveOptions { strict: true, ..Default::default() };
    assert!(store.receive_pack(&pack[..], &opts).is_err());
    assert!(store.receive(&pack[..], &Default::default())?.verify_tips(&mut &store, &[commit]).is_err());
    assert_eq!(fs::read_dir(target.objects().join("pack"))?.count(), 0);
    let child = format!("tree {tree}\nparent {commit}\nauthor {who}\ncommitter {who}\n\nchild\n");
    let tip = source.git(&["hash-object", "-t", "commit", "-w", "--stdin"], child.as_bytes());
    let tip = Id::<H>::parse(tip.trim_ascii())?;
    let mut boundary = Boundary { tip, parent: commit };
    let incomplete = source.git(&["pack-objects", "--stdout"], format!("{tip}\n").as_bytes());
    assert!(store.receive(&incomplete[..], &opts)?.verify_tips(&mut boundary, &[tip]).is_err());
    let shallow = source.git(&["pack-objects", "--stdout"], format!("{tip}\n{tree}\n").as_bytes());
    assert!(store.receive(&shallow[..], &opts)?.verify_tips(&mut &store, &[tip]).is_err());
    drop(store.receive(&shallow[..], &opts)?.verify_tips(&mut boundary, &[tip])?);
    assert_eq!(store.write(ObjectKind::Tree, &entry)?, tree);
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
    let blob = store.write(ObjectKind::Blob, b"link")?;
    for name in [".g\u{200d}it", "GIT~1.", "sub\\.git", "gitmod~1", "GI7EBA~1", ".gitmodules:stream"] {
        let bytes = [b"120000 ".as_slice(), name.as_bytes(), b"\0", blob.as_bytes()].concat();
        let raw = source.git(&["hash-object", "--literally", "-t", "tree", "-w", "--stdin"], &bytes);
        let pack = source.git(&["pack-objects", "--stdout"], &raw);
        assert!(store.receive(&pack[..], &opts)?.verify(&mut &store).is_err(), "{name}");
        assert!(!store.contains(&Id::parse(raw.trim_ascii())?)?);
    }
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
