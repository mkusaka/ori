//! Compares what is known about submodules and done to them with upstream.
//! The commands of ours are in examples/test_tool/submodule.rs; those that they
//! run in the submodules are upstream's.

mod upstream;

use upstream::Repo;

const FILE: (&str, &str) = ("GIT_ALLOW_PROTOCOL", "file");

/// Runs both, which must agree, and returns the output.
#[track_caller]
fn same(repo: &Repo, ours: &[&str], program: &str, theirs: &[&str], input: &str) -> String {
    let file = repo.dir.join(".gitmodules");
    let before = std::fs::read(&file).ok();
    let got = repo.ours(&[&["submodule"], ours].concat(), &[FILE], input.as_bytes());
    let after = std::fs::read(&file).ok();
    if let Some(before) = before.filter(|before| after.as_ref() != Some(before)) {
        std::fs::write(&file, before).unwrap();
    }
    let want = repo.run(program, theirs, &[FILE], input.as_bytes());
    assert_eq!(after, std::fs::read(&file).ok(), "{ours:?}: .gitmodules");
    let show = |out: &std::process::Output| {
        let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        format!("{:?}\n{stdout}--\n{stderr}", out.status.code())
    };
    assert_eq!(show(&got), show(&want), "{ours:?} vs {program} {theirs:?}");
    String::from_utf8_lossy(&want.stdout).into_owned()
}

const HELPER: &str = "t/helper/test-tool";

/// `test-tool submodule` of both.
#[track_caller]
fn helper(repo: &Repo, args: &[&str], input: &str) -> String {
    same(repo, args, HELPER, &[&["submodule"], args].concat(), input)
}

/// A superproject with the submodules `sub`, `dir/other` and in `sub` the
/// submodule `nested`. The names of the objects are the same each time. The commit before the last one has an older `sub`, the
/// first one has none.
fn superproject(name: &str, format: &str) -> Option<Repo> {
    let repo = Repo::new(name, format)?;
    let git = |args: &[&str]| drop(repo.git_with(args, &[FILE], b""));
    for source in ["n", "s", "o"] {
        git(&["init", "-q", "-b", "main", "--object-format", format, &format!(".git/src/{source}")]);
        repo.write(&format!(".git/src/{source}/file"), "one\n");
        git(&["-C", &format!(".git/src/{source}"), "add", "file"]);
        git(&["-C", &format!(".git/src/{source}"), "commit", "-q", "-m", "one"]);
    }
    git(&["-C", ".git/src/s", "submodule", "--quiet", "add", "./../n", "nested"]);
    git(&["-C", ".git/src/s", "commit", "-q", "-m", "nested"]);
    repo.write("top", "top\n");
    repo.write(".gitignore", "*.o\n");
    repo.commit("none", 1112910001, 1112910001);
    git(&["submodule", "--quiet", "add", "./.git/src/s", "sub"]);
    git(&["submodule", "--quiet", "add", "--name", "the other", "./.git/src/o", "dir/other"]);
    git(&["submodule", "--quiet", "update", "--init", "--recursive"]);
    repo.commit("added", 1112910002, 1112910002);
    repo.write("sub/file", "two\n");
    git(&["-C", "sub", "commit", "-q", "-a", "-m", "two"]);
    repo.commit("changed", 1112910003, 1112910003);
    Some(repo)
}

fn shell(repo: &Repo, script: &str) -> Vec<u8> {
    let out = repo.run("/bin/sh", &["-ec", script], &[FILE], b"");
    assert!(out.status.success(), "{script}: {}", String::from_utf8_lossy(&out.stderr));
    out.stdout
}

/// Everything about the submodules that functions may change.
fn state(repo: &Repo) -> String {
    let show = r#"find . -name .git -prune -o -type f -print | LC_ALL=C sort
        { ls .gitmodules sub/.git sub/nested/.git dir/other/.git sub/file
            find .git/modules sub/.git dir/other/.git \( -name config -o -name HEAD \) -print | LC_ALL=C sort
        } 2>/dev/null | while read -r f; do echo "== $f"; if test -f "$f"; then cat "$f"; fi; done
        for d in sub sub/nested dir/other
        do test -e "$d/.git" && echo "== $d" && git -C "$d" status --porcelain=2 --branch &&
            git -C "$d" show-ref; done; true"#;
    String::from_utf8_lossy(&shell(repo, show)).replace(repo.dir.to_str().unwrap(), "<repo>")
}

