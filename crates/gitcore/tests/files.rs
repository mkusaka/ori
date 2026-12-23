//! Compares attributes, conversion, ignored and untracked files, pathspecs and
//! content merges with upstream git, on generated trees. The commands of ours
//! are those of the `files` tool in examples/test_tool.

mod upstream;

use std::os::unix::fs::symlink;
use std::process::Output;
use upstream::Repo;

/// xorshift64*, so that failures can be repeated.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 33) as usize % n
    }

    fn pick<'a, T: ?Sized>(&mut self, from: &[&'a T]) -> &'a T {
        from[self.below(from.len())]
    }

    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
}

fn tool() -> String {
    // Below <target>/<profile>; how deep depends on the version of cargo.
    let exe = std::env::current_exe().unwrap();
    let tool = exe.ancestors().map(|p| p.join("examples/test_tool")).find(|p| p.is_file());
    tool.expect("cargo builds the examples along with the tests").to_str().unwrap().to_owned()
}

fn text(data: &[u8]) -> String {
    String::from_utf8_lossy(data).replace('\0', "\\0\n")
}

/// Fails with the first line that differs.
#[track_caller]
fn same(what: &str, got: &[u8], want: &[u8]) {
    let (got, want) = (text(got), text(want));
    if got != want {
        let i = got.lines().zip(want.lines()).take_while(|(a, b)| a == b).count();
        let near = |s: &str| s.lines().skip(i.saturating_sub(4)).take(8).collect::<Vec<_>>().join("\n  ");
        panic!("{what}, line {i}:\n ours:\n  {}\n theirs:\n  {}", near(&got), near(&want));
    }
}

const NO_INDEX: (&str, &str) = ("GIT_INDEX_FILE", "none");

/// Ours has no status of what is in the index.
fn untracked_only(mut status: Output) -> Output {
    let records = status.stdout.split_inclusive(|&c| c == 0);
    status.stdout = records.filter(|r| r.starts_with(b"??") || r.starts_with(b"!!")).flatten().copied().collect();
    status
}

/// Whether the path is that of a nested repository, or in one.
fn inside(repo: &Repo, path: &str) -> bool {
    path.match_indices('/').any(|(i, _)| repo.dir.join(&path[..i]).join(".git").exists())
}

/// Adds about half of the files and all nested repositories to the index, and
/// marks a few of them with skip-worktree, which are then missing or not.
fn stage(repo: &Repo, rng: &mut Rng, paths: &[String]) {
    let mut names: Vec<String> = paths.iter().filter(|p| !inside(repo, p)).cloned().collect();
    for file in [".gitignore", ".gitattributes"] {
        let dirs = paths.iter().filter(|p| p.ends_with('/') && !inside(repo, p)).map(|dir| format!("{dir}{file}"));
        names.extend(dirs.chain([file.into()]).filter(|p| repo.dir.join(p).symlink_metadata().is_ok()));
    }
    names.retain(|p| !p.ends_with('/') && repo.dir.join(p).symlink_metadata().is_ok() && rng.chance(55));
    let gitlinks = paths.iter().filter(|p| repo.dir.join(p).join(".git").is_dir()).map(|p| p.trim_end_matches('/'));
    for path in gitlinks {
        repo.git(&["-C", path, "commit", "-q", "--allow-empty", "-m", "x"]);
        names.push(path.into());
    }
    repo.git_with(&["update-index", "--add", "-z", "--stdin"], &[], &records(&names));
    names.retain(|p| !repo.dir.join(p).is_dir() && rng.chance(25));
    repo.git_with(&["update-index", "--skip-worktree", "-z", "--stdin"], &[], &records(&names));
    for name in names.iter().filter(|_| rng.chance(80)) {
        std::fs::remove_file(repo.dir.join(name)).unwrap();
    }
}

/// Runs `git` upstream and `test_tool files` in ours, and compares output,
/// messages and whether they succeed.
fn compare(repo: &Repo, what: &str, theirs: &[&str], ours: &[&str], env: &[(&str, &str)], input: [&[u8]; 2]) -> Output {
    let want = repo.run("git", theirs, env, input[0]);
    let ours: Vec<&str> = ["files"].iter().chain(ours).copied().collect();
    let got = repo.run(&tool(), &ours, env, input[1]);
    let want = if theirs[0] == "status" { untracked_only(want) } else { want };
    let context = format!("{what}: git {theirs:?} and test_tool {ours:?}");
    same(&format!("{context}: {}", text(&got.stderr)), &got.stdout, &want.stdout);
    same(&context, &got.stderr, &want.stderr);
    assert_eq!(got.status.code(), want.status.code(), "{context}");
    want
}

const NAMES: &[&str] = &[
    "a",
    "b",
    "foo.c",
    "foo.o",
    "Foo.C",
    "dir",
    "build",
    "x y",
    "tab\tq",
    "e\u{301}t\u{e9}",
    ".hidden",
    "f[1]",
    "foo",
    "back\\slash",
    "a.b.c",
];

/// Creates files and directories, among them the directory `dir`, and returns
/// their paths, those of directories with a slash.
fn plant(repo: &Repo, rng: &mut Rng) -> Vec<String> {
    let mut paths = vec!["dir/".to_owned()];
    std::fs::create_dir(repo.dir.join("dir")).unwrap();
    grow(repo, rng, "dir/", 1, &mut paths);
    grow(repo, rng, "", 3, &mut paths);
    paths
}

