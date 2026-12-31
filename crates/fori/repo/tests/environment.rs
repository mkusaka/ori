#![forbid(unsafe_code)]
use fori_repo::Repository;
use std::{env, fs, os::unix::ffi::OsStrExt, path::Path, process::Command};
#[test]
fn layouts() {
    let git = env::var_os("FORI_GIT")
        .map(Into::into)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git"));
    if let Some(expected) = env::var_os("FORI_ENV_RESULT") {
        if expected == "child" {
            let cwd = env::current_dir().unwrap();
            let child = Repository::discover_child(&cwd, &[]).unwrap();
            assert_eq!(child.layout.worktree.as_ref(), Some(&cwd));
            assert_eq!(child.layout.git_dir, cwd.join(".git"));
            assert_eq!(child.layout.common_dir, cwd.join(".git"));
            assert_eq!(child.layout.index_file, cwd.join(".git/index"));
            assert_eq!(child.layout.objects_dir, cwd.join(".git/objects"));
            assert!(child.layout.alternates.is_empty());
            assert!(Repository::discover_child(&cwd.join("a"), &[]).is_err());
            let modules = cwd.join(".git/modules");
            let admin = modules.join("retained");
            let retained = Repository::discover_absorbed(&admin, &[]).unwrap();
            assert_eq!(retained.layout.worktree, None);
            assert_eq!(retained.layout.git_dir, admin);
            assert_eq!(retained.layout.common_dir, admin);
            assert_eq!(retained.layout.index_file, admin.join("index"));
            assert_eq!(retained.layout.objects_dir, admin.join("objects"));
            assert!(retained.layout.alternates.is_empty());
            assert_eq!(retained.local_env("GIT_DIR"), None);
            assert!(!retained.optional_locks);
            for invalid in ["retained/objects", "link", "redirect", "shared"] {
                assert!(Repository::discover_absorbed(&modules.join(invalid), &[]).is_err(), "{invalid}");
            }
            let mut command = Command::new(&git);
            child.child_env(&mut command);
            for key in [
                "GIT_INDEX_FILE",
                "GIT_OBJECT_DIRECTORY",
                "GIT_ALTERNATE_OBJECT_DIRECTORIES",
                "GIT_COMMON_DIR",
                "GIT_WORK_TREE",
                "GIT_NO_REPLACE_OBJECTS",
                "GIT_REPLACE_REF_BASE",
                "GIT_SHALLOW_FILE",
                "GIT_GRAFT_FILE",
            ] {
                assert!(env::var_os(key).is_some());
                assert_eq!(child.local_env(key), None);
                assert_eq!(retained.local_env(key), None);
                assert!(command.get_envs().any(|(name, value)| name == key && value.is_none()), "{key}");
            }
            let output = command.args(["rev-parse", "--show-toplevel"]).output().unwrap();
            assert!(output.status.success(), "{output:?}");
            assert_eq!(output.stdout.trim_ascii_end(), cwd.as_os_str().as_bytes());
            return;
        }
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
        if let Err(err) = &repo
            && let Ok(message) = env::var("FORI_GITFILE_ERROR")
        {
            assert!(err.to_string().contains(&message), "{err}");
            assert!(String::from_utf8_lossy(&result.stderr).contains(&message));
        }
        let Ok(repo) = repo else { return };
        if expected == "dot" {
            assert!(repo.dot_git_here());
            assert_eq!(Command::new(&git).args(["rev-parse", "--git-dir"]).output().unwrap().stdout, b".git\n");
        }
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
            let counts = Command::new(&git).args(["count-objects", "-v"]).output().unwrap();
            assert!(counts.status.success());
            let paths = counts.stdout.split(|b| *b == b'\n').filter_map(|line| line.strip_prefix(b"alternate: "));
            assert_eq!(l.alternates.len(), 2);
            assert!(paths.eq(l.alternates.iter().map(|p| p.as_os_str().as_bytes())));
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
    let modules = root.join("normal/.git/modules");
    fs::create_dir(&modules).unwrap();
    run(&["init", "--separate-git-dir=normal/.git/modules/retained", "gone"]);
    run(&["-C", "gone", "config", "core.worktree", "../../../gone"]);
    fs::remove_dir_all(root.join("gone")).unwrap();
    std::os::unix::fs::symlink("retained", modules.join("link")).unwrap();
    fs::write(modules.join("redirect"), b"gitdir: retained\n").unwrap();
    fs::create_dir(modules.join("shared")).unwrap();
    fs::copy(modules.join("retained/HEAD"), modules.join("shared/HEAD")).unwrap();
    fs::write(modules.join("shared/commondir"), b"../retained\n").unwrap();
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
        );
        if !vars.is_empty() {
            eprintln!("rev-parse matched {cwd} {vars:?}: {expected}");
        }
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
    std::os::unix::fs::symlink("../.git", root.join("normal/a/.git")).unwrap();
    check("normal/a", &[], "dot");
    let marker = root.join("normal/a/.git");
    fs::remove_file(&marker).unwrap();
    assert!(Command::new("mkfifo").arg(&marker).status().unwrap().success());
    check("normal/a", &[("FORI_GITFILE_ERROR", "not a regular file")], "error");
    fs::rename(&marker, root.join("normal/a/fifo")).unwrap();
    std::os::unix::fs::symlink("fifo", &marker).unwrap();
    check("normal/a", &[("FORI_GITFILE_ERROR", "not a regular file")], "error");
    fs::remove_file(&marker).unwrap();
    fs::write(&marker, b"garbage\n").unwrap();
    check("normal/a", &[("FORI_GITFILE_ERROR", "invalid gitfile format")], "error");
    for target in ["b", "missing"] {
        fs::write(&marker, format!("gitdir: {target}\n")).unwrap();
        check("normal/a", &[("FORI_GITFILE_ERROR", "gitfile does not point to a valid repository")], "error");
    }
    fs::remove_file(&marker).unwrap();
    check("normal/a", &[("GIT_DIR", "../.git"), ("GIT_WORK_TREE", "absent")], "ok");
    check("normal/a", &[("GIT_DIR", "../.git"), ("GIT_WORK_TREE", "absent/sub")], "error");
    fs::write(root.join(".gitconfig"), b"[malformed").unwrap();
    check("normal", &[("GIT_CONFIG_GLOBAL", ""), ("GIT_CONFIG_SYSTEM", ""), ("GIT_CONFIG_NOSYSTEM", "0")], "ok");
    fs::remove_file(root.join(".gitconfig")).unwrap();
    // Ownership is decided before setup changes the configuration directory.
    let relative = [("GIT_CONFIG_GLOBAL", "trust"), ("GIT_TEST_ASSUME_DIFFERENT_OWNER", "true")];
    fs::write(root.join("normal/trust"), b"[safe]\n directory = *\n").unwrap();
    check("normal/a", &relative, "error");
    fs::rename(root.join("normal/trust"), root.join("normal/a/trust")).unwrap();
    check("normal/a", &relative, "ok");
    fs::remove_file(root.join("normal/a/trust")).unwrap();
    check("normal/a/b", &[("GIT_INDEX_FILE", "other-index")], "ok");
    check("normal/a/b", &[("GIT_DIR", "../../.git"), ("GIT_WORK_TREE", "../..")], "ok");
    check("normal", &[("GIT_DIR", ".git"), ("GIT_IMPLICIT_WORK_TREE", "0")], "ok");
    check("normal", &[("GIT_COMMON_DIR", "../other")], "ok");
    check(
        "normal",
        &[
            ("GIT_DIR", "../other"),
            ("GIT_COMMON_DIR", "../other"),
            ("GIT_WORK_TREE", ".."),
            ("GIT_INDEX_FILE", "../other/index"),
            ("GIT_OBJECT_DIRECTORY", "../other/objects"),
            ("GIT_ALTERNATE_OBJECT_DIRECTORIES", "../bare/objects"),
            ("GIT_NO_REPLACE_OBJECTS", "1"),
            ("GIT_REPLACE_REF_BASE", "refs/custom/"),
            ("GIT_SHALLOW_FILE", "../other/shallow"),
            ("GIT_GRAFT_FILE", "../other/info/grafts"),
        ],
        "child",
    );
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
    safe("bare", "safe.bareRepository", "EXPLICIT", "error");
    safe("bare", "safe.bareRepository", "", "error");
    check("bare", &[("GIT_CONFIG_PARAMETERS", "'safe.bareRepository'")], "error");
    safe("normal/.git", "safe.bareRepository", "explicit", "ok");
    safe("normal", "core.bare", "true", "ok");
    safe("normal", "core.bare", "foo", "error");
    run(&["-C", "normal", "config", "core.worktree", "../../separate"]);
    check("normal", &[], "ok");
    eprintln!("rev-parse matched core.worktree=../../separate");
    for (version, extension, expected) in [
        (0, "noop", "ok"),
        (1, "noop-v1", "ok"),
        (1, "worktreeConfig=true", "ok"),
        (1, "partialClone=origin", "ok"),
        (1, "partialClone", "error"),
        (1, "preciousObjects=true", "ok"),
        (1, "preciousObjects=wrong", "error"),
        (1, "objectFormat=sha256", "ok"),
        (1, "objectFormat=other", "error"),
        (1, "refStorage=files", "ok"),
        (1, "refStorage=unknown", "error"),
        (0, "objectStorage=files", "error"),
        (1, "objectStorage=files", "ok"),
        (1, "objectStorage=unknown", "error"),
        (0, "relativeWorktrees=false", "error"),
        (0, "submodulePathConfig=false", "error"),
        (1, "submodulePathConfig=true", "ok"),
        (1, "submodulePathConfig=wrong", "error"),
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
        check("bare", &[], expected);
        eprintln!("rev-parse matched format v{version} {extension}: {expected}");
    }
    fs::remove_dir_all(root).unwrap();
}
