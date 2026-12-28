#![forbid(unsafe_code)]
use fori_core::{HashKind, Sha1, Sha256};
use fori_index::{Image, Timestamp};
use fori_repo::Repository;
use fori_work::{CacheUpdate, Untracked, scan, status_scan};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, SystemTime},
};
fn git() -> PathBuf {
    env::var_os("FORI_GIT")
        .map(Into::into)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git"))
}
fn run(args: &[&str]) -> Vec<u8> {
    let out = Command::new(git()).args(args).output().expect("set FORI_GIT to upstream Git");
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    out.stdout
}
fn expected(mode: Untracked) -> Vec<Vec<u8>> {
    let flag = if mode == Untracked::Normal { "-unormal" } else { "-uall" };
    run(&["--no-optional-locks", "-c", "core.untrackedcache=false", "status", "--porcelain=v2", "-z", flag])
        .split(|b| *b == 0)
        .filter_map(|v| v.strip_prefix(b"? ").map(Vec::from))
        .collect()
}
fn check<H: HashKind>(mode: Untracked, setting: &str, expected_action: &str) {
    let want = expected(mode);
    let repo =
        Repository::discover(Path::new("."), &[format!("core.untrackedCache={setting}").into()]).expect("discover");
    // Make index and directory mtimes distinct without sleeping for a second.
    let now = SystemTime::now() + Duration::from_secs(5);
    let time =
        Timestamp { sec: now.duration_since(SystemTime::UNIX_EPOCH).expect("unix time").as_secs() as u32, nsec: 0 };
    let image = Image::<H>::open(fs::read(".git/index").expect("index"), time, false).expect("parse");
    let plain = scan(&repo, &image, mode).expect("plain");
    let (result, update) = status_scan(&repo, &image, mode, time).expect("cached");
    assert_eq!(plain.tracked, result.tracked);
    assert_eq!(plain.untracked.iter().collect::<Vec<_>>(), want);
    assert_eq!(result.untracked.iter().collect::<Vec<_>>(), want);
    let (action, payload) = match &update {
        CacheUpdate::Keep => ("keep", None),
        CacheUpdate::Remove => ("remove", None),
        CacheUpdate::Replace(bytes) => ("replace", Some(bytes.as_slice())),
        CacheUpdate::IfWriting(bytes) => ("optional", Some(bytes.as_slice())),
    };
    assert_eq!(action, expected_action, "{mode:?} {setting}");
    if action != "keep" && action != "optional" {
        let mut bytes = vec![];
        image
            .splice(&[], &Default::default())
            .expect("plan")
            .with_untracked(payload)
            .expect("payload")
            .write(None, &mut bytes)
            .expect("encode");
        fs::write(".git/index", bytes).expect("publish");
    }
    fs::File::options().write(true).open(".git/index").expect("index").set_modified(now).expect("time");
    let output = run(&["--no-optional-locks", "status", "--porcelain=v2", "-z"]);
    assert_eq!(output.split(|b| *b == 0).filter_map(|v| v.strip_prefix(b"? ")).collect::<Vec<_>>(), want);
}
fn alternate<H: HashKind>(format: &str, mode: Untracked) {
    run(&["init", "-q", &format!("--object-format={format}")]);
    run(&["config", "status.showuntrackedfiles", if mode == Untracked::All { "all" } else { "normal" }]);
    for dir in ["a/b", "new/deep", "empty"] {
        fs::create_dir_all(dir).expect("mkdir");
    }
    fs::write("a/b/file", []).expect("tracked");
    run(&["add", "a/b/file"]);
    run(&["config", "core.untrackedCache", "true"]);
    run(&["status"]);
    run(&["status"]);
    check::<H>(mode, "true", "keep");
    check::<H>(mode, "false", "remove");
    run(&["config", "--unset", "core.untrackedCache"]);
    fs::write("new/deep/file", []).expect("nested");
    fs::write("a/untracked", []).expect("untracked");
    fs::write(".gitignore", b"*.tmp\n").expect("rules");
    fs::write("a/b/.gitignore", b"hidden\n").expect("rules");
    fs::write("a/b/hidden", []).expect("hidden");
    check::<H>(mode, "keep", "keep");
    check::<H>(mode, "true", "replace");
    check::<H>(mode, "true", "keep");
    fs::write("empty/file", []).expect("added");
    check::<H>(mode, "keep", "optional");
    run(&["config", "core.untrackedcache", "true"]);
    run(&["status", "--porcelain=v2", "-z"]);
    check::<H>(mode, "true", "keep");
    fs::write("a/b/.gitignore", b"otherx\n").expect("rule edit");
    check::<H>(mode, "true", "replace");
    fs::remove_file("new/deep/file").expect("remove");
    check::<H>(mode, "true", "replace");
    fs::write(".git/info/exclude", b"empty/\n").expect("global edit");
    check::<H>(mode, "true", "replace");
    fs::write(".gitignore", b"a/untracked\n").expect("rule edit");
    check::<H>(mode, "true", "replace");
    if mode == Untracked::Normal {
        for sub in ["one", "two"] {
            fs::create_dir_all(format!("pair/{sub}")).expect("mkdir");
            fs::write(format!("pair/{sub}/file"), []).expect("leaf");
        }
        check::<H>(mode, "true", "replace");
        let index =
            Image::<H>::open(fs::read(".git/index").expect("read"), Timestamp::default(), false).expect("image");
        let cache = index.untracked().expect("valid").expect("cache");
        let pair = cache.child(0, b"pair").expect("pair");
        let witness = cache.directories[pair].names().next().expect("cached child");
        fs::remove_file(format!("pair/{}file", String::from_utf8_lossy(witness))).expect("remove witness");
        check::<H>(mode, "true", "replace");
    }
    check::<H>(mode, "false", "remove");
}
#[test]
fn cache() {
    if let Ok(case) = env::var("FORI_CACHE_CHILD") {
        let mode = if case.ends_with("all") { Untracked::All } else { Untracked::Normal };
        if case.starts_with("sha1") {
            alternate::<Sha1>("sha1", mode)
        } else {
            alternate::<Sha256>("sha256", mode)
        }
        return;
    }
    for case in ["sha1-normal", "sha256-all"] {
        let root = env::temp_dir().join(format!("fori-cache-{}-{case}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let status = Command::new(env::current_exe().unwrap())
            .env_clear()
            .current_dir(&root)
            .env("HOME", &root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("FORI_GIT", git())
            .env("FORI_CACHE_CHILD", case)
            .args(["--exact", "cache"])
            .status()
            .unwrap();
        fs::remove_dir_all(root).unwrap();
        assert!(status.success());
    }
}