fn grow(repo: &Repo, rng: &mut Rng, base: &str, depth: usize, paths: &mut Vec<String>) {
    for _ in 0..2 + rng.below(4) {
        let path = format!("{base}{}", rng.pick(NAMES));
        let full = repo.dir.join(&path);
        if full.symlink_metadata().is_ok() {
            continue;
        }
        if depth > 0 && rng.chance(55) {
            std::fs::create_dir(&full).unwrap();
            paths.push(format!("{path}/"));
            match rng.below(12) {
                0 => {} // empty
                1 => {
                    let format = repo.text(&["rev-parse", "--show-object-format"]);
                    repo.git(&["init", "-q", &format!("--object-format={}", format.trim()), &path]);
                }
                2 => std::fs::write(full.join(".git"), "gitdir: nowhere\n").unwrap(),
                _ => grow(repo, rng, &format!("{path}/"), depth - 1, paths),
            }
        } else if rng.chance(8) {
            symlink(rng.pick(&["a", "..", "nowhere"]), &full).unwrap();
            paths.push(path);
        } else {
            std::fs::write(&full, "x\n").unwrap();
            paths.push(path);
        }
    }
}

fn pattern(rng: &mut Rng) -> String {
    let parts = [
        "a",
        "b",
        "foo",
        "foo.*",
        "*.o",
        "*.[co]",
        "dir",
        "build",
        "*",
        "**",
        "?",
        "F*",
        "x y",
        "f\\[1\\]",
        "[!a]*",
        "e\u{301}*",
        "*.b.*",
        ".h*",
        "\\a",
        "fo[a-z",
    ];
    let mut pattern = String::new();
    if rng.chance(25) {
        pattern.push('/');
    }
    for i in 0..1 + rng.below(3) {
        if i > 0 {
            pattern.push('/');
        }
        pattern.push_str(rng.pick(&parts));
    }
    if rng.chance(20) {
        pattern.push('/');
    }
    pattern
}

fn ignore_file(rng: &mut Rng) -> String {
    let mut file = String::from(if rng.chance(10) { "\u{feff}" } else { "" });
    for _ in 0..1 + rng.below(4) {
        if rng.chance(25) {
            file.push('!');
        }
        file.push_str(&pattern(rng));
        file.push_str(rng.pick(&["\n", "\n", "\n", "\r\n", "  \n", "\\ \n", "\n#a\n", "\n\n", " \t\n"]));
    }
    if rng.chance(20) {
        file.pop();
    }
    file
}

fn records(paths: &[String]) -> Vec<u8> {
    paths.iter().flat_map(|p| p.bytes().chain([0])).collect()
}

/// Writes files called `name` in about a third of the directories.
fn scatter(repo: &Repo, rng: &mut Rng, name: &str, paths: &[String], mut content: impl FnMut(&mut Rng) -> String) {
    repo.write(name, content(rng));
    for dir in paths.iter().filter(|p| p.ends_with('/')) {
        if rng.chance(35) {
            std::fs::write(repo.dir.join(dir).join(name), content(rng)).unwrap();
        }
    }
}

fn ignores(format: &str, seeds: std::ops::Range<u64>) {
    for seed in seeds {
        let Some(repo) = Repo::new(&format!("ignores-{seed}"), format) else { return };
        let mut rng = Rng(seed * 7919 + 1);
        let paths = plant(&repo, &mut rng);
        scatter(&repo, &mut rng, ".gitignore", &paths, ignore_file);
        repo.write(".git/info/exclude", ignore_file(&mut rng));
        repo.write(".git/global", ignore_file(&mut rng));
        repo.git(&["config", "core.excludesFile", ".git/global"]);
        repo.git(&["config", "core.ignoreCase", rng.pick(&["true", "false"])]);
        if rng.chance(20) {
            // Not followed inside the work tree.
            let _ = std::fs::remove_file(repo.dir.join(".gitignore"));
            symlink(".git/global", repo.dir.join(".gitignore")).unwrap();
        }
        let what = format!("seed {seed}");
        let env = if seed % 3 == 0 { vec![NO_INDEX] } else { vec![] };
        if env.is_empty() {
            stage(&repo, &mut rng, &paths);
        }

        let mut asked = paths.clone();
        asked.extend(paths.iter().filter(|p| p.ends_with('/')).map(|p| format!("{p}missing/foo.o")));
        asked.push(".".into());
        let input = records(&asked);
        let args = ["check-ignore", "--no-index", "-v", "-n", "-z", "--stdin"];
        compare(&repo, &what, &args, &["check-ignore", "--no-index"], &env, [&input, &input]);
        // One in a submodule is an error.
        let args = ["check-ignore", "-v", "-n", "-z", "--stdin"];
        let nested = asked.iter().find(|p| inside(&repo, p)).map(|p| records(std::slice::from_ref(p)));
        asked.retain(|p| !inside(&repo, p));
        for input in nested.into_iter().chain([records(&asked)]) {
            compare(&repo, &what, &args, &["check-ignore"], &env, [&input, &input]);
        }

        let specs = ["*.c", ":!foo*", ":(icase)FOO*", ":(glob)**/foo.?", "dir/", "a", ":/b", ":(top,exclude)a/*"];
        for i in 0..14 {
            let mut args = Vec::new();
            for option in ["--directory", "--no-empty-directory", "--exclude=*.o", "--exclude=!foo.o"] {
                if rng.chance(40) {
                    args.push(option);
                }
            }
            args.push(rng.pick(&["--exclude-standard", "--exclude-per-directory=.gitignore", "--exclude=/a"]));
            if rng.chance(40) {
                args.push("-i");
            }
            if rng.chance(20) {
                args.push("--exclude-from=.git/global");
            }
            args.push("--");
            if i > 4 {
                args.extend((0..1 + rng.below(2)).map(|_| rng.pick(&specs)));
            }
            let theirs = [&["ls-files", "-o", "-z"], &args[..]].concat();
            compare(&repo, &what, &theirs, &[&["others"], &args[..]].concat(), &env, [b"", b""]);
        }

        for args in [
            &["-uall"][..],
            &["-unormal"],
            &["-uall", "--ignored"],
            &["-unormal", "--ignored"],
            &["-unormal", "--ignored=matching"],
            &["-uall", "--ignored=matching"],
            &["-unormal", "--ignored", "--", "dir", "*.c"],
            &["-unormal", "--", "a/", ":!*.o"],
        ] {
            let ours: Vec<&str> = args.iter().copied().filter(|a| *a != "-unormal").collect();
            let theirs = [&["status", "--porcelain", "-z"], args].concat();
            compare(&repo, &what, &theirs, &[&["status"], &ours[..]].concat(), &env, [b"", b""]);
        }
    }
}

