#![forbid(unsafe_code)]
use fori_repo::Repository;
use std::{env, fs, os::unix::ffi::OsStrExt, path::Path, process::Command};
#[test]
fn layouts() {
    let git = env::var_os("FORI_GIT")
        .map(Into::into)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git"));
    if let Some(expected) = env::var_os("FORI_ENV_RESULT") {
        let repo = Repository::discover(Path::new("."), &[]);
        let result = Command::new(&git)
            .args([
                "rev-parse",
                "--path-format=absolute",
                "--git-dir",
                "--git-common-dir",
                "--show-prefix",
                "--git-path",
                "index",
                "--git-path",
                "objects",
            ])
            .output()
            .unwrap();
        assert_eq!(result.status.success(), expected != "error", "{}", String::from_utf8_lossy(&result.stderr));
        assert_eq!(repo.is_ok(), result.status.success(), "{repo:?}");
        let Ok(repo) = repo else { return };
        let l = repo.layout;
        let mut lines = result.stdout.split(|c| *c == b'\n');
        for actual in [
            l.git_dir.as_os_str().as_bytes(),
            l.common_dir.as_os_str().as_bytes(),
            &l.prefix,
            l.index_file.as_os_str().as_bytes(),
            l.objects_dir.as_os_str().as_bytes(),
        ] {
            assert_eq!(actual, lines.next().unwrap(), "{}", String::from_utf8_lossy(&result.stdout))
        }
        let top = Command::new(&git).args(["rev-parse", "--show-toplevel"]).output().unwrap();
        assert_eq!(top.status.success(), l.worktree.is_some());
        if let Some(w) = l.worktree {
            assert_eq!(w.as_os_str().as_bytes(), top.stdout.trim_ascii_end())
        }
        if env::var_os("GIT_ALTERNATE_OBJECT_DIRECTORIES").is_some() {
            assert_eq!(l.alternates, vec![l.git_dir.join("alt:one"), l.git_dir.join("alt2")])
        }
        return;
    }
    let tmp = env::temp_dir().join(format!("fori-env-{}", std::process::id()));
    fs::create_dir(&tmp).unwrap();
    let root = tmp.canonicalize().unwrap();
    let home = root.to_str().unwrap();
    let isolated = |cmd: &mut Command| {
        cmd.env_clear().env("HOME", home).env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_CONFIG_GLOBAL", "/dev/null");
    };
    let run = |args: &[&str]| {
        let mut cmd = Command::new(&git);
        isolated(&mut cmd);
        let output = cmd.current_dir(&root).args(args).output().expect("set FORI_GIT to upstream git");
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr))
    };
    run(&["init", "normal"]);
    run(&["init", "--bare", "bare"]);
    run(&["init", "--bare", "other"]);
    for dir in ["normal/a/b", "normal/.git/alt:one", "normal/.git/alt2", "normal/.git/store", "separate"] {
        fs::create_dir_all(root.join(dir)).unwrap()
    }
    let check = |cwd: &str, vars: &[(&str, &str)], expected: &str| {
        let mut cmd = Command::new(env::current_exe().unwrap());
        isolated(&mut cmd);
        let out = cmd
            .current_dir(root.join(cwd))
            .env("FORI_ENV_RESULT", expected)
            .env("FORI_GIT", &git)
            .envs(vars.iter().copied())
            .args(["--exact", "layouts"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{cwd} {vars:?}: {} {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    };
    let safe = |cwd: &str, key: &str, value: &str, expected: &str| {
        check(
            cwd,
            &[
                ("GIT_CONFIG_COUNT", "1"),
                ("GIT_CONFIG_KEY_0", key),
                ("GIT_CONFIG_VALUE_0", value),
                ("GIT_TEST_ASSUME_DIFFERENT_OWNER", if key == "safe.directory" { "true" } else { "false" }),
            ],
            expected,
        )
    };
    check("normal/a/b", &[("GIT_INDEX_FILE", "other-index")], "ok");
    check("normal/a/b", &[("GIT_DIR", "../../.git"), ("GIT_WORK_TREE", "../..")], "ok");
    check("normal", &[("GIT_DIR", ".git"), ("GIT_IMPLICIT_WORK_TREE", "0")], "ok");
    check("normal", &[("GIT_COMMON_DIR", "../other")], "ok");
    check(
        "normal",
        &[("GIT_OBJECT_DIRECTORY", ".git/store"), ("GIT_ALTERNATE_OBJECT_DIRECTORIES", "\".git/alt:one\":.git/alt2")],
        "ok",
    );
    check("normal/a/b", &[("GIT_CEILING_DIRECTORIES", &format!("{home}/normal"))], "error");
    check("normal/a/b", &[("GIT_CEILING_DIRECTORIES", home)], "ok");
    check("normal", &[("GIT_TEST_ASSUME_DIFFERENT_OWNER", "true")], "error");
    safe("normal", "safe.directory", ".", "ok");
    safe("normal/a", "safe.directory", ".", "error");
    safe("normal/a", "safe.directory", "~/normal", "ok");
    safe("normal/a", "safe.directory", &format!("{home}/*"), "ok");
    safe("bare", "safe.bareRepository", "explicit", "error");
    safe("bare", "safe.bareRepository", "all", "ok");
    safe("normal/.git", "safe.bareRepository", "explicit", "ok");
    safe("normal", "core.bare", "true", "ok");
    safe("normal", "core.bare", "foo", "error");
    run(&["-C", "normal", "config", "core.worktree", "../../separate"]);
    check("normal", &[], "ok");
    for (version, extension, expected) in [
        (0, "objectStorage=files", "error"),
        (1, "objectStorage=files", "ok"),
        (1, "objectStorage=unknown", "error"),
        (0, "relativeWorktrees=false", "error"),
        (0, "submodulePathConfig=false", "error"),
        (0, "compatObjectFormat=sha256", "error"),
        (0, "unknown=test", "ok"),
        (1, "unknown=test", "error"),
        (2, "unknown=test", "error"),
    ] {
        fs::write(
            root.join("bare/config"),
            format!("[core]\nrepositoryformatversion={version}\nbare=true\n[extensions]\n{extension}\n"),
        )
        .unwrap();
        check("bare", &[], expected)
    }
    fs::remove_dir_all(root).unwrap();
}