/// Does the same in two equal repositories and compares the results.
fn in_both(name: &str, prepare: &str, theirs: &[&str], ours: &[&[&str]]) -> Option<()> {
    let repos = [superproject(&format!("{name}-theirs"), "sha1")?, superproject(&format!("{name}-ours"), "sha1")?];
    repos.iter().for_each(|repo| drop(shell(repo, prepare)));
    let before = state(&repos[0]);
    assert_eq!(state(&repos[1]), before, "{name}: before");
    let want = repos[0].run("git", theirs, &[FILE], b"");
    let mut ok = true;
    let mut messages = String::new();
    for args in ours {
        // The first one may be a command of upstream.
        let got = match args {
            ["git", args @ ..] => repos[1].run("git", args, &[FILE], b""),
            _ => repos[1].ours(&[&["submodule"], *args].concat(), &[FILE], b""),
        };
        ok &= got.status.success();
        messages += &String::from_utf8_lossy(&got.stderr);
    }
    let stderr = String::from_utf8_lossy(&want.stderr);
    assert_eq!(ok, want.status.success(), "{name}: {messages}\n--\n{stderr}");
    let (got, want) = (state(&repos[1]), state(&repos[0]));
    let differ = got.lines().zip(want.lines()).position(|(got, want)| got != want);
    if differ.is_some() || got.len() != want.len() {
        let near = |s: &str| {
            let lines = s.lines().skip(differ.unwrap_or(usize::MAX).saturating_sub(9)).take(12);
            lines.collect::<Vec<_>>().join("\n  ")
        };
        panic!("{name}:\n ours:\n  {}\n theirs:\n  {}\n{messages}\n--\n{stderr}", near(&got), near(&want));
    }
    if name.starts_with("absorb") || name.starts_with("fetch") {
        let plain = |s: &str, repo: &Repo| {
            let messages = s.lines().filter(|line| name.starts_with("absorb") || line.starts_with("Fetching"));
            messages.collect::<Vec<_>>().join("\n").replace(repo.dir.to_str().unwrap(), "<repo>")
        };
        assert_eq!(plain(&messages, &repos[1]), plain(&stderr, &repos[0]), "{name}");
    }
    Some(())
}

#[test]
fn names_and_urls() {
    let Some(repo) = Repo::new("submodule-names", "sha1") else { return };
    let names = "valid\nvalid/with/paths\n\n../foo\n/../foo\n..\\foo\n\\..\\foo\nfoo/..\nfoo/../\nfoo\\..\nfoo\\..\\\n\
        foo/../bar\n..\n...\na..\n..a\na/..b/c\n/\n-x\n";
    helper(&repo, &["check-name"], names);
    let urls = "./bar/baz/foo.git\nhttps://example.com/foo.git\nhttp://example.com:80/deeper/foo.git\n-a./foo\n\
        ../../..//test/foo.git\n../../../../../:localhost:8080/foo.git\n..\\../.\\../:example.com/foo.git\n\
        ./%0ahost=example.com/foo.git\nhttps://one.example.com/evil?%0ahost=two.example.com\n\
        https:///example.com/foo.git\nhttp://example.com:test/foo.git\nhttps::example.com/foo.git\n\
        http:::example.com/foo.git\n../a\n../\n..\n./../../x:y\nhttps:/x\nhttp:\nhttp://\nhttps://[::1]:3/x\n\
        ftps://x%0a/\nftp://host/%0A\ngit@host:path\nssh://h/%zz\n./%zz\nhttps://u:p@h/x\nhttps::\n/abs/%0a\n\n\
        ext::sh -c x\nhttps://h/%00x\n./%00%0a\n../..//..///:x\n./a/../../:x\n";
    helper(&repo, &["check-url"], urls);
}