/// A sparse index, whose directories are entries of their own.
#[test]
fn sparse_index() {
    for seed in 0..5 {
        let Some(repo) = Repo::new(&format!("sparse-index-{seed}"), "sha1") else { return };
        let mut rng = Rng(seed * 977 + 11);
        for dir in ["", "a/", "a/b/", "a/b/c/", "dir/", "dir/e/", "f/"] {
            for name in ["one.c", "two.o", ".gitattributes", ".gitignore"] {
                let content = match name {
                    ".gitattributes" => attributes_file(&mut rng),
                    ".gitignore" => ignore_file(&mut rng),
                    _ => "x\n".into(),
                };
                std::fs::create_dir_all(repo.dir.join(dir)).unwrap();
                std::fs::write(repo.dir.join(dir).join(name), content).unwrap();
            }
        }
        repo.git(&["add", "-f", "."]);
        repo.git(&["commit", "-q", "-m", "x"]);
        repo.git(&["sparse-checkout", "set", "--cone", "--sparse-index", rng.pick(&["a/b", "a", "f", "dir/e"])]);
        let mut asked = Vec::new();
        for dir in ["", "a/", "a/b/", "a/b/c/", "dir/", "dir/e/", "f/", "new/"] {
            std::fs::create_dir_all(repo.dir.join(dir)).unwrap();
            if rng.chance(60) {
                std::fs::write(repo.dir.join(dir).join(rng.pick(&["new.c", "new.o", "one.c"])), "").unwrap();
            }
            asked.extend(["one.c", "new.o"].map(|name| format!("{dir}{name}")));
        }
        let what = format!("seed {seed}");
        let input = records(&asked);
        let args = ["check-ignore", "-v", "-n", "-z", "--stdin"];
        compare(&repo, &what, &args, &["check-ignore"], &[], [&input, &input]);
        for cached in [&[][..], &["--cached"]] {
            let theirs = [&["check-attr", "--stdin", "-z"], cached, &["-a"]].concat();
            compare(&repo, &what, &theirs, &[&["check-attr"], cached, &["-a"]].concat(), &[], [&input, &input]);
        }
        for args in [&[][..], &["--directory"], &["--exclude-standard"], &["--", "dir", "*.o"]] {
            let theirs = [&["ls-files", "-o", "-z"], args].concat();
            compare(&repo, &what, &theirs, &[&["others"], args].concat(), &[], [b"", b""]);
        }
        // Upstream complains about attributes when it compares tracked files.
        let empty = repo.text(&["hash-object", "-w", "-t", "tree", "/dev/null"]);
        let env = [("GIT_ATTR_SOURCE", empty.as_str())];
        for args in [&[][..], &["-uall"], &["--ignored"], &["--", "dir/", "a/b"]] {
            let theirs = [&["status", "--porcelain", "-z"], args].concat();
            compare(&repo, &what, &theirs, &[&["status"], args].concat(), &env, [b"", b""]);
        }
    }
}

#[test]
fn ignores_sha1() {
    ignores("sha1", 0..12);
}

#[test]
fn ignores_sha256() {
    ignores("sha256", 100..104);
}

/// The untracked cache after the same operations, starting from none and from
/// the one in the index.
#[test]
fn untracked_cache() {
    for (seed, format) in [(1, "sha1"), (2, "sha1"), (3, "sha256"), (4, "sha1"), (5, "sha1")] {
        let Some(repo) = Repo::new(&format!("untracked-{seed}"), format) else { return };
        let mut rng = Rng(seed * 104_729);
        let paths = plant(&repo, &mut rng);
        scatter(&repo, &mut rng, ".gitignore", &paths, ignore_file);
        repo.write(".git/global", ignore_file(&mut rng));
        repo.git(&["config", "core.excludesFile", ".git/global"]);
        repo.git(&["config", "core.untrackedCache", "true"]);
        let what = format!("seed {seed}");
        let tool = tool();
        let run = |args: &[&str]| {
            let out = repo.run(&tool, &[&["files"], args].concat(), &[], b"");
            assert!(out.status.success(), "{what}: {args:?}: {}", text(&out.stderr));
            text(&out.stdout)
        };
        // Directories that change after this are not racy.
        let age = |seconds: u64| {
            let time = std::time::SystemTime::now() - std::time::Duration::from_secs(seconds);
            for dir in paths.iter().map(String::as_str).filter(|p| p.ends_with('/')).chain(["."]) {
                if let Ok(dir) = std::fs::File::open(repo.dir.join(dir)) {
                    dir.set_modified(time).unwrap();
                }
            }
        };
        age(100);
        if seed % 2 == 0 {
            stage(&repo, &mut rng, &paths);
            age(100);
        }
        repo.git(&["update-index", "--untracked-cache"]);
        let theirs_status =
            || text(&untracked_only(repo.run("git", &["status", "--porcelain", "-z"], &[], b"")).stdout);

        let ours = run(&["status", "--new-cache", "--write-cache", ".git/ours"]);
        assert_eq!(ours, theirs_status(), "{what}");
        let theirs = || text(&repo.run("t/helper/test-tool", &["dump-untracked-cache"], &[], b"").stdout);
        same(&what, run(&["dump-untracked-cache", ".git/ours"]).as_bytes(), theirs().as_bytes());
        assert_eq!(run(&["dump-untracked-cache"]), theirs(), "{what}");

        for step in 0..4 {
            let dirs: Vec<&String> = paths.iter().filter(|p| p.ends_with('/')).collect();
            let dir = dirs[rng.below(dirs.len())].clone();
            let full = repo.dir.join(&dir);
            match step {
                0 => std::fs::write(full.join("new.c"), "").unwrap(),
                1 => std::fs::write(full.join(".gitignore"), ignore_file(&mut rng)).unwrap(),
                2 => std::fs::create_dir_all(full.join("deeper/still/empty")).unwrap(),
                _ => repo.write(".git/info/exclude", "*.c\n"),
            }
            age(90 - step * 10);
            // Upstream updates the index, so ours goes first.
            let ours = run(&["status", "--write-cache", ".git/ours"]);
            assert_eq!(ours, theirs_status(), "{what} step {step}");
            let dump = run(&["dump-untracked-cache", ".git/ours"]);
            same(&format!("{what} step {step}"), dump.as_bytes(), theirs().as_bytes());
        }
    }
}

