#![forbid(unsafe_code)]
use fori_core::{Id, ObjectKind, Sha1};
use fori_index::Index;
use fori_repo::{Attribute, Repository};
use fori_work::{Cleaner, SnapshotAttributes};
use std::{env, fs, path::Path, process::Command};
#[test]
fn snapshots() {
    let git = env::var_os("FORI_GIT")
        .map(Into::into)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git"));
    if env::var_os("FORI_SNAPSHOT_CHILD").is_none() {
        let tmp = env::temp_dir().join(format!("fori-snapshot-{}", std::process::id()));
        fs::create_dir(&tmp).unwrap();
        let status = Command::new(env::current_exe().unwrap())
            .current_dir(&tmp)
            .env_clear()
            .env("HOME", &tmp)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("FORI_GIT", git)
            .env("FORI_SNAPSHOT_CHILD", "1")
            .args(["--exact", "snapshots"])
            .status()
            .unwrap();
        fs::remove_dir_all(tmp).unwrap();
        assert!(status.success());
        return;
    }
    let run = |args: &[&str]| {
        let out = Command::new(&git).args(args).output().expect("set FORI_GIT to upstream Git");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        out.stdout
    };
    run(&["init", "-q"]);
    fs::create_dir("dir").unwrap();
    run(&["config", "core.attributesFile", "~/.git/global-attributes"]);
    fs::write(".git/global-attributes", b"* origin=global external=home priority=low\n").unwrap();
    fs::write(".git/info/attributes", b"dir/* priority=info\n").unwrap();
    fs::write(".gitattributes", b"* origin=top priority=top\n").unwrap();
    fs::write("dir/.gitattributes", b"* origin=tree\n").unwrap();
    run(&["add", ".gitattributes", "dir/.gitattributes"]);
    let id = Id::<Sha1>::from_hex(run(&["write-tree"]).trim_ascii()).unwrap();
    fs::write("dir/.gitattributes", b"* origin=index\n").unwrap();
    run(&["add", "dir/.gitattributes"]);
    fs::write("dir/.gitattributes", b"* origin=disk\n").unwrap();
    let repo = Repository::discover(Path::new("."), &[]).unwrap();
    let index = Index::<Sha1>::parse(fs::read(".git/index").unwrap()).unwrap();
    let read = |id: &Id<Sha1>, out: &mut Vec<u8>| {
        let hex = id.to_string();
        let kind = ObjectKind::from_name(run(&["cat-file", "-t", &hex]).trim_ascii()).unwrap();
        *out = run(&["cat-file", kind.name(), &hex]);
        Ok(kind)
    };
    let mut tree = SnapshotAttributes::from_tree(&repo, id, read).unwrap();
    let mut staged = SnapshotAttributes::from_index(&repo, &index, read).unwrap();
    let mut work = Cleaner::with_blobs(&repo, &index, |id, out| read(id, out).map(|_| ())).unwrap();
    for name in ["dir/a", "b", "dir/c"] {
        let source = format!("--source={id}");
        for (flag, attr) in [
            (Some(source.as_str()), tree.query(name.as_bytes(), false).unwrap()),
            (Some("--cached"), staged.query(name.as_bytes(), false).unwrap()),
            (None, work.attributes(name.as_bytes(), false).unwrap()),
        ] {
            let mut args = vec!["check-attr", "-z"];
            args.extend(flag);
            args.extend(["origin", "external", "priority", "--", name]);
            let output = run(&args);
            let mut fields = output.split(|b| *b == 0);
            for key in [b"origin".as_slice(), b"external", b"priority"] {
                assert_eq!(fields.next(), Some(name.as_bytes()));
                assert_eq!(fields.next(), Some(key));
                assert_eq!(attr.get(key), Attribute::Value(fields.next().unwrap()), "{name} {flag:?}");
            }
        }
    }
    fs::remove_file("dir/.gitattributes").unwrap();
    let mut work = Cleaner::with_blobs(&repo, &index, |id, out| read(id, out).map(|_| ())).unwrap();
    assert_eq!(work.attributes(b"dir/a", false).unwrap().get(b"origin"), Attribute::Value(b"index"));
}