#[test]
fn configuration() {
    for format in ["sha1", "sha256"] {
        let Some(repo) = superproject("submodule-config", format) else { return };
        let lookup = |args: &[&str]| {
            let theirs = [&["submodule-config"], args].concat();
            let theirs = repo.run(HELPER, &theirs, &[], b"");
            let ours = repo.ours(&[&["submodule", "config"], args].concat(), &[], b"");
            let text = |s: &[u8]| String::from_utf8_lossy(s).into_owned();
            let file = std::fs::read(repo.dir.join(".gitmodules")).unwrap_or_default();
            let what = format!("{args:?} with {:?}: {}", text(&file), text(&ours.stderr));
            assert_eq!(text(&ours.stdout), text(&theirs.stdout), "{what}");
            // Upstream shows its usage, too.
            let first = |s: &[u8]| text(s).lines().filter(|line| !line.starts_with("Usage: ")).collect::<String>();
            assert_eq!(first(&ours.stderr), first(&theirs.stderr), "{args:?}");
            assert_eq!(ours.status.code(), theirs.status.code(), "{args:?}");
        };
        let all = |commit: &str| {
            for path in ["sub", "dir/other", "the other", "none", "x"] {
                lookup(&[commit, path]);
                lookup(&["--name", commit, path]);
            }
        };
        repo.git(&["tag", "good"]);
        for commit in ["", "HEAD", "HEAD~2"] {
            all(commit);
        }
        lookup(&["", "sub", "HEAD", "dir/other", "HEAD~1", "sub"]);

        for (key, value) in [("submodule.sub.path", "x"), ("submodule.sub.url", "u"), ("submodule.new.path", "none")] {
            helper(&repo, &["config-set", key, value], "");
            helper(&repo, &["config-list", key], "");
            all("");
        }
        helper(&repo, &["config-unset", "submodule.sub.path"], "");
        helper(&repo, &["config-unset", "submodule.sub.path"], "");
        helper(&repo, &["config-list", "submodule.sub.path"], "");
        helper(&repo, &["config-writeable"], "");
        all("");

        // Values that are wrong in various ways, in the work tree and in commits.
        for (i, broken) in [
            "[submodule \"sub\"]\n path = sub\n path = other\n url = -x\n ignore = nonsense\n update = !sh\n",
            "[submodule \"sub\"]\n path\n url\n",
            "[submodule \"sub\"]\n path = -x\n url = ./x\n[submodule \"b\"]\n path = sub\n",
            "[submodule \"../sub\"]\n path = sub\n[submodule]\n path = x\n[submodule \"\"]\n path = x\n",
            "[submodule \"sub\"]\n path = sub\n fetchRecurseSubmodules = on-demand\n shallow = true\n branch = a\n branch\n",
            "[submodule \"sub\"]\n path = sub\n fetchRecurseSubmodules = nonsense\n",
            "[submodule \"sub\"]\n path = sub\n shallow = nonsense\n",
            "[submodule \"sub\"]\n path = sub\n ignore = all\n ignore = none\n url = a\n url = b\n",
            "[submodule \"sub\"]\n path = sub\n update = nonsense\n",
            "[submodule \"sub\"\n path = sub\n",
        ]
        .iter()
        .enumerate()
        {
            repo.write(".gitmodules", broken);
            repo.git(&["add", ".gitmodules"]);
            repo.git(&["commit", "-q", "-m", &format!("broken {i}")]);
            all("");
            all("HEAD");
        }
        lookup(&["good", "sub", "HEAD", "sub"]);
        lookup(&["HEAD", "sub", "good", "sub"]);

        // Not in the work tree, then in the index only, and unmerged.
        repo.git(&["checkout", "-q", "good", "--", ".gitmodules"]);
        std::fs::remove_file(repo.dir.join(".gitmodules")).unwrap();
        all("");
        helper(&repo, &["config-list", "submodule.sub.path"], "");
        let writeable = |code| {
            helper(&repo, &["config-writeable"], "");
            assert_eq!(repo.ours(&["submodule", "config-writeable"], &[], b"").status.success(), code);
        };
        writeable(false);
        repo.git(&["rm", "-q", "--cached", ".gitmodules"]);
        writeable(false);
        all("");
        repo.git(&["checkout", "-q", "good", "--", ".gitmodules"]);
        let blob = repo.text(&["rev-parse", "good:.gitmodules"]);
        let unmerged = format!("0 {} 0\t.gitmodules\n100644 {blob} 1\t.gitmodules\n", "0".repeat(blob.len()));
        repo.git_with(&["update-index", "--index-info"], &[], unmerged.as_bytes());
        all("");

        let nested = |path: &str, key: &str| {
            let theirs = repo.run(HELPER, &["submodule-nested-repo-config", path, key], &[], b"");
            let ours = repo.ours(&["submodule", "nested-config", path, key], &[], b"");
            assert_eq!(ours.stdout, theirs.stdout, "{path} {key}");
            assert_eq!(ours.status.code(), theirs.status.code(), "{path} {key}");
        };
        nested("sub", "submodule.nested.path");
        nested("sub", "submodule.none.path");
        nested("none", "submodule.nested.path");
        // Without a work tree of its own.
        std::fs::remove_dir_all(repo.dir.join("sub")).unwrap();
        nested("sub", "submodule.nested.path");
    }
}