#[test]
fn sparse_checkout_rules() {
    for seed in 0..12 {
        let Some(repo) = Repo::new(&format!("sparse-{seed}"), "sha1") else { return };
        let mut rng = Rng(seed * 31_337 + 5);
        let dirs = ["a", "b", "dir", "a/b", "a/b/dir", "dir/a", "x*y", "x*y/b"];
        let cone = rng.chance(60);
        let mut rules = String::from("/*\n!/*/\n");
        if cone {
            for _ in 0..1 + rng.below(4) {
                let dir = rng.pick(&dirs).replace('*', "\\*");
                rules.push_str(&match rng.below(5) {
                    0 | 1 => format!("/{dir}/\n!/{dir}/*/\n"),
                    2 | 3 => format!("/{dir}/\n"),
                    _ => format!("{}\n", rng.pick(&["!/a/", "/a", "a/*/", "/dir/**/b/", "/a/*/b/"])),
                });
            }
        } else {
            rules = ignore_file(&mut rng);
        }
        repo.write("rules", &rules);
        let mut paths = Vec::new();
        for _ in 0..60 {
            let file = rng.pick(NAMES);
            paths.push(if rng.chance(20) { file.into() } else { format!("{}/{file}", rng.pick(&dirs)) });
        }
        let input = records(&paths);
        // Without the option, upstream reads the rules file as directories.
        repo.write(".git/info/sparse-checkout", &rules);
        repo.git(&["config", "core.sparseCheckout", "true"]);
        let mode = if cone { "--cone" } else { "--no-cone" };
        repo.git(&["config", "core.sparseCheckoutCone", if cone { "true" } else { "false" }]);
        let theirs = ["sparse-checkout", "check-rules", "-z", mode];
        let ours = ["check-rules", mode, "rules"];
        compare(&repo, &format!("seed {seed}: {rules:?}"), &theirs, &ours, &[NO_INDEX], [&input, &input]);
    }
}

fn attributes_file(rng: &mut Rng) -> String {
    let mut file = String::from(if rng.chance(10) { "\u{feff}" } else { "" });
    for _ in 0..1 + rng.below(6) {
        file.push_str(rng.pick(&["", "", "", "  ", "\t"]));
        match rng.below(12) {
            0 => file.push_str(&format!("[attr]{}", rng.pick(&["mac", "one", "-bad", "", "binary"]))),
            1 => file.push_str("\"x\\040y\""),
            2 => file.push_str("\"open"),
            3 => file.push('#'),
            4 => file.push_str(&format!("!{}", pattern(rng))),
            _ => file.push_str(&pattern(rng).replace(' ', "?")),
        }
        for _ in 0..rng.below(4) {
            file.push_str(rng.pick(&[" ", "\t", "  "]));
            file.push_str(rng.pick(&["", "", "-", "!"]));
            file.push_str(
                rng.pick(&["one", "two", "mac", "binary", "text", "three=3", "one=", "diff=a=b", "+bad", "4"]),
            );
        }
        file.push_str(rng.pick(&["\n", "\n", "\r\n", " \n"]));
        if rng.chance(3) {
            file.push_str(&format!("a {}\n", "long ".repeat(500)));
        }
    }
    file
}

#[test]
fn attributes() {
    for seed in 0..25 {
        let format = if seed % 5 == 4 { "sha256" } else { "sha1" };
        let Some(repo) = Repo::new(&format!("attributes-{seed}"), format) else { return };
        let mut rng = Rng(seed * 6007 + 3);
        let mut paths = plant(&repo, &mut rng);
        scatter(&repo, &mut rng, ".gitattributes", &paths, attributes_file);
        repo.write(".git/info/attributes", attributes_file(&mut rng));
        repo.write(".git/global", attributes_file(&mut rng));
        repo.git(&["config", "core.attributesFile", ".git/global"]);
        repo.git(&["config", "core.ignoreCase", rng.pick(&["true", "false"])]);
        // Another order makes the stack of directories go up and down.
        for i in (1..paths.len()).rev() {
            paths.swap(i, rng.below(i + 1));
        }
        paths.extend(["missing".into(), "a/missing/deep".into()]);
        let input = records(&paths);
        let mut env = vec![NO_INDEX];
        if seed % 2 == 1 {
            stage(&repo, &mut rng, &paths);
            repo.git(&["commit", "-q", "-m", "x"]);
            // The index, the tree and the work tree differ.
            for path in paths.iter().filter(|p| p.ends_with('/')).take(3) {
                let _ = std::fs::write(repo.dir.join(path).join(".gitattributes"), attributes_file(&mut rng));
            }
            env.clear();
        }
        for attrs in [&["-a"][..], &["one", "mac", "text", "diff"], &["three", "binary"], &["--cached", "-a"]] {
            let theirs = [&["check-attr", "--stdin", "-z"], attrs].concat();
            let ours = [&["check-attr"], attrs].concat();
            let what = format!("seed {seed}");
            compare(&repo, &what, &theirs, &ours, &env, [&input, &input]);
            for source in ["HEAD", "nothing"].into_iter().filter(|_| env.is_empty()) {
                compare(&repo, &what, &theirs, &ours, &[("GIT_ATTR_SOURCE", source)], [&input, &input]);
            }
        }
        for spec in [":(attr:one)", ":(attr:-one)", ":(attr:!one)*", ":(attr:three=3 !two)", ":(exclude,attr:mac)"] {
            let theirs = ["ls-files", "-o", "-z", "--", spec];
            compare(&repo, &format!("seed {seed}"), &theirs, &["others", "--", spec], &env, [b"", b""]);
        }
    }
}

