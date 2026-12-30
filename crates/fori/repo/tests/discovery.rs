#![forbid(unsafe_code)]
use fori_repo::{RefStorage, Repository};
use std::{
    env, fs,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Command,
};
fn upstream() -> PathBuf {
    env::var_os("FORI_GIT")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git"))
}
fn git(dir: &Path, args: &[&str]) -> Vec<u8> {
    let out = Command::new(upstream())
        .current_dir(dir)
        .env_clear()
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(args)
        .output()
        .expect("set FORI_GIT to upstream Git");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    out.stdout
}
// Run inside the isolated child so neither the caller's environment nor a
// global config can redirect a candidate to a different worktree.
fn nested_probes(root: &Path) {
    let outer = root.join("normal");
    let sub = outer.join("sub");
    let inner = sub.join("short");
    let deep = inner.join("parent/child/longer-than-the-repository-name");
    fs::create_dir_all(&deep).expect("create nested working directory");
    let check = |worktree: &Path| {
        let repo = Repository::discover(&deep, &[]).expect("discover nearest valid repository");
        let layout = &repo.layout;
        assert_eq!(layout.worktree.as_deref(), Some(worktree));
        assert_eq!(layout.git_dir, worktree.join(".git"));
        assert_eq!(layout.common_dir, layout.git_dir);
        assert_eq!(layout.objects_dir, layout.common_dir.join("objects"));
        assert_eq!(layout.index_file, layout.git_dir.join("index"));
        assert_eq!(layout.prefix, git(&deep, &["rev-parse", "--show-prefix"]).trim_ascii_end());
        assert_eq!(
            layout.git_dir.as_os_str().as_bytes(),
            git(&deep, &["rev-parse", "--absolute-git-dir"]).trim_ascii_end()
        );
        let head = fs::read(layout.git_dir.join("HEAD")).expect("read selected HEAD");
        assert_eq!(repo.discovered_head(), Some(head.as_slice()));
    };
    // A bare candidate with a syntactically valid HEAD and objects but no
    // refs must not supply the enclosing repository's HEAD or object store.
    let partial = deep.parent().expect("nested parent");
    fs::write(partial.join("HEAD"), b"ref: refs/heads/decoy\n").expect("write decoy HEAD");
    fs::create_dir(partial.join("objects")).expect("create decoy object store");
    fs::create_dir(inner.join(".git")).expect("create incomplete repository");
    fs::write(inner.join(".git/HEAD"), b"invalid\n").expect("write invalid HEAD");
    check(&outer);
    fs::remove_dir_all(inner.join(".git")).expect("remove incomplete repository");
    git(&inner, &["init", "-q", "-b", "nested"]);
    check(&inner);
    fs::rename(inner.join(".git"), inner.join("saved")).expect("move nested repository");
    check(&outer);
    // A malformed gitfile is an error, not permission to keep ascending.
    fs::write(inner.join(".git"), b"not a gitfile\n").expect("write invalid gitfile");
    let err = Repository::discover(&deep, &[]).expect_err("reject invalid gitfile").to_string();
    assert!(err.contains("invalid gitfile format"));
    assert!(err.contains(&inner.join(".git").display().to_string()));
}