#[test]
fn active() {
    let Some(repo) = superproject("submodule-active", "sha1") else { return };
    let check = || ["sub", "dir/other", "none"].iter().for_each(|path| drop(helper(&repo, &["is-active", path], "")));
    check();
    repo.git(&["config", "submodule.sub.active", "false"]);
    check();
    repo.git(&["config", "--unset", "submodule.sub.url"]);
    repo.git(&["config", "submodule.sub.active", "true"]);
    check();
    repo.git(&["config", "--unset", "submodule.sub.active"]);
    check();
    repo.git(&["config", "submodule.active", "s*"]);
    check();
    repo.git(&["config", "--add", "submodule.active", ":(exclude)sub"]);
    repo.git(&["config", "--add", "submodule.active", "dir"]);
    check();
}

#[test]
fn work_trees() {
    let Some(repo) = superproject("submodule-worktrees", "sha1") else { return };
    // Inside of the superproject, and of others.
    let at = |dir: &str| {
        let show = ["-C", dir, "rev-parse", "--show-superproject-working-tree"];
        let want = repo.run("git", &show, &[], b"");
        let ours = std::process::Command::new(repo_tool())
            .args(["submodule", "superproject"])
            .env("GIT_EXEC_PATH", repo.text(&["--exec-path"]))
            .env("PATH", format!("{}:/usr/bin:/bin", repo.text(&["--exec-path"])))
            .current_dir(repo.dir.join(dir))
            .output()
            .unwrap();
        let text = |s: &[u8]| String::from_utf8_lossy(s).into_owned();
        assert_eq!(text(&ours.stdout), text(&want.stdout), "{dir}: {}", text(&ours.stderr));
        assert_eq!(ours.status.code(), want.status.code(), "{dir}");
        !want.stdout.is_empty()
    };
    repo.git(&["init", "-q", "unrelated"]);
    assert!(at("sub") && at("sub/nested") && at("dir/other") && !at(".") && !at("unrelated"));
    std::fs::remove_dir_all(repo.dir.join("unrelated")).unwrap();

    // Kinds of changes in them.
    let modified = |path: &str| {
        let status = repo.text(&["status", "--porcelain=2", "--", path]);
        let state = status.split(' ').nth(2).unwrap_or("S...").to_owned();
        let out = repo.ours(&["submodule", "modified", path], &[], b"");
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end(), &state[2..], "{path}: {status}");
        // What it refuses to remove, apart from a new commit, which is not checked here.
        let refused = !repo.run("git", &["rm", "-n", "-q", path], &[], b"").status.success();
        let bad = repo.ours(&["submodule", "bad-to-remove", path], &[], b"").status.code();
        assert_eq!(bad, Some(i32::from(refused)), "{path}: {status}");
        state
    };
    assert_eq!(modified("sub"), "S...");
    repo.write("sub/nested/new", "x");
    assert_eq!(modified("sub"), "S..U");
    repo.write("sub/nested/file", "changed\n");
    assert_eq!(modified("sub"), "S.MU");
    std::fs::remove_file(repo.dir.join("sub/nested/new")).unwrap();
    assert_eq!(modified("sub"), "S.M.");
    repo.git(&["-C", "sub/nested", "checkout", "-q", "file"]);
    repo.write("dir/other/ignored.o", "x");
    modified("dir/other");
    repo.write("dir/other/new", "x");
    assert_eq!(modified("dir/other"), "S..U");
    repo.git(&["-C", "dir/other", "mv", "file", "renamed"]);
    assert_eq!(modified("dir/other"), "S.MU");
}