fn contents() -> Vec<(&'static str, Vec<u8>)> {
    let utf16 = |s: &str, le: bool| -> Vec<u8> {
        s.encode_utf16().flat_map(|u| if le { u.to_le_bytes() } else { u.to_be_bytes() }).collect()
    };
    let words = "hallo there!\ncan you \u{e9}\r\nread this?\n";
    vec![
        ("empty", vec![]),
        ("lf", b"a\nb\nc".to_vec()),
        ("crlf", b"a\r\nb\r\n".to_vec()),
        ("mixed", b"a\r\nb\nc\r\n".to_vec()),
        ("cr", b"a\rb\nc\r\r\n".to_vec()),
        ("cr-end", b"a\nb\r".to_vec()),
        ("nul", b"a\0b\nc\r\n".to_vec()),
        ("control", b"\x01\x02\x03 \n\r\n".to_vec()),
        ("eof", b"dos\r\n\x1a".to_vec()),
        ("id", b"$Id$\n$Id: 0123 $\r\n$Id: a b c $ $Id:$ $Id: x\n$ $Id".to_vec()),
        ("id2", b"$$Id$$Id: abc $Id$\n$I$Id$ $Id: $ $Id:  $ $Id: x y$\n".to_vec()),
        ("latin1", b"caf\xe9\r\n".to_vec()),
        ("utf8", words.as_bytes().to_vec()),
        ("utf16-bom-le", [b"\xff\xfe", &utf16(words, true)[..]].concat()),
        ("utf16-bom-be", [b"\xfe\xff", &utf16(words, false)[..]].concat()),
        ("utf16-le", utf16(words, true)),
        ("utf16-odd", b"\xff\xfea".to_vec()),
        ("sjis", b"\x83n\x83\x8d\x81[\x81\\ \\ ~\r\n".to_vec()),
        ("big", b"0123456789abcdef\r\n$Id$ x\n".repeat(9000)),
    ]
}

/// The start of a command that rot13-filters and writes a log.
fn rot13_filter(repo: &Repo) -> String {
    let log = repo.dir.join(".git/log");
    format!("{}/t/helper/test-tool rot13-filter --log={}", repo.text(&["--exec-path"]), log.display())
}

/// Checks out blobs with paths, given in order.
fn checkout<'a>(repo: &Repo, what: &str, env: &[(&str, &str)], files: impl Iterator<Item = (&'a str, &'a str)>) {
    let mut files: Vec<_> = files.collect();
    files.sort_by_key(|(_, path)| *path);
    let index: String = files.iter().map(|(oid, path)| format!("100644 {oid}\t{path}\n")).collect();
    let mut with_index = env.to_vec();
    with_index.retain(|(k, _)| *k != NO_INDEX.0);
    let index_file = repo.dir.join(".git/checkout-index");
    with_index.push(("GIT_INDEX_FILE", index_file.to_str().unwrap()));
    repo.git_with(&["update-index", "--index-info"], &with_index, index.as_bytes());
    let log = |side: &str| {
        let log = std::fs::read(repo.dir.join(".git/log")).unwrap_or_default();
        let _ = std::fs::remove_file(repo.dir.join(".git/log"));
        (side.to_owned(), log)
    };
    log("before");
    for side in ["theirs", "ours"] {
        let _ = std::fs::remove_dir_all(repo.dir.join(side));
        std::fs::create_dir(repo.dir.join(side)).unwrap();
    }
    let args = ["--git-dir=.git", "--work-tree=theirs", "checkout", "-q", "--", ":/"];
    let want = repo.run("git", &args, &with_index, b"");
    let want_log = log("theirs");
    let input: String = files.iter().map(|(oid, path)| format!("{oid} {path}\0")).collect();
    let got = repo.run(&tool(), &["files", "checkout", "ours/"], env, input.as_bytes());
    let got_log = log("ours");
    let what = format!("{what}: checkout");
    same(&what, &got.stderr, &want.stderr);
    assert_eq!(got.status.code(), want.status.code(), "{what}");
    same(&format!("{what}, log"), &got_log.1, &want_log.1);
    for (_, path) in &files {
        let read = |side| std::fs::read(repo.dir.join(side).join(path)).ok();
        let (got, want) = (read("ours"), read("theirs"));
        assert_eq!(got.is_some(), want.is_some(), "{what} of {path}");
        same(&format!("{what} of {path}"), &got.unwrap_or_default(), &want.unwrap_or_default());
    }
    repo.git_with(&["read-tree", "--empty"], &with_index, b"");
}

/// The filter of upstream's test-tool has special names; see its source.
#[test]
fn delayed_checkout() {
    let Some(repo) = Repo::new("delayed", "sha1") else { return };
    let rot13 = rot13_filter(&repo);
    repo.git(&["config", "filter.a.process", &format!("{rot13} clean smudge delay")]);
    repo.git(&["config", "filter.b.process", &format!("{rot13} --always-delay smudge delay")]);
    repo.write(".git/info/attributes", "*.a filter=a\n*.b filter=b\n*.r filter=a\n");
    let blob = repo.git_with(&["hash-object", "-w", "--stdin"], &[], b"Hello\nworld\n");
    let blob = String::from_utf8(blob).unwrap();
    for names in [
        &["test-delay10.a", "test-delay11.a", "test-delay20.a", "test-delay10.b", "plain.a", "plain.txt", "x.b"][..],
        &["error.r", "z.r"],
        &["abort.r", "z.r", "zz.a"],
        &["missing-delay.a", "test-delay10.a"],
        &["invalid-delay.a", "test-delay20.a"],
        &["smudge-write-fail.r", "z.r"],
    ] {
        checkout(&repo, &format!("{names:?}"), &[NO_INDEX], names.iter().map(|name| (blob.trim(), *name)));
    }
}