#[test]
fn layouts() {
    if let Some(root) = env::var_os("FORI_LAYOUT_FIXTURE") {
        let root = fs::canonicalize(root).unwrap();
        let cwd = root.join("normal/sub");
        // The empty global file and absent command parameters need no source slots.
        let next = |mut config: fori_repo::Config| {
            config.source(fori_repo::Source { scope: fori_repo::Scope::Command, file: None })
        };
        assert_eq!(next(fori_repo::Config::early(&cwd).unwrap()), 0);
        assert_eq!(next(fori_repo::Config::standalone(&cwd, &[]).unwrap()), 0);
        assert_eq!(next(fori_repo::Config::standalone(&cwd, &["a.b=x".into()]).unwrap()), 1);
        let layout = Repository::discover_with(
            &cwd,
            &fori_repo::DiscoverOptions {
                git_dir: Some(Path::new("../../meta")),
                worktree: Some(Path::new("..")),
                overrides: &["core.filemode=false".into()],
            },
        )
        .unwrap()
        .layout;
        for (flag, expected) in [
            ("--absolute-git-dir", layout.git_dir.as_os_str().as_bytes()),
            ("--show-toplevel", layout.worktree.as_ref().unwrap().as_os_str().as_bytes()),
            ("--show-prefix", layout.prefix.as_slice()),
        ] {
            assert_eq!(
                git(&cwd, &["--git-dir=../../meta", "--work-tree=..", "rev-parse", flag]).trim_ascii_end(),
                expected
            );
        }
        let bare = root.join("bare");
        let repo = Repository::discover(&bare, &[]).unwrap();
        assert_eq!(repo.config.get("probe.value"), Some(git(&bare, &["config", "probe.value"]).trim_ascii_end()));
        for name in ["normal/sub", "bare", "linked", "relative", "separate/sub", "sym", "symlink-dir/sub"] {
            let cwd = root.join(name);
            let repo = Repository::discover(&cwd, &[]).unwrap();
            let mut child = Command::new(upstream());
            repo.child_env(&mut child);
            let git_dir = child.get_envs().find(|(k, _)| *k == "GIT_DIR").and_then(|(_, v)| v);
            let l = repo.layout;
            assert_eq!(l.objects_dir, l.common_dir.join("objects"));
            if name == "normal/sub" {
                assert!(git_dir.is_none());
            } else if name == "symlink-dir/sub" {
                assert_eq!(git_dir, Some(l.git_dir.as_os_str()));
            }
            for (flag, p) in [("--git-dir", &l.git_dir), ("--git-common-dir", &l.common_dir)] {
                assert_eq!(
                    git(&cwd, &["rev-parse", "--path-format=absolute", flag]).trim_ascii_end(),
                    p.as_os_str().as_bytes()
                )
            }
            assert_eq!(git(&cwd, &["rev-parse", "--show-prefix"]).trim_ascii_end(), l.prefix);
            if name == "bare" {
                assert!(l.worktree.is_none());
                assert_eq!(l.ref_storage, RefStorage::Reftable);
                assert_eq!(l.format, fori_core::Format::Sha256)
            } else {
                assert_eq!(
                    git(&cwd, &["rev-parse", "--show-toplevel"]).trim_ascii_end(),
                    l.worktree.as_ref().unwrap().as_os_str().as_bytes()
                )
            }
            eprintln!(
                "rev-parse matched {name}: git={:?} common={:?} worktree={:?} prefix={:?}",
                l.git_dir.strip_prefix(&root).unwrap(),
                l.common_dir.strip_prefix(&root).unwrap(),
                l.worktree.as_ref().map(|w| w.strip_prefix(&root).unwrap()),
                String::from_utf8_lossy(&l.prefix)
            );
        }
        nested_probes(&root);
        return;
    }
    let root = env::temp_dir().join(format!("fori-layout-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    git(&root, &["init", "normal"]);
    git(&root, &["init", "-b", "main", "--bare", "--object-format=sha256", "--ref-format=reftable", "bare"]);
    git(&root, &["-C", "bare", "config", "includeIf.onbranch:main.path", "branch.conf"]);
    fs::write(root.join("bare/branch.conf"), b"[probe]\nvalue=branch\n").unwrap();
    git(&root, &["init", "sym"]);
    fs::remove_file(root.join("sym/.git/HEAD")).unwrap();
    std::os::unix::fs::symlink("refs/heads/main", root.join("sym/.git/HEAD")).unwrap();
    git(&root, &["init", "--separate-git-dir=meta", "separate"]);
    git(&root, &["-C", "normal", "worktree", "add", "--orphan", "-b", "other", "../linked"]);
    git(&root, &["-C", "normal", "worktree", "add", "--relative-paths", "--orphan", "-b", "relative", "../relative"]);
    git(&root, &["init", "symlink-dir"]);
    fs::rename(root.join("symlink-dir/.git"), root.join("symlink-meta")).unwrap();
    std::os::unix::fs::symlink("../symlink-meta", root.join("symlink-dir/.git")).unwrap();
    for p in ["normal/sub", "separate/sub", "symlink-dir/sub"] {
        fs::create_dir(root.join(p)).unwrap()
    }
    let status = Command::new(env::current_exe().unwrap())
        .env_clear()
        .env("HOME", &root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("FORI_GIT", upstream())
        .env("FORI_LAYOUT_FIXTURE", &root)
        .args(["--exact", "layouts"])
        .args(env::args().filter(|arg| arg == "--nocapture"))
        .status()
        .unwrap();
    fs::remove_dir_all(root).unwrap();
    assert!(status.success());
}