fn repo_tool() -> std::path::PathBuf {
    let exe = std::env::current_exe().unwrap();
    exe.ancestors().map(|p| p.join("examples/test_tool")).find(|p| p.is_file()).unwrap()
}

/// Gives submodules git directories of their own.
const EXPAND: &str = r#"for d in sub/nested sub dir/other; do
    g=$(cd "$d" && sed 's/gitdir: //' .git); (cd "$d" && g=$(cd "$g" && pwd) && rm .git && mv "$g" .git &&
    sed '/worktree = /d' .git/config >.git/c && mv .git/c .git/config); done"#;

#[test]
fn absorbing() {
    let absorb = |name: &str, prepare: &str, path: &str| {
        in_both(name, prepare, &["submodule", "absorbgitdirs", path], &[&["absorb", path]])
    };
    let _ = absorb("absorb-done", "", "sub")
        .and_then(|()| absorb("absorb-other", EXPAND, "dir/other"))
        .and_then(|()| absorb("absorb-nested", EXPAND, "sub"));
}

/// Runs `git checkout --recurse-submodules` with these arguments.
fn checkout<'a>(args: &[&'a str]) -> Vec<&'a str> {
    [&["-c", "submodule.recurse=true", "checkout", "-q"], args].concat()
}

/// The commits of `sub`, the older one first, and of `dir/other`.
fn commits(name: &str) -> Option<[String; 3]> {
    let repo = superproject(name, "sha1")?;
    Some(["HEAD~1:sub", "HEAD:sub", "HEAD:dir/other"].map(|name| repo.text(&["rev-parse", name])))
}

const STAGED: &str = "echo x >>sub/file && git -C sub add file";

#[test]
fn moving() {
    let Some([old, new, _]) = commits("move-ids") else { return };
    let back = ["git", "checkout", "-q", "HEAD~1"];
    let older = ["move-head", "sub", &new, &old];
    let theirs = checkout(&["HEAD~1"]);
    in_both("move-back", "", &theirs, &[&back, &older]);
    in_both("move-embedded", EXPAND, &theirs, &[&back, &older]);
    in_both("move-staged", STAGED, &theirs, &[&older]);
    in_both("move-changed", "echo x >>sub/file", &theirs, &[&older]);
    in_both("move-inactive", "git config submodule.sub.active false", &theirs, &[&back, &older]);
}

#[test]
fn adding_and_removing() {
    let Some([old, new, other]) = commits("add-ids") else { return };
    let forced: [&[&str]; 3] = [
        &["git", "checkout", "-q", "-f", "HEAD~1"],
        &["move-head", "sub", &new, &old, "force"],
        &["move-head", "dir/other", &other, &other, "force"],
    ];
    in_both("move-force", STAGED, &checkout(&["-f", "HEAD~1"]), &forced);
    let removals: [&[&str]; 3] = [
        &["move-head", "sub", &new, ""],
        &["move-head", "dir/other", &other, ""],
        &["git", "checkout", "-q", "HEAD~2"],
    ];
    in_both("move-remove", "", &checkout(&["HEAD~2"]), &removals);
    let additions: [&[&str]; 3] =
        [&["git", "checkout", "-q", "main"], &["move-head", "sub", "", &new], &["move-head", "dir/other", "", &other]];
    in_both("move-add", "git -c submodule.recurse=true checkout -q HEAD~2", &checkout(&["main"]), &additions);
}