/// Files that are named after their contents and attributes.
///
/// Checking out dies with a filter that is required and fails: the names of
/// files with it contain `must`.
fn conversion(name: &str, attrs: &[&str], configs: &[&[&str]], must: &str) {
    let Some(repo) = Repo::new(name, "sha1") else { return };
    let rot13 = rot13_filter(&repo);
    for (key, value) in [
        ("filter.shot.clean", "sed -e s/a/%%A/ -e s,b,%f,"),
        ("filter.shot.smudge", "sed -e s/A/a/"),
        ("filter.fail.clean", "false"),
        ("filter.fail.smudge", "exit 3"),
        ("filter.must.clean", "exit 1"),
        ("filter.must.required", "true"),
        ("filter.must2.clean", "cat"),
        ("filter.must2.smudge", "tr a-z A-Z"),
        ("filter.must2.required", "true"),
        ("filter.deaf.clean", "echo"),
        ("filter.none.process", ""),
        ("filter.rot.process", &format!("{rot13} clean smudge")),
        ("filter.half.process", &format!("{rot13} clean")),
    ] {
        repo.git(&["config", key, value]);
    }
    let contents = contents();
    let mut attributes = String::new();
    let mut files = Vec::new();
    for (i, attrs) in attrs.iter().enumerate() {
        attributes.push_str(&format!("*.{i} {attrs}\n"));
        for (name, content) in &contents {
            repo.write(&format!("{name}.{i}"), content);
            files.push((format!("{name}.{i}"), content));
        }
    }
    repo.write(".git/info/attributes", attributes);
    // Objects to smudge, unconverted.
    let blobs: Vec<String> =
        contents.iter().map(|(n, _)| repo.text(&["hash-object", "-w", "--no-filters", &format!("{n}.0")])).collect();

    for config in configs {
        let what = format!("{config:?} with {attrs:?}");
        let parameters = config.iter().map(|c| c.split_once('=').unwrap());
        let count = config.len().to_string();
        let keys: Vec<(String, &str)> = parameters
            .enumerate()
            .flat_map(|(i, (k, v))| [(format!("GIT_CONFIG_KEY_{i}"), k), (format!("GIT_CONFIG_VALUE_{i}"), v)])
            .collect();
        let mut env: Vec<(&str, &str)> = keys.iter().map(|(k, v)| (k.as_str(), *v)).collect();
        env.extend([("GIT_CONFIG_COUNT", count.as_str()), NO_INDEX]);

        let to_git = |files: &[&str]| {
            let theirs = files.join("\n") + "\n";
            let ours = files.join("\0") + "\0";
            let args = ["hash-object", "-w", "--stdin-paths"];
            compare(&repo, &what, &args, &["to-git"], &env, [theirs.as_bytes(), ours.as_bytes()])
        };
        let to_worktree = |files: &[(usize, &str)]| {
            let lines: Vec<String> = files.iter().map(|(i, f)| format!("{} {f}", blobs[i % blobs.len()])).collect();
            let theirs = lines.join("\n") + "\n";
            let ours = lines.join("\0") + "\0";
            let args = ["cat-file", "--batch", "--filters"];
            compare(&repo, &what, &args, &["to-worktree"], &env, [theirs.as_bytes(), ours.as_bytes()])
        };
        // Everything at once, or, where that dies, one by one.
        for group in files.chunks(contents.len()) {
            let names: Vec<&str> = group.iter().map(|(f, _)| f.as_str()).collect();
            if !to_git(&names).status.success() {
                names.iter().for_each(|name| drop(to_git(&[name])));
            }
            let indexed: Vec<(usize, &str)> = names.iter().copied().enumerate().collect();
            if !to_worktree(&indexed).status.success() {
                indexed.iter().for_each(|file| drop(to_worktree(&[*file])));
            }
            if !names[0].contains(must) {
                checkout(&repo, &what, &env, indexed.iter().map(|(i, f)| (blobs[*i].as_str(), *f)));
            }
        }
    }
}

const EOL_ATTRS: &[&str] = &[
    "one",
    "text",
    "-text",
    "text=auto",
    "text eol=crlf",
    "text eol=lf",
    "text=auto eol=crlf",
    "text=auto eol=lf",
    "eol=crlf",
    "crlf",
    "-crlf",
    "crlf=input",
    "ident",
    "ident text=auto eol=crlf",
    "ident eol=crlf",
];

#[test]
fn conversion_eol() {
    let configs: &[&[&str]] =
        &[&["core.safecrlf=false"], &["core.autocrlf=true"], &["core.autocrlf=input", "core.safecrlf=warn"]];
    conversion("conversion-eol", EOL_ATTRS, configs, "none");
}

#[test]
fn conversion_safecrlf() {
    let configs: &[&[&str]] = &[&["core.eol=crlf"], &["core.autocrlf=true", "core.safecrlf=true"]];
    conversion("conversion-safecrlf", EOL_ATTRS, configs, "none");
}