#[test]
fn differences() {
    let Some(repo) = superproject("submodule-differences", "sha1") else { return };
    // Commits that nobody has, on one side and on both.
    let id = |c: char| c.to_string().repeat(40);
    for (tag, commit) in [("gone", id('1')), ("gone-too", id('2'))] {
        repo.git(&["update-index", "--cacheinfo", &format!("160000,{commit},sub")]);
        let tree = repo.text(&["write-tree"]);
        repo.git(&["tag", tag, &tree]);
    }
    repo.git(&["reset", "-q"]);
    let check = |options: &[&str], trees: [&str; 2]| {
        let theirs = [&["diff-tree", "-p", "-r"], options, &trees[..]].concat();
        same(&repo, &[&["diff-tree"], options, &trees[..]].concat(), "git", &theirs, "")
    };
    let missing = [["HEAD~2", "HEAD"], ["HEAD", "HEAD~2"], ["HEAD", "gone"], ["gone", "HEAD"], ["gone", "gone-too"]];
    let present = [["HEAD~1", "HEAD"], ["HEAD", "HEAD~1"]];
    let all = |has_objects: bool| {
        for trees in missing {
            check(&["--submodule=log"], trees);
            check(&["--submodule=diff"], trees);
        }
        for trees in present {
            let shown = check(&["--submodule=diff"], trees);
            assert_eq!(shown.contains("sub/file"), has_objects, "{shown}");
            check(&["--submodule=diff", "-R", "--color=always", "--src-prefix=x/"], trees);
        }
    };
    all(true);
    for value in ["all", "dirty", "none"] {
        repo.git(&["config", "submodule.sub.ignore", value]);
        check(&["--submodule=diff"], present[0]);
        check(&["--ignore-submodules=none"], present[0]);
        check(&["--ignore-submodules"], present[0]);
    }
    repo.git(&["config", "--unset", "submodule.sub.ignore"]);
    repo.git(&["config", "-f", ".gitmodules", "submodule.sub.ignore", "all"]);
    check(&[], present[0]);
    repo.git(&["checkout", "-q", ".gitmodules"]);
    // With only the git directory.
    std::fs::remove_dir_all(repo.dir.join("sub")).unwrap();
    all(true);
    std::fs::remove_dir_all(repo.dir.join(".git/modules/sub")).unwrap();
    all(false);
}

#[test]
fn sections() {
    let Some(repo) = superproject("submodule-sections", "sha1") else { return };
    let original = std::fs::read(repo.dir.join(".gitmodules")).unwrap();
    // git mv and git rm change nothing else in the file.
    let steps: [[&[&str]; 2]; 2] = [
        [&["mv", "sub", "moved"], &["rename", "sub", "moved"]],
        [&["rm", "-q", "dir/other"], &["remove", "dir/other"]],
    ];
    for [theirs, ours] in steps {
        repo.git(theirs);
        let want = std::fs::read(repo.dir.join(".gitmodules")).unwrap();
        repo.git(&["reset", "-q", "--hard"]);
        repo.write(".gitmodules", &original);
        assert!(repo.ours(&[&["submodule"], ours].concat(), &[], b"").status.success());
        let got = std::fs::read(repo.dir.join(".gitmodules")).unwrap();
        assert_eq!(String::from_utf8(got), String::from_utf8(want), "{ours:?}");
        repo.git(&["reset", "-q", "--hard"]);
    }
    let out = repo.ours(&["submodule", "remove", "none"], &[], b"");
    assert_eq!(out.stderr, b"warning: Could not find section in .gitmodules where path=none\n");
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn fetching() {
    let news = "for d in s n o; do echo new >.git/src/$d/new; git -C .git/src/$d add new; \
        git -C .git/src/$d commit -q -m new; done";
    for mode in ["yes", "no", "on-demand"] {
        let theirs = ["fetch", &format!("--recurse-submodules={mode}"), "."];
        in_both(&format!("fetch-{mode}"), news, &theirs, &[&["fetch", mode]]);
    }
    in_both(
        "fetch-gone",
        &format!("{news}; rm -rf .git/src/o"),
        &["fetch", "--recurse-submodules", "."],
        &[&["fetch", "yes"]],
    );
    in_both(
        "fetch-broken",
        &format!("{news}; rm -rf .git/modules/sub/HEAD"),
        &["fetch", "--recurse-submodules", "."],
        &[&["fetch", "yes"]],
    );
}