#[test]
fn conversion_encoding() {
    let attrs = [
        "working-tree-encoding=UTF-16",
        "working-tree-encoding=UTF-16LE",
        "working-tree-encoding=UTF-16LE-BOM text",
        "working-tree-encoding=utf-8 text",
        "working-tree-encoding=ISO-8859-1 text eol=crlf",
        "working-tree-encoding=SHIFT-JIS",
        "working-tree-encoding=garbage",
        "working-tree-encoding",
        "-working-tree-encoding",
        "working-tree-encoding=",
    ];
    conversion("conversion-encoding", &attrs, &[&["core.autocrlf=false"]], ".7");
    let roundtrip: &[&[&str]] =
        &[&["core.checkRoundtripEncoding=UTF-16,latin"], &["core.checkRoundtripEncoding=XUTF-16 utf-16"]];
    conversion(
        "conversion-roundtrip",
        &["working-tree-encoding=utf-16", "working-tree-encoding=ISO-8859-1"],
        roundtrip,
        "none",
    );
}

#[test]
fn conversion_filters() {
    let attrs = [
        "filter=shot",
        "filter=fail",
        "filter=must",
        "filter=must2 ident",
        "filter=deaf",
        "filter=none",
        "filter=unknown",
        "filter=rot",
        "filter=rot text eol=crlf ident",
        "filter=half",
    ];
    conversion("conversion-filters", &attrs, &[&["core.autocrlf=false"], &["core.autocrlf=true"]], ".2");
}

#[test]
fn merges() {
    let Some(repo) = Repo::new("merges", "sha1") else { return };
    for (key, value) in [
        ("merge.join.driver", "cat %O %A %B >t && mv t %A; printf '%%s\\n' %L %P %S %X %Y %% %q >>%A; exit 1"),
        ("merge.clean.driver", "cat %B >>%A"),
        ("merge.killed.driver", "kill -9 $$"),
        ("merge.killed.name", "dies"),
        ("merge.virtual.recursive", "binary"),
        ("merge.virtual.driver", "false"),
    ] {
        repo.git(&["config", key, value]);
    }
    let attrs = [
        "one",
        "merge",
        "-merge",
        "merge=binary",
        "merge=union",
        "merge=text",
        "merge=join",
        "merge=clean",
        "merge=virtual",
        "merge=unknown",
        "conflict-marker-size=10",
        "conflict-marker-size=x",
        "conflict-marker-size=-3",
        "merge=join conflict-marker-size=3",
        "-conflict-marker-size",
        "eol=crlf",
        "text ident",
    ];
    let versions: [[&[u8]; 3]; 5] = [
        [b"1\n2\n3\n4\n5\n", b"1\n2a\n3\n4\n5\n", b"1\n2b\n3\n4\n5\n"],
        [b"1\n2\n3\n4\n5\n", b"1a\n2\n3\n4\n5\n", b"1\n2\n3\n4\n5b\n"],
        [b"1\n2\n3\n", b"1\n2 ours\n3\nx", b"1\n2 theirs\n3\ny"],
        [b"1\r\n2\r\n3\r\n", b"1\n2\n3 ours\n", b"1\r\n2\r\n3\r\n4\r\n"],
        [b"\0 1", b"\0 2", b"\0 3"],
    ];
    let attributes: String = attrs.iter().enumerate().map(|(i, a)| format!("*.{i} {a}\n")).collect();
    repo.write(".git/info/attributes", attributes);
    let names: Vec<(String, usize)> =
        (0..attrs.len()).flat_map(|i| (0..versions.len()).map(move |v| (format!("{v}.{i}"), v))).collect();
    let mut trees = Vec::new();
    for (side, branch) in ["base", "ours", "theirs"].iter().enumerate() {
        let blobs = versions.map(|v| {
            let oid = repo.git_with(&["hash-object", "-w", "--stdin"], &[], v[side]);
            String::from_utf8(oid).unwrap().trim().to_owned()
        });
        let tree: String = names.iter().map(|(n, v)| format!("100644 blob {}\t{n}\n", blobs[*v])).collect();
        let tree = String::from_utf8(repo.git_with(&["mktree"], &[], tree.as_bytes())).unwrap();
        let commit = repo.text(&["commit-tree", "-m", branch, tree.trim()]);
        repo.git(&["branch", branch, &commit]);
        trees.push(blobs);
    }
    for (style, renormalize) in [("merge", false), ("diff3", false), ("zdiff3", true)] {
        repo.git(&["config", "merge.conflictStyle", style]);
        repo.git(&["config", "merge.renormalize", if renormalize { "true" } else { "false" }]);
        let args = ["merge-tree", "--write-tree", "--no-messages", "-z", "--merge-base=base", "ours", "theirs"];
        let out = repo.run("git", &args, &[NO_INDEX], b"");
        let tree = text(&out.stdout);
        let tree = tree.split("\\0").next().unwrap();
        for (name, v) in &names {
            let want = repo.git(&["cat-file", "blob", &format!("{tree}:{name}")]);
            let mut args = vec!["files", "merge", name, &trees[0][*v], &trees[1][*v], &trees[2][*v]];
            args.extend(renormalize.then_some("renormalize"));
            let got = repo.run(&tool(), &args, &[NO_INDEX], b"");
            let what = format!("{name} {style}: {}{}", text(&out.stderr), text(&got.stderr));
            assert_eq!(text(&got.stdout), text(&want), "{what}");
        }
    }
}

#[test]
fn pkt_line() {
    let Some(repo) = Repo::new("pkt-line", "sha1") else { return };
    let compare = |args: &[&str], input: &[u8]| {
        let args = [&["pkt-line"], args].concat();
        let want = repo.run("t/helper/test-tool", &args, &[], input);
        let got = repo.run(&tool(), &args, &[], input);
        assert_eq!(text(&got.stdout), text(&want.stdout), "{args:?} {}", text(input));
        assert_eq!(text(&got.stderr), text(&want.stderr), "{args:?} {}", text(input));
        assert_eq!(got.status.code(), want.status.code(), "{args:?} {}", text(input));
        want.stdout
    };
    let packed = compare(&["pack"], b"hello\n0000\nworld\n0001\n\nlast");
    compare(&["unpack"], &packed);
    compare(&["pack", "a", "0000", "0001", "b\n"], b"");
    compare(&["pack-raw-stdin"], &vec![b'x'; 65516]);
    compare(&["pack-raw-stdin"], &vec![b'x'; 65517]);
    for damaged in
        ["", "00", "0003", "0005", "0005ab", "zzzz", "-001", "fff1", "ffff", "0006a\n0000junk", "0002", "0004"]
    {
        compare(&["unpack"], damaged.as_bytes());
    }
}

/// Everything that rerere changes: its records, the files and the index.
fn rerere_state(repo: &Repo) -> String {
    let find = r#"find .git/rr-cache .git/MERGE_RR *.txt -type f | LC_ALL=C sort |
        while read -r file; do echo "== $file"; cat -v "$file"; done; find .git/rr-cache -type d | LC_ALL=C sort"#;
    text(&repo.run("/bin/sh", &["-c", find], &[], b"").stdout) + &repo.text(&["ls-files", "-s"])
}

#[test]
fn rerere() {
    for seed in 0..4 {
        let format = if seed % 3 == 2 { "sha256" } else { "sha1" };
        let mut rng = Rng(seed * 50_021 + 9);
        // The same steps in two repositories.
        let mut repos = Vec::new();
        for who in ["theirs", "ours"] {
            let Some(repo) = Repo::new(&format!("rerere-{seed}-{who}"), format) else { return };
            repos.push(repo);
        }
        let style = *["merge", "diff3", "zdiff3"].get(rng.below(3)).unwrap();
        let both = |args: &[&str]| repos.iter().for_each(|repo| drop(repo.run("git", args, &[], b"")));
        let write = |name: &str, data: &str| repos.iter().for_each(|repo| repo.write(name, data));
        both(&["config", "merge.conflictStyle", style]);
        both(&["config", "rerere.enabled", "false"]);
        write(".gitattributes", "wide.txt conflict-marker-size=10\n");
        let names = ["a.txt", "b.txt", "wide.txt", "gone.txt"];
        let base: String = (0..30).map(|i| format!("line {i}\n")).collect();
        let edit = |rng: &mut Rng, who: &str| -> String {
            let mut lines: Vec<String> = base.lines().map(String::from).collect();
            lines[5] = format!("{who} {}", rng.below(3));
            if rng.chance(50) {
                lines[20] = format!("{who} again {}\0x", rng.below(2));
            }
            if rng.chance(30) {
                lines[12] = "same".into();
            }
            lines.join("\n") + if rng.chance(80) { "\n" } else { "" }
        };
        names.iter().for_each(|name| write(name, &base));
        both(&["add", "."]);
        both(&["commit", "-q", "-m", "base"]);
        both(&["branch", "side"]);
        for (who, branch) in [("our", ""), ("their", "side")] {
            if !branch.is_empty() {
                both(&["checkout", "-q", branch]);
            }
            for name in &names[..3] {
                write(name, &edit(&mut rng, who));
            }
            if who == "our" {
                both(&["rm", "-q", "gone.txt"]);
            } else {
                write("gone.txt", "changed\n");
            }
            both(&["commit", "-qam", who]);
        }

        let tool = tool();
        let step = |what: &str, args: &[&str]| {
            let enabled =
                [("GIT_CONFIG_COUNT", "1"), ("GIT_CONFIG_KEY_0", "rerere.enabled"), ("GIT_CONFIG_VALUE_0", "true")];
            let want = repos[0].run("git", &[&["rerere"], args].concat(), &enabled, b"");
            let got = repos[1].run(&tool, &[&["files", "rerere"], args].concat(), &enabled, b"");
            let what = format!("seed {seed} {what}: rerere {args:?}");
            same(&what, &got.stderr, &want.stderr);
            same(&what, &got.stdout, &want.stdout);
            assert_eq!(got.status.code(), want.status.code(), "{what}");
            same(&what, rerere_state(&repos[1]).as_bytes(), rerere_state(&repos[0]).as_bytes());
        };
        let conflict = || {
            both(&["reset", "-q", "--hard", "side"]);
            both(&["merge", "-q", "master"]);
            both(&["merge", "-q", "main"]);
        };
        conflict();
        step("first", &[]);
        step("first", &["status"]);
        step("first", &["remaining"]);
        step("unresolved", &[]);
        // Resolve one of them well, one badly and leave one.
        write("a.txt", &(edit(&mut rng, "resolved") + "end\n"));
        both(&["add", "a.txt"]);
        write("wide.txt", if rng.chance(50) { "" } else { "<<<<<<<<<< x\nbad\n" });
        step("resolved", &["remaining"]);
        step("resolved", &[]);
        step("resolved", &["status"]);
        write("b.txt", &edit(&mut rng, "resolved"));
        write("wide.txt", "wide\n");
        step("all resolved", &[]);
        conflict();
        step("again", if rng.chance(50) { &["--rerere-autoupdate"] } else { &[] });
        step("again", &["remaining"]);
        step("forget", &["forget", "a.txt", ":(glob)w*"]);
        step("forget again", &["forget", "a.txt"]);
        step("after forget", &[]);
        write("a.txt", "other resolution\n");
        step("other", &[]);
        // Records of other variants, stray files, and age.
        for repo in &repos {
            let script = r#"cd .git/rr-cache && first=$(ls | LC_ALL=C sort | head -n 1) && cd "$first" &&
                cp preimage preimage.2; echo x >postimage.2; echo x >postimage.4; echo x >preimage.x
                cd .. && mkdir notanid && for d in *; do touch -t 200101010000 "$d"/*; break; done"#;
            repo.run("/bin/sh", &["-c", script], &[], b"");
        }
        conflict();
        step("variants", &[]);
        step("gc", &["gc"]);
        conflict();
        step("clear", &[]);
        step("clear", &["clear"]);
        write(".git/MERGE_RR", "nonsense\0");
        step("corrupt", &["status"]);
        step("corrupt", &[]);
    }
}
