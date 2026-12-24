//! Runs the same commands on references through upstream git and through the
//! `test_tool` example, each in a repository of its own, and compares output,
//! exit code and every file of the repositories. Upstream is a test observer
//! only; see loose_objects.rs for how it is found.

#[path = "../../ori/tests/programs/mod.rs"]
mod programs;

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

fn upstream() -> Option<PathBuf> {
    let candidates: Vec<PathBuf> = match std::env::var_os("ORI_WORK") {
        Some(work) => vec![Path::new(&work).join("upstream")],
        None => Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().map(|p| p.join(".work/upstream")).collect(),
    };
    let found = candidates.into_iter().find(|p| p.join("t/helper/test-tool").is_file());
    if found.is_none() {
        eprintln!("SKIPPED: no upstream test-tool found; set ORI_WORK");
    }
    found
}

const SIDES: [&str; 2] = ["theirs", "ours"];

struct Pair {
    root: PathBuf,
    upstream: PathBuf,
    ours: PathBuf,
    clock: AtomicU32,
    /// Commits in order of their dates, on `main`; then one on `side`.
    c: Vec<String>,
    /// An annotated tag for `c[1]`.
    tag: String,
    zero: String,
}

impl Drop for Pair {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            programs::check_others(&self.root.join("another-git"));
            let _ = fs::remove_dir_all(&self.root);
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Outcome {
    code: Option<i32>,
    out: String,
    err: String,
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir(to).unwrap();
    for e in fs::read_dir(from).unwrap().map(Result::unwrap) {
        let to = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() { copy_dir(&e.path(), &to) } else { _ = fs::copy(e.path(), to).unwrap() }
    }
}

/// Replaces the random part of the names of reftable tables and of temporary
/// directories of migrations.
fn stable_table_names(text: &str) -> String {
    let mut out = String::new();
    for line in text.split_inclusive('\n') {
        match line.match_indices("0x").nth(1) {
            Some((at, _)) if line.contains(".ref") && line.len() > at + 15 => {
                let end = line.rfind(".ref").unwrap();
                out += &line[..at + 14];
                out += "-RANDOM";
                out += &line[end..];
            }
            _ => match line.find("ref_migration.") {
                Some(at) => out += &format!("{}RANDOM{}", &line[..at + 14], &line[at + 20..]),
                None => out += line,
            },
        }
    }
    out
}

fn snapshot(dir: &Path, prefix: &str, files: &mut BTreeMap<String, Vec<u8>>) {
    for e in fs::read_dir(dir).unwrap().map(Result::unwrap) {
        let name = stable_table_names(&format!("{prefix}{}", e.file_name().to_str().unwrap()));
        if [".git/objects", ".git/index", ".git/COMMIT_EDITMSG"].contains(&name.as_str()) {
            continue;
        }
        let ty = e.file_type().unwrap();
        if ty.is_symlink() {
            let target = fs::read_link(e.path()).unwrap();
            files.insert(name, format!("symlink {}", target.display()).into_bytes());
        } else if ty.is_dir() {
            files.insert(format!("{name}/"), Vec::new());
            snapshot(&e.path(), &format!("{name}/"), files);
        } else {
            let mut data = fs::read(e.path()).unwrap();
            if name.ends_with("tables.list") {
                data = stable_table_names(&String::from_utf8(data).unwrap()).into_bytes();
            }
            files.insert(name, data);
        }
    }
}

impl Pair {
    fn new(hash: &str, format: &str) -> Option<Pair> {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let upstream = upstream()?;
        let nr = COUNT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("refs-test-{}-{nr}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        // Below <target>/<profile>; how deep depends on the version of cargo.
        let exe = std::env::current_exe().unwrap();
        let ours = exe.ancestors().map(|p| p.join("examples/test_tool")).find(|p| p.is_file());
        let ours = ours.expect("cargo builds the examples along with the tests");
        let zero = "0".repeat(if hash == "sha1" { 40 } else { 64 });
        let mut pair =
            Pair { root, upstream, ours, clock: AtomicU32::new(1_700_000_000), c: vec![], tag: String::new(), zero };
        fs::create_dir(pair.root.join("theirs")).unwrap();
        let format = format!("--ref-format={format}");
        let git = |args: &[&str]| {
            // No maintenance in the background, whose lock file would come and
            // go while the repository is copied.
            let env = [("GIT_CONFIG_PARAMETERS", "'maintenance.auto=false'")];
            let outcome = pair.run_side("theirs", &[&["git"], args].concat(), "", &env);
            assert_eq!(outcome.code, Some(0), "{args:?} {outcome:?}");
            outcome.out.trim_end().to_owned()
        };
        git(&["init", "-q", "-b", "main", "--object-format", hash, &format, "."]);
        // Commits would start it in the background, where it changes files while
        // they are copied and compared.
        git(&["config", "maintenance.auto", "false"]);
        let mut c = Vec::new();
        for i in 0..4 {
            pair.clock.fetch_add(100, Ordering::Relaxed);
            git(&["commit", "-q", "--allow-empty", "-m", &format!("commit {i}")]);
            c.push(git(&["rev-parse", "HEAD"]));
        }
        c.push(git(&["commit-tree", "-p", &c[1], "-m", "side", "HEAD^{tree}"]));
        git(&["tag", "-a", "-m", "tag", "v1", &c[1]]);
        let tag = git(&["rev-parse", "v1"]);
        copy_dir(&pair.root.join("theirs"), &pair.root.join("ours"));
        (pair.c, pair.tag) = (c, tag);
        pair.assert_same_files("setup");
        Some(pair)
    }

    fn command(&self, side: &str, args: &[&str], env: &[(&str, &str)]) -> Command {
        let dir = self.root.join(side);
        let theirs = side == "theirs";
        // "upstream" is git for both sides; anything else is replaced by ours.
        let (program, args) = match args {
            ["upstream", args @ ..] => (self.upstream.join("git"), args),
            ["test-tool", args @ ..] if theirs => (self.upstream.join("t/helper/test-tool"), args),
            ["git", args @ ..] if theirs => (self.upstream.join("git"), args),
            [_, args @ ..] => (self.ours.clone(), args),
            [] => unreachable!(),
        };
        let clock = format!("{} +0100", self.clock.load(Ordering::Relaxed));
        let others = self.root.join("another-git");
        let others = programs::refuse_others(&others).display();
        let mut cmd = Command::new(program);
        cmd.args(args.iter().map(|a| a.replace("$PWD", dir.to_str().unwrap())))
            .current_dir(&dir)
            .env_clear()
            .env("PATH", format!("{}:{others}:/usr/bin:/bin", self.upstream.display()))
            .env("HOME", &dir)
            .env("LC_ALL", "C")
            .env("TZ", "UTC")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TEMPLATE_DIR", "")
            .env("GIT_EXEC_PATH", &self.upstream)
            .envs([("GIT_AUTHOR_NAME", "A U Thor"), ("GIT_AUTHOR_EMAIL", "author@example.com")])
            .envs([("GIT_COMMITTER_NAME", "C O Mitter"), ("GIT_COMMITTER_EMAIL", "committer@example.com")])
            .envs([("GIT_AUTHOR_DATE", &clock), ("GIT_COMMITTER_DATE", &clock)])
            .env("GIT_TEST_REFTABLE_AUTOCOMPACTION", "true")
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    fn run_side(&self, side: &str, args: &[&str], input: &str, env: &[(&str, &str)]) -> Outcome {
        let mut child = self.command(side, args, env).spawn().unwrap();
        _ = child.stdin.take().unwrap().write_all(input.as_bytes());
        let out = child.wait_with_output().unwrap();
        let dir = self.root.join(side);
        let text = |data: Vec<u8>| {
            stable_table_names(&String::from_utf8_lossy(&data).replace(dir.to_str().unwrap(), "$PWD"))
                .lines()
                .map(|l| match l.strip_prefix("BUG: ") {
                    // The position in the source differs.
                    Some(bug) => format!("BUG: {}\n", bug.splitn(3, ':').nth(2).unwrap()),
                    // C leaves what it could parse in the object name.
                    None if l.contains(" (null) 0x") => l[l.find(" (null)").unwrap()..].to_owned() + "\n",
                    None => format!("{l}\n"),
                })
                .collect::<String>()
        };
        Outcome { code: out.status.code(), out: text(out.stdout), err: text(out.stderr) }
    }

    fn files(&self, side: &str) -> BTreeMap<String, Vec<u8>> {
        let mut files = BTreeMap::new();
        snapshot(&self.root.join(side), "", &mut files);
        files.retain(|name, _| !name.starts_with("trace"));
        let dir = self.root.join(side);
        for (name, data) in &mut files {
            if name.ends_with("gitdir") || name.ends_with(".git") || name.ends_with("config") {
                *data = String::from_utf8_lossy(data).replace(dir.to_str().unwrap(), "$PWD").into_bytes();
            }
        }
        files
    }

    fn assert_same_files(&self, what: &str) {
        let (theirs, ours) = (self.files("theirs"), self.files("ours"));
        let (a, b): (Vec<_>, Vec<_>) = (theirs.keys().collect(), ours.keys().collect());
        assert_eq!(a, b, "{what}: files differ in {}", self.root.display());
        for (name, data) in &theirs {
            let ours = &ours[name];
            assert!(
                data == ours,
                "{what}: {name} differs in {}:\n{}\n---\n{}",
                self.root.display(),
                String::from_utf8_lossy(data),
                String::from_utf8_lossy(ours)
            );
        }
    }

    fn compare(&self, args: &[&str], input: &str, env: &[(&str, &str)]) -> Outcome {
        self.clock.fetch_add(10, Ordering::Relaxed);
        let [mut theirs, ours] = SIDES.map(|side| self.run_side(side, args, input, env));
        if theirs.code.is_none() && ours.code != Some(0) && ours.code.is_some() {
            // Upstream does not survive a stack that cannot be opened.
            theirs = ours.clone();
        }
        assert_eq!(theirs, ours, "{args:?} {input} in {}", self.root.display());
        self.assert_same_files(&format!("{args:?} {input}"));
        ours
    }

    /// Runs `test-tool ref-store <store> <args>` on both sides.
    fn store_of(&self, store: &str, args: &[&str]) -> Outcome {
        self.compare(&[&["test-tool", "ref-store", store], args].concat(), "", &[])
    }

    fn store(&self, args: &[&str]) -> Outcome {
        self.store_of("main", args)
    }

    fn git(&self, args: &[&str]) -> Outcome {
        self.compare(&[&["git"], args].concat(), "", &[])
    }

    fn update(&self, args: &[&str], input: &str) -> Outcome {
        self.compare(&[&["git", "update-ref"], args, &["--stdin"]].concat(), input, &[])
    }

    /// What only upstream can do is done by it on both sides.
    fn setup(&self, args: &[&str]) {
        let args = [&["upstream"], args].concat();
        for side in SIDES {
            let outcome = self.run_side(side, &args, "", &[]);
            assert_eq!(outcome.code, Some(0), "{args:?} {outcome:?}");
        }
    }

    fn write(&self, name: &str, data: &str) {
        for side in SIDES {
            let path = self.root.join(side).join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, data.replace("$PWD", self.root.join(side).to_str().unwrap())).unwrap();
        }
    }

    fn remove(&self, name: &str) {
        for side in SIDES {
            fs::remove_file(self.root.join(side).join(name)).unwrap();
        }
    }

    /// Everything that can be read from the main store.
    fn read_all(&self) {
        self.store(&["for-each-ref", "refs/"]);
        self.store(&["for-each-ref", ""]);
        self.store(&["resolve-ref", "HEAD", "0"]);
        let reflogs = self.store(&["for-each-reflog"]);
        for name in reflogs.out.lines() {
            self.store(&["for-each-reflog-ent", name]);
            self.store(&["for-each-reflog-ent-reverse", name]);
        }
        self.git(&["refs", "verify"]);
    }
}

fn each_repo(formats: &[&str], f: impl Fn(&Pair)) {
    for format in formats {
        for hash in ["sha1", "sha256"] {
            let Some(pair) = Pair::new(hash, format) else { return };
            f(&pair);
        }
    }
}

const FORMATS: &[&str] = &["files", "reftable"];

#[test]
fn single_updates() {
    each_repo(FORMATS, |p| {
        let (c, zero) = (&p.c, p.zero.as_str());
        let update = |name: &str, new: &str, old: &str, flags: &str| {
            p.store(&["update-ref", "a message", name, new, old, flags]);
        };
        p.read_all();
        update("refs/heads/new", &c[0], zero, "0");
        update("refs/heads/new", &c[1], zero, "0");
        update("refs/heads/new", &c[1], &c[2], "0");
        update("refs/heads/new", &c[1], &c[0], "0");
        update("refs/heads/new", &c[1], &c[1], "0");
        update("refs/heads/missing", &c[1], &c[0], "0");
        update("refs/heads/new/below", &c[1], "", "0");
        update("refs/heads", &c[1], "", "0");
        update("refs/tags/light", &c[2], "", "0");
        update("refs/tags/logged", &c[2], "", "REF_FORCE_CREATE_REFLOG");
        update("refs/heads/unlogged", &c[2], "", "REF_SKIP_CREATE_REFLOG");
        update("refs/heads/unlogged", &c[3], "", "0");
        update("refs/heads/tag", &p.tag, "", "0");
        update("refs/tags/tag", &p.tag, "", "0");
        update("refs/heads/no-object", &"1".repeat(zero.len()), "", "0");
        update("refs/tags/no-object", &"1".repeat(zero.len()), "", "0");
        update("refs/tags/no-object", &"1".repeat(zero.len()), "", "REF_SKIP_OID_VERIFICATION");
        for name in ["refs/heads/a..b", "refs/heads/.lock", "refs/heads/a.lock", "foo", "refs/heads/x y", "../x"] {
            update(name, &c[0], "", "0");
            update(name, &c[0], "", "REF_SKIP_REFNAME_VERIFICATION");
        }
        update("FOO_HEAD", &c[0], "", "0");
        update("FETCH_HEAD", &c[0], "", "0");
        update("HEAD", &c[2], "", "0");
        update("HEAD", &c[1], "", "REF_NO_DEREF");
        update("HEAD", &c[2], "", "0");
        update("ORIG_HEAD", &c[1], "", "0");
        p.store(&["create-symref", "HEAD", "refs/heads/new", "switch"]);
        p.store(&["create-symref", "refs/remotes/o/HEAD", "refs/remotes/o/main"]);
        p.store(&["create-symref", "refs/heads/loop1", "refs/heads/loop2"]);
        p.store(&["create-symref", "refs/heads/loop2", "refs/heads/loop1", "msg"]);
        p.store(&["create-symref", "refs/heads/new/x", "refs/heads/loop1", "msg"]);
        p.store(&["create-symref", "refs/heads/sym", "refs/heads/main", "msg\nwith  many\t\twords \n"]);
        for name in ["refs/heads/loop1", "refs/remotes/o/HEAD", "refs/heads/sym", "refs/heads", "HEAD", "nope", "a b"] {
            p.store(&["resolve-ref", name, "0"]);
            p.store(&["verify-ref", name]);
        }
        update("refs/heads/sym", &c[0], &c[3], "0");
        update("refs/heads/sym", &c[0], "", "0");
        update("refs/heads/loop1", &c[0], "", "0");
        p.read_all();
        for name in ["refs/heads/main", "refs/heads/sym", "HEAD", "refs/heads/none", "refs/tags/logged", "FOO_HEAD"] {
            p.store(&["delete-ref", "del", name, &c[3], "0"]);
            p.store(&["delete-ref", "del", name, zero, "0"]);
        }
        p.store(&["delete-ref", "del", "refs/heads/unlogged", zero, "REF_NO_DEREF"]);
        p.read_all();
        p.store(&["delete-refs", "0", "msg", "refs/heads/loop1", "refs/heads/new", "refs/heads/none"]);
        p.store(&["delete-refs", "0", "msg", "refs/heads/none"]);
        p.store(&["delete-refs", "0", "msg", "refs/heads/a..b"]);
        p.store(&["delete-refs", "REF_NO_DEREF", "msg", "refs/heads/loop2", "refs/tags/v1"]);
        p.read_all();
    });
}

#[test]
fn renames_and_reflogs() {
    each_repo(FORMATS, |p| {
        let (c, zero) = (&p.c, p.zero.as_str());
        p.store(&["update-ref", "one", "refs/heads/a", &c[0], "", "0"]);
        p.store(&["update-ref", "two", "refs/heads/a", &c[1], "", "0"]);
        p.store(&["rename-ref", "refs/heads/a", "refs/heads/b", "renamed"]);
        p.store(&["rename-ref", "refs/heads/a", "refs/heads/c", "renamed"]);
        p.store(&["rename-ref", "refs/heads/b", "refs/heads/b/c/d", "deeper"]);
        p.store(&["rename-ref", "refs/heads/b/c/d", "refs/heads/b", "up"]);
        p.store(&["rename-ref", "refs/heads/b", "refs/heads/main/x", "conflict"]);
        p.store(&["rename-ref", "refs/heads/b", "refs/heads/main", "over"]);
        p.store(&["rename-ref", "refs/heads/main", "refs/heads/main", "self"]);
        p.store(&["create-symref", "refs/heads/sym", "refs/heads/main"]);
        p.store(&["rename-ref", "refs/heads/sym", "refs/heads/sym2", "symref"]);
        p.store(&["rename-ref", "refs/tags/v1", "refs/tags/v2", "no log"]);
        p.read_all();
        for name in ["refs/heads/x", "refs/heads/x/y", "refs/tags/v2", "refs/heads/main", "HEAD"] {
            p.store(&["reflog-exists", name]);
            p.store(&["create-reflog", name]);
            p.store(&["reflog-exists", name]);
            p.store(&["for-each-reflog-ent", name]);
        }
        p.store(&["delete-reflog", "refs/heads/x"]);
        p.store(&["delete-reflog", "refs/heads/x"]);
        p.store(&["create-reflog", "refs/heads/x/y"]);
        p.store(&["update-ref", "log conflict", "refs/heads/x", &c[0], zero, "0"]);
        p.read_all();
        p.store(&["update-ref", "log conflict", "refs/heads/dir/y", &c[0], zero, "0"]);
        p.store(&["delete-ref", "gone", "refs/heads/dir/y", &c[0], "0"]);
        p.store(&["update-ref", "in place of a directory", "refs/heads/dir", &c[0], zero, "0"]);
        p.read_all();
    });
}

#[test]
fn transactions() {
    each_repo(FORMATS, |p| {
        let (c, zero) = (&p.c, p.zero.as_str());
        let create = |name: &str, i: usize| format!("create refs/heads/{name} {}\n", c[i]);
        let update = |name: &str, new: usize, old: usize| format!("update refs/heads/{name} {} {}\n", c[new], c[old]);
        p.update(&["-m", "batch"], &(create("a", 0) + &create("b/c", 1) + &create("d", 2)));
        p.update(&["-m", "batch"], &(create("a", 1) + &create("e", 2)));
        p.update(&["-m", "batch"], &(create("e", 1) + &create("b", 2)));
        p.update(&["-m", "batch"], &(create("e", 1) + &create("e/f", 2)));
        p.update(&["-m", "batch"], &(create("e/f", 1) + &create("e", 2)));
        p.update(&["-m", "batch"], &(create("e", 1) + &create("e", 2)));
        p.update(&["-m", "batch"], &(update("a", 1, 0) + &update("b/c", 2, 0)));
        p.update(&["-m", "batch"], &(update("a", 1, 0) + &update("missing", 2, 0)));
        p.update(&["-m", "batch"], &(update("a", 1, 0) + &format!("delete refs/heads/b/c {}\n", c[1])));
        // In place of what the transaction deletes.
        p.update(&["-m", "batch"], &(format!("delete refs/heads/d {}\n", c[2]) + &create("d/e", 1)));
        p.update(&["-m", "head"], &format!("update HEAD {}\nupdate refs/heads/main {}\n", c[0], c[1]));
        p.update(&["-m", "head"], &format!("update HEAD {}\nupdate refs/heads/a {}\n", c[0], c[0]));
        p.update(&["-m", "head", "--no-deref"], &format!("update HEAD {}\nupdate refs/heads/main {}\n", c[1], c[1]));
        p.update(&["--no-deref"], "symref-update HEAD refs/heads/main\n");
        p.update(&["-m", "s", "--create-reflog"], "symref-create refs/tags/sym refs/heads/main\n");
        p.update(&["-m", "s"], "symref-create refs/tags/sym refs/heads/main\n");
        p.update(&["-m", "s"], "symref-update refs/tags/sym refs/heads/a ref refs/heads/b\n");
        p.update(&["-m", "s", "--no-deref"], "symref-update refs/tags/sym refs/heads/a ref refs/heads/main\n");
        p.update(&["-m", "s", "--no-deref"], &format!("symref-update refs/tags/v1 refs/heads/a oid {}\n", p.tag));
        p.update(&["-m", "s", "--no-deref"], "symref-verify refs/tags/v1 refs/heads/a\nsymref-verify refs/x\n");
        p.update(&["-m", "s", "--no-deref"], "symref-verify refs/tags/v1 refs/heads/b\n");
        p.update(&["-m", "s", "--no-deref"], "symref-verify refs/tags/v1\n");
        p.update(&["-m", "s", "--no-deref"], "symref-delete refs/tags/v1 refs/heads/b\n");
        p.update(&["-m", "s", "--no-deref"], "symref-delete refs/tags/v1 refs/heads/a\n");
        p.update(&["-m", "s", "--no-deref"], "symref-delete refs/heads/a refs/heads/a\n");
        p.update(&["-m", "s"], &format!("verify refs/heads/a {}\nverify refs/heads/zz {zero}\n", c[1]));
        p.update(&["-m", "s"], &format!("verify refs/heads/a {zero}\n"));
        p.update(&["-m", "s"], &format!("verify refs/heads/a {}\n", c[3]));
        p.update(&[], &format!("start\n{}prepare\nabort\n", create("t", 0)));
        p.update(&[], &format!("start\n{}abort\n", create("t", 0)));
        p.update(&[], &format!("start\n{}prepare\n", create("t", 0)));
        p.update(&[], &format!("start\n{}prepare\ncommit\nstart\n{}commit\n", create("t", 0), update("t", 1, 0)));
        p.read_all();
        // Some of a batch may fail.
        let batch = create("a", 0)
            + &create("n1", 1)
            + &create("b", 1)
            + &create("n1/x", 1)
            + &update("missing", 0, 1)
            + &update("t", 0, 2)
            + &update("t2", 0, 0)
            + &format!("create refs/heads/n3 {}\n", "1".repeat(zero.len()))
            + &create("n2", 3);
        p.update(&["-m", "batch", "--batch-updates"], &batch);
        p.update(&["-m", "batch", "--batch-updates"], &batch);
        p.update(
            &["--batch-updates", "--no-deref"],
            "symref-create refs/heads/a refs/x\nsymref-create refs/h refs/x\n",
        );
        p.read_all();
    });
}

#[test]
fn packing() {
    each_repo(FORMATS, |p| {
        let (c, zero) = (&p.c, p.zero.as_str());
        let many: String = (0..40).map(|i| format!("create refs/heads/b{i:02} {}\n", c[i % 4])).collect();
        p.update(&["-m", "many"], &many);
        p.git(&["pack-refs"]);
        p.git(&["pack-refs", "--include", "refs/heads/b0*", "--exclude", "refs/heads/b03", "--no-prune"]);
        p.read_all();
        p.git(&["pack-refs", "--all"]);
        p.read_all();
        p.git(&["pack-refs", "--all"]);
        p.store(&["update-ref", "m", "refs/heads/b05", &c[4], &c[1], "0"]);
        p.store(&["update-ref", "m", "refs/heads/b06", &c[4], &c[1], "0"]);
        p.store(&["update-ref", "m", "refs/heads/b06/x", &c[4], "", "0"]);
        p.store(&["update-ref", "m", "refs/heads/b0", &c[4], zero, "0"]);
        p.store(&["delete-ref", "m", "refs/heads/b07", &c[3], "0"]);
        p.store(&["delete-ref", "m", "refs/heads/b05", &c[4], "0"]);
        p.store(&["delete-refs", "0", "m", "refs/heads/b10", "refs/heads/b11", "refs/tags/v1", "refs/heads/zz"]);
        p.store(&["rename-ref", "refs/heads/b12", "refs/heads/r12", "m"]);
        p.store(&["create-symref", "refs/heads/b13", "refs/heads/b14", "m"]);
        p.read_all();
        for prefix in ["refs/heads/b", "refs/heads/b1", "refs/heads/", "refs/tags/", "refs/x"] {
            p.store(&["for-each-ref--exclude", prefix]);
            p.store(&["for-each-ref--exclude", prefix, "refs/heads/b1", "refs/heads", "refs/tags/v"]);
            p.store(&["for-each-ref--exclude", prefix, "refs/heads/b13", "refs/heads/b14", "refs/heads/b20"]);
        }
        p.git(&["pack-refs", "--auto"]);
        p.git(&["pack-refs", "--auto", "--all"]);
        p.git(&["pack-refs", "--all", "--no-prune"]);
        p.git(&["pack-refs", "--all"]);
        p.read_all();
    });
}

/// The heuristics count loose references relative to the size of packed-refs.
#[test]
fn packing_when_needed() {
    each_repo(&["files"], |p| {
        let create = |name: &str, n: usize| -> String {
            (0..n).map(|i| format!("create refs/heads/{name}{i} {}\n", p.c[i % 4])).collect()
        };
        for (name, n) in [("a", 12), ("b", 6), ("c", 13), ("d", 40)] {
            p.update(&[], &create(name, n));
            p.git(&["pack-refs", "--auto", "--all"]);
        }
        let packed: String = (0..3000).map(|i| format!("{} refs/tags/{i:04}\n", p.c[i % 4])).collect();
        p.write(".git/packed-refs", &format!("# pack-refs with: peeled fully-peeled sorted \n{packed}"));
        p.git(&["pack-refs", "--auto", "--all"]);
        p.update(&[], &create("e", 40));
        p.git(&["pack-refs", "--auto", "--all"]);
        p.update(&[], &create("f", 70));
        p.git(&["pack-refs", "--auto", "--all"]);
        p.store(&["for-each-ref", "refs/"]);
    });
}

/// Contents that git would not write, and those of other tools.
#[test]
fn broken_files() {
    each_repo(&["files"], |p| {
        let c = &p.c;
        p.setup(&["pack-refs", "--all"]);
        for (name, data) in [
            ("no-newline", c[0].clone()),
            ("garbage", "garbage\n".into()),
            ("empty", String::new()),
            ("short", c[0][..20].into()),
            ("trailing", format!("{} more\n", c[0])),
            ("newlines", format!("{}\n\n\n", c[0])),
            ("null", format!("{}\n", p.zero)),
            ("missing", format!("{}\n", "2".repeat(p.zero.len()))),
            ("spaces", format!("{}   \n", c[0])),
            ("bad name", format!("{}\n", c[0])),
            ("a..b", format!("{}\n", c[0])),
            ("dangling", "ref: refs/heads/nowhere\n".into()),
            ("tabs", "ref:\t refs/heads/main \n".into()),
            ("nonewline-symref", "ref: refs/heads/main".into()),
            ("bad-target", "ref: refs/heads/..\n".into()),
            ("odd-target", "ref: foo/bar\n".into()),
            ("empty-target", "ref: \n".into()),
            ("x.lock", format!("{}\n", c[0])),
            ("dir/x.lock", format!("{}\n", c[0])),
            (".hidden", format!("{}\n", c[0])),
        ] {
            p.write(&format!(".git/refs/heads/{name}"), &data);
            p.store(&["resolve-ref", &format!("refs/heads/{name}"), "0"]);
            p.store(&["update-ref", "m", &format!("refs/heads/{name}"), &c[1], &c[0], "0"]);
        }
        p.read_all();
        for name in ["garbage", "null", "dangling", "bad-target", "a..b", "empty", "bad name", "odd-target"] {
            let name = format!("refs/heads/{name}");
            p.store(&["update-ref", "m", &name, &c[1], "", "0"]);
            p.store(&["delete-ref", "m", &name, &c[0], "0"]);
            p.store(&["delete-refs", "0", "m", &name]);
            p.store(&["delete-refs", "REF_NO_DEREF", "m", &name]);
        }
        p.read_all();
        for side in SIDES {
            symlink("refs/heads/main", p.root.join(side).join(".git/refs/heads/link")).unwrap();
            symlink("../../../elsewhere", p.root.join(side).join(".git/refs/heads/link2")).unwrap();
            symlink("main", p.root.join(side).join(".git/refs/heads/link3")).unwrap();
            fs::create_dir_all(p.root.join(side).join(".git/refs/heads/deep/empty/dirs")).unwrap();
        }
        p.read_all();
        for name in ["link", "link2", "link3"] {
            p.store(&["resolve-ref", &format!("refs/heads/{name}"), "0"]);
            p.store(&["update-ref", "m", &format!("refs/heads/{name}"), &c[2], "", "0"]);
        }
        p.store(&["update-ref", "m", "refs/heads/deep", &c[2], "", "0"]);
        p.git(&["pack-refs", "--all"]);
        p.read_all();
        for (reflog, lines) in [
            ("a", format!("{} {} X <x> 12 +0000\tok\nbroken\n{} {} X <x> 13 -0100\n", c[0], c[1], c[1], c[2])),
            ("b", format!("{} {} no mail 12 +0000\tm\n{0} {1} A <a> x +0000\tm\n", c[0], c[1])),
            ("c", format!("\n\n{} {} X <x> 12 +0000\tunterminated", c[0], c[1])),
            ("d", String::new()),
            ("e", format!("{} {} X <x> 99999999999 +9999\t{}\n", c[0], c[1], "long ".repeat(600)).repeat(5)),
        ] {
            p.write(&format!(".git/logs/refs/heads/{reflog}"), &lines);
            p.store(&["for-each-reflog-ent", &format!("refs/heads/{reflog}")]);
            p.store(&["for-each-reflog-ent-reverse", &format!("refs/heads/{reflog}")]);
        }
        p.read_all();
    });
}

#[test]
fn broken_packed_refs() {
    each_repo(&["files"], |p| {
        let c = &p.c;
        let header = "# pack-refs with: peeled fully-peeled sorted \n";
        let line = |i: usize, name: &str| format!("{} refs/heads/{name}\n", c[i]);
        let missing = "2".repeat(p.zero.len());
        for data in [
            String::new(),
            header.to_owned(),
            line(0, "a") + &line(1, "b"),
            line(1, "z") + &line(0, "b") + &line(2, "c"),
            header.to_owned() + &line(1, "z") + &line(0, "b") + &line(2, "c"),
            "# pack-refs with: peeled \n".to_owned() + &line(1, "z") + &line(0, "b"),
            "# pack-refs with: peeled \n".to_owned() + &format!("{} refs/tags/v2\n^{}\n", p.tag, c[1]),
            header.to_owned() + &format!("{} refs/tags/v2\n^{}\n{}", p.tag, c[1], line(0, "z")),
            header.to_owned() + &format!("{} refs/tags/v2\n^garbage\n{}", p.tag, line(0, "z")),
            header.to_owned() + &format!("^{}\n{}", c[1], line(0, "z")),
            header.to_owned() + &line(0, "a") + "garbage\n" + &line(1, "z"),
            header.to_owned() + &line(0, "a") + "garbage",
            header.to_owned() + &line(0, "a") + &c[0],
            header.to_owned() + &line(0, "a") + line(0, "unterminated").trim_end(),
            header.to_owned() + &line(0, "a..b") + &line(0, "c"),
            header.to_owned() + &line(0, "../../../x") + &line(0, "z"),
            header.to_owned() + &format!("{missing} refs/heads/m\n{} refs/heads/n\n", p.zero),
            header.to_owned() + &format!("{}\trefs/heads/m\n{}  refs/heads/n\n", c[0], c[1]),
            header.trim_end().to_owned(),
            "# something else\n".to_owned() + &line(0, "a"),
            "# pack-refs with: unknown traits \n# another\n".to_owned() + &line(0, "a"),
            header.to_owned() + &line(0, "main") + &line(0, "dup") + &line(1, "dup"),
        ] {
            p.write(".git/packed-refs", &data);
            p.read_all();
            for name in ["a", "z", "dup", "m", "n"] {
                p.store(&["resolve-ref", &format!("refs/heads/{name}"), "0"]);
            }
            p.git(&["pack-refs", "--all"]);
            p.store(&["delete-ref", "m", "refs/heads/z", &p.zero, "0"]);
            p.read_all();
            p.write(".git/refs/heads/main", &format!("{}\n", c[2]));
        }
        p.remove(".git/packed-refs");
        for side in SIDES {
            fs::create_dir(p.root.join(side).join(".git/packed-refs")).unwrap();
        }
        p.git(&["refs", "verify"]);
        p.store(&["for-each-ref", "refs/"]);
    });
}

/// Files that other processes would have locked, and what is not permitted.
#[test]
fn locks() {
    each_repo(&["files"], |p| {
        let c = &p.c;
        for (name, value) in [("core.filesRefLockTimeout", "50"), ("core.packedRefsTimeout", "50")] {
            p.setup(&["config", name, value]);
        }
        p.setup(&["update-ref", "refs/heads/a", &c[0]]);
        p.setup(&["pack-refs", "--all"]);
        p.setup(&["update-ref", "refs/heads/b", &c[0]]);
        let attempts = || {
            for name in ["refs/heads/a", "refs/heads/b", "HEAD"] {
                p.store(&["update-ref", "m", name, &c[1], "", "0"]);
                p.store(&["delete-ref", "m", name, &p.zero, "0"]);
                p.store(&["delete-refs", "0", "m", name, "refs/heads/main"]);
                p.store(&["rename-ref", name, "refs/heads/c", "m"]);
                p.store(&["create-symref", name, "refs/heads/c", "m"]);
            }
            p.git(&["pack-refs", "--all"]);
            p.update(&["--batch-updates"], &format!("update refs/heads/a {}\nupdate refs/heads/q {0}\n", c[2]));
            p.read_all();
        };
        for lock in ["packed-refs.lock", "refs/heads/a.lock", "HEAD.lock", "refs/heads/main.lock", "packed-refs.new"] {
            p.write(&format!(".git/{lock}"), "");
            attempts();
            for side in SIDES {
                _ = fs::remove_file(p.root.join(side).join(".git").join(lock));
            }
            p.setup(&["symbolic-ref", "HEAD", "refs/heads/main"]);
            for name in ["a", "b", "main"] {
                p.setup(&["update-ref", &format!("refs/heads/{name}"), &c[0]]);
            }
        }
        for dir in [".git/refs/heads", ".git/logs/refs/heads", ".git"] {
            for mode in [0o555, 0o755] {
                for side in SIDES {
                    let path = p.root.join(side).join(dir);
                    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
                }
                if mode == 0o555 {
                    attempts();
                }
            }
        }
    });
}

#[test]
fn hooks() {
    each_repo(FORMATS, |p| {
        let c = &p.c;
        p.setup(&["pack-refs", "--all"]);
        let hook = |body: &str| {
            p.write(".git/hooks/reference-transaction", &format!("#!/bin/sh\n{body}\n"));
            for side in SIDES {
                let path = p.root.join(side).join(".git/hooks/reference-transaction");
                fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
            }
        };
        hook("{ echo \"$@\"; cat; } >>trace-hook");
        let input = format!("update refs/heads/main {}\ncreate refs/heads/x {}\ndelete refs/tags/v1\n", c[0], c[1]);
        p.update(&["-m", "m"], &input);
        p.update(&["-m", "m"], &format!("start\n{input}abort\n"));
        p.update(&["-m", "m"], "symref-update refs/heads/s refs/heads/main\n");
        p.store(&["create-symref", "HEAD", "refs/heads/x", "m"]);
        p.store(&["delete-refs", "0", "m", "refs/heads/x", "refs/heads/s"]);
        p.git(&["pack-refs", "--all"]);
        let [theirs, ours] = SIDES.map(|side| fs::read_to_string(p.root.join(side).join("trace-hook")).unwrap());
        assert_eq!(theirs, ours);
        for state in ["preparing", "prepared", "committed", "aborted"] {
            hook(&format!("test \"$1\" != {state}"));
            p.update(&["-m", "m"], &format!("create refs/heads/{state} {}\n", c[1]));
        }
        p.read_all();
    });
}

#[test]
fn worktrees() {
    each_repo(FORMATS, |p| {
        let c = &p.c;
        let list = || p.git(&["worktree", "list", "--porcelain"]);
        p.setup(&["worktree", "add", "-q", "wt/one", "-b", "one"]);
        p.setup(&["worktree", "add", "-q", "--detach", "wt/two", &c[1]]);
        p.setup(&["worktree", "lock", "--reason", "for a test", "wt/two"]);
        list();
        for store in ["main", "worktree:main", "worktree:one", "worktree:two", "worktree:none"] {
            p.store_of(store, &["for-each-ref", ""]);
            for name in ["HEAD", "refs/bisect/bad", "refs/worktree/x", "refs/heads/shared", "refs/heads/one"] {
                p.store_of(store, &["update-ref", "m", name, &c[1], "", "0"]);
                p.store_of(store, &["resolve-ref", name, "0"]);
            }
            for name in ["main-worktree/HEAD", "main-worktree/refs/bisect/bad", "worktrees/one/refs/bisect/bad"] {
                p.store_of(store, &["resolve-ref", name, "0"]);
                p.store_of(store, &["update-ref", "m", name, &c[2], "", "0"]);
                p.store_of(store, &["for-each-reflog-ent", name]);
            }
            for name in ["worktrees/two/HEAD", "worktrees/two/ORIG_HEAD", "worktrees/none/HEAD", "main-worktree/x"] {
                p.store_of(store, &["resolve-ref", name, "0"]);
                p.store_of(store, &["update-ref", "m", name, &c[3], "", "0"]);
            }
            p.store_of(store, &["update-ref", "m", "worktrees/one/refs/heads/x", &c[3], "", "0"]);
            p.store_of(store, &["create-symref", "HEAD", "refs/heads/shared", "m"]);
            p.store_of(store, &["for-each-ref", ""]);
            p.store_of(store, &["for-each-reflog"]);
            p.git(&["refs", "verify"]);
        }
        p.git(&["pack-refs", "--all"]);
        p.read_all();
        p.store_of("worktree:one", &["delete-ref", "m", "refs/bisect/bad", &c[1], "0"]);
        p.store_of("worktree:one", &["delete-refs", "0", "m", "refs/worktree/x", "refs/heads/shared"]);
        p.store_of("worktree:two", &["for-each-ref", "refs/"]);
        // Damaged administrative files.
        p.write(".git/worktrees/one/gitdir", "elsewhere/.git\n");
        list();
        p.write(".git/worktrees/one/gitdir", "");
        p.write(".git/worktrees/two/HEAD", "garbage\n");
        list();
        p.git(&["refs", "verify"]);
        p.remove(".git/worktrees/one/gitdir");
        list();
        p.setup(&["config", "core.bare", "true"]);
        list();
    });
}

#[test]
fn expiry() {
    each_repo(FORMATS, |p| {
        let c = &p.c;
        for i in [0, 4, 1, 4, 2, 3, 1, 0, 3] {
            p.clock.fetch_add(100_000, Ordering::Relaxed);
            p.store(&["update-ref", &format!("to {i}"), "refs/heads/main", &c[i], "", "0"]);
            p.store(&["update-ref", &format!("to {i}"), "refs/heads/topic", &c[i], "", "0"]);
        }
        let reflog = |args: &[&str]| p.git(&[&["reflog"], args].concat());
        reflog(&["delete", "main@{1}", "--dry-run", "--verbose"]);
        reflog(&["delete", "main@{1}", "--verbose"]);
        reflog(&["delete", "main@{0}", "--rewrite"]);
        reflog(&["delete", "main@{0}", "--updateref"]);
        reflog(&["delete", "main@{0}", "--updateref", "--rewrite"]);
        reflog(&["delete", "main@{100}"]);
        reflog(&["delete", "main"]);
        reflog(&["delete", "nothing@{0}"]);
        reflog(&["delete", "topic@{2023-11-17 12:00:00}", "--verbose"]);
        reflog(&["expire", "--expire=2023-11-17", "--expire-unreachable=2023-11-22", "--verbose", "topic"]);
        reflog(&["expire", "--expire=never", "--expire-unreachable=2023-11-23", "--verbose", "topic", "main"]);
        reflog(&["expire", "--expire=never", "--expire-unreachable=now", "--verbose", "HEAD"]);
        p.read_all();
        p.store(&["update-ref", "stash", "refs/stash", &c[3], "", "REF_FORCE_CREATE_REFLOG"]);
        p.setup(&["config", "gc.refs/heads/m*.reflogExpire", "never"]);
        p.setup(&["config", "gc.refs/heads/m*.reflogExpireUnreachable", "never"]);
        reflog(&["expire", "--all", "--verbose", "--dry-run"]);
        reflog(&["expire", "--all", "--verbose"]);
        reflog(&["expire", "--all", "--verbose", "--expire=now"]);
        p.read_all();
    });
}

/// New repositories.
#[test]
fn initialization() {
    each_repo(FORMATS, |p| {
        for args in [&["init", "sub"][..], &["init", "-q", "--bare", "-b", "trunk", "bare"], &["init", "-q", "."]] {
            p.git(args);
        }
        p.git(&["init", "-b", "x..y", "bad"]);
        p.compare(&["git", "init", "env"], "", &[("GIT_DEFAULT_HASH", "sha256"), ("GIT_WORK_TREE", ".")]);
        p.git(&["init", "--separate-git-dir", "moved", "."]);
        p.git(&["init", "-b", "other"]);
    });
}

/// Like `write()` for the tables of the stack, whose names differ.
fn damage_tables(p: &Pair, damage: impl Fn(&Path, usize)) {
    for side in SIDES {
        let dir = p.root.join(side).join(".git/reftable");
        let list = fs::read_to_string(dir.join("tables.list")).unwrap();
        list.lines().enumerate().for_each(|(i, name)| damage(&dir.join(name), i));
    }
}

#[test]
fn reftable_stacks() {
    each_repo(&["reftable"], |p| {
        let c = &p.c;
        let no_compaction = [("GIT_TEST_REFTABLE_AUTOCOMPACTION", "false")];
        let add = |name: &str, n: usize, env: &[(&str, &str)]| {
            for i in 0..n {
                let name = format!("refs/heads/{name}{i}");
                p.compare(&["test-tool", "ref-store", "main", "update-ref", "m", &name, &c[i % 4], "", "0"], "", env);
            }
        };
        add("a", 7, &no_compaction);
        p.compare(&["git", "pack-refs", "--auto"], "", &[]);
        add("b", 7, &no_compaction);
        p.compare(&["git", "pack-refs", "--all"], "", &[]);
        p.setup(&["config", "reftable.geometricFactor", "5"]);
        add("c", 7, &[]);
        for (name, value) in [("blockSize", "256"), ("restartInterval", "3"), ("indexObjects", "false")] {
            p.setup(&["config", &format!("reftable.{name}"), value]);
        }
        let many: String = (0..200).map(|i| format!("create refs/heads/many{i:03} {}\n", c[i % 4])).collect();
        p.update(&["-m", &"a long message ".repeat(20)], &many);
        p.git(&["pack-refs"]);
        p.read_all();
        for excluded in [&["refs/heads/many"][..], &["refs/heads/many1", "refs/heads/a", "refs/z"], &["refs/h*"]] {
            p.store(&[&["for-each-ref--exclude", "refs/"], excluded].concat());
        }
        for (name, value) in [
            ("blockSize", "16777216"),
            ("restartInterval", "65536"),
            ("geometricFactor", "256"),
            ("lockTimeout", "-2"),
            ("lockTimeout", "x"),
            ("lockTimeout", "20"),
        ] {
            let env = [
                ("GIT_CONFIG_COUNT", "1"),
                ("GIT_CONFIG_KEY_0", &format!("reftable.{name}")[..]),
                ("GIT_CONFIG_VALUE_0", value),
            ];
            let args = ["test-tool", "ref-store", "main", "update-ref", "m", "refs/heads/cfg", &c[0], "", "0"];
            p.compare(&args, "", &env);
        }
        for value in ["always", "false", "true"] {
            p.setup(&["config", "core.logAllRefUpdates", value]);
            p.store(&["update-ref", "m", &format!("refs/other/{value}"), &c[0], "", "0"]);
            p.store(&["update-ref", "m", &format!("refs/heads/{value}"), &c[0], "", "0"]);
        }
        p.write("included", "[core]\n\tlogAllRefUpdates = always\n");
        p.setup(&["config", "includeIf.onbranch:main.path", "$PWD/included"]);
        p.store(&["update-ref", "m", "refs/other/included", &c[0], "", "0"]);
        p.git(&["reflog", "expire", "--expire=now", "main"]);
        p.setup(&["config", "core.sharedRepository", "0660"]);
        p.store(&["update-ref", "m", "refs/heads/shared", &c[0], "", "0"]);
        damage_tables(p, |path, _| {
            assert!(!path.exists() || fs::metadata(path).unwrap().permissions().mode() & 0o7000 == 0);
        });
        p.read_all();
    });
}

#[test]
fn reftable_locks() {
    each_repo(&["reftable"], |p| {
        let c = &p.c;
        p.setup(&["config", "reftable.lockTimeout", "20"]);
        let attempts = || {
            p.store(&["update-ref", "m", "refs/heads/a", &c[1], "", "0"]);
            p.store(&["delete-ref", "m", "refs/heads/a", &p.zero, "0"]);
            p.store(&["delete-refs", "0", "m", "refs/heads/a", "refs/heads/main"]);
            p.store(&["rename-ref", "refs/heads/main", "refs/heads/c", "m"]);
            p.store(&["create-symref", "refs/heads/s", "refs/heads/c", "m"]);
            p.store(&["create-reflog", "refs/heads/l"]);
            p.store(&["delete-reflog", "refs/heads/main"]);
            p.git(&["reflog", "expire", "--expire=now", "--all"]);
            p.git(&["pack-refs"]);
            p.update(&["--batch-updates"], &format!("update refs/heads/a {}\nupdate refs/heads/q {0}\n", c[2]));
            p.read_all();
        };
        p.write(".git/reftable/tables.list.lock", "");
        attempts();
        p.remove(".git/reftable/tables.list.lock");
        for mode in [0o555, 0o755] {
            for side in SIDES {
                let path = p.root.join(side).join(".git/reftable");
                fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
            }
            attempts();
        }
    });
}

#[test]
fn broken_reftables() {
    let name = |path: &Path| path.file_name().unwrap().to_str().unwrap().to_owned();
    let truncate = |path: &Path, len: u64| fs::File::options().write(true).open(path).unwrap().set_len(len).unwrap();
    let flip = |path: &Path, at: usize| {
        let mut data = fs::read(path).unwrap();
        let at = at.min(data.len() - 1);
        data[at] ^= 0x55;
        fs::write(path, data).unwrap();
    };
    let list = |path: &Path, data: &str| fs::write(path.with_file_name("tables.list"), data).unwrap();
    let cases: Vec<Box<dyn Fn(&Path)>> = vec![
        Box::new(move |path| truncate(path, 0)),
        Box::new(move |path| truncate(path, 60)),
        Box::new(move |path| flip(path, 0)),
        Box::new(move |path| flip(path, 5)),
        Box::new(move |path| flip(path, 30)),
        Box::new(move |path| flip(path, 45)),
        Box::new(move |path| flip(path, usize::MAX)),
        Box::new(move |path| list(path, "")),
        Box::new(move |path| list(path, "garbage")),
        Box::new(move |path| list(path, &format!("{}\n0x1-0x2-3.ref\n", name(path)))),
        Box::new(move |path| {
            let odd = "0x000000000001-0x000000000009-zz.ref";
            fs::rename(path, path.with_file_name(odd)).unwrap();
            list(path, &format!("{odd}\n"));
        }),
        Box::new(|path| fs::remove_file(path).unwrap()),
        Box::new(|path| fs::remove_dir_all(path.parent().unwrap()).unwrap()),
    ];
    each_repo(&["reftable"], |p| {
        p.setup(&["pack-refs"]);
        for side in SIDES {
            copy_dir(&p.root.join(side).join(".git"), &p.root.join(format!("{side}.git")));
        }
        for case in &cases {
            damage_tables(p, |path, _| case(path));
            p.read_all();
            p.store(&["resolve-ref", "refs/heads/main", "0"]);
            p.store(&["reflog-exists", "refs/heads/main"]);
            p.store(&["update-ref", "m", "refs/heads/a", &p.c[1], "", "0"]);
            p.store(&["rename-ref", "refs/heads/main", "refs/heads/c", "m"]);
            p.store(&["delete-reflog", "refs/heads/main"]);
            p.git(&["pack-refs", "--auto"]);
            p.git(&["pack-refs"]);
            for side in SIDES {
                fs::remove_dir_all(p.root.join(side).join(".git")).unwrap();
                copy_dir(&p.root.join(format!("{side}.git")), &p.root.join(side).join(".git"));
            }
        }
    });
}

#[test]
fn migration() {
    each_repo(FORMATS, |p| {
        let c = &p.c;
        let formats = if p.root.join("ours/.git/reftable").exists() { FORMATS } else { &["reftable", "files"] };
        p.store(&["create-symref", "refs/remotes/o/HEAD", "refs/remotes/o/main"]);
        p.store(&["update-ref", "m", "refs/heads/a", &c[1], "", "0"]);
        p.store(&["update-ref", "m", "refs/heads/a", &c[2], "", "0"]);
        p.store(&["update-ref", "m", "ORIG_HEAD", &c[2], "", "0"]);
        p.store(&["create-reflog", "refs/heads/only-log"]);
        p.git(&["refs", "migrate", &format!("--ref-format={}", formats[1])]);
        for format in formats {
            let format = format!("--ref-format={format}");
            let dry_run = p.git(&["refs", "migrate", "--dry-run", &format]);
            assert_eq!(dry_run.code, Some(0));
            for side in SIDES {
                for e in fs::read_dir(p.root.join(side).join(".git")).unwrap().map(Result::unwrap) {
                    if e.file_name().to_str().unwrap().starts_with("ref_migration.") {
                        fs::remove_dir_all(e.path()).unwrap();
                    }
                }
            }
            p.git(&["refs", "migrate", &format]);
            p.read_all();
            p.store(&["update-ref", "m", "refs/heads/a", &c[3], "", "0"]);
            p.store(&["for-each-reflog-ent", "refs/heads/a"]);
        }
        p.git(&["refs", "migrate", "--no-reflog", &format!("--ref-format={}", formats[0])]);
        p.read_all();
        p.setup(&["worktree", "add", "-q", "--detach", "wt", &c[1]]);
        p.git(&["refs", "migrate", &format!("--ref-format={}", formats[1])]);
        p.read_all();
    });
}

/// Creates a file and a symbolic link in `dir` and returns their names. The
/// directory lists the file before the link, whatever its order is.
fn file_before_link(dir: &Path, names: [&str; 2], data: &str, target: impl Fn(&str) -> String) -> [String; 2] {
    for [file, link] in [names, [names[1], names[0]]] {
        fs::write(dir.join(file), data).unwrap();
        symlink(target(file), dir.join(link)).unwrap();
        let listed = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap());
        if listed.into_iter().find(|name| names.contains(&name.as_str())).unwrap() == file {
            return [file, link].map(str::to_owned);
        }
        for name in names {
            fs::remove_file(dir.join(name)).unwrap();
        }
    }
    panic!("the order of {} depends on the types of the files", dir.display());
}

/// A reference is read while the directory is listed: what happens to a later
/// entry in the meantime is seen. The first one leads to a FIFO, which stops the
/// reader until the test has changed the other one.
#[test]
fn changes_while_loose_refs_are_listed() {
    each_repo(&["files"], |p| {
        let args = ["test-tool", "ref-store", "main", "for-each-ref", "refs/heads/"];
        let outcomes = SIDES.map(|side| {
            let gitdir = p.root.join(side).join(".git");
            let target = gitdir.join("target");
            let fifo = gitdir.join("refs/fifo");
            fs::create_dir(&target).unwrap();
            assert!(Command::new("mkfifo").arg(&fifo).status().unwrap().success());
            let heads = gitdir.join("refs/heads");
            let [first, later] = file_before_link(&heads, ["x", "y"], "ref: refs/fifo\n", |_| "../../target".into());

            let mut child = p.command(side, &args, &[]).spawn().unwrap();
            // Without a reader this fails with ENXIO.
            let open = || fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(&fifo);
            let mut writer = loop {
                if let Ok(writer) = open() {
                    break writer;
                }
                assert!(child.try_wait().unwrap().is_none(), "the FIFO was not read");
                std::thread::sleep(std::time::Duration::from_millis(5));
            };
            fs::remove_dir(&target).unwrap();
            fs::write(&target, format!("{}\n", p.c[1])).unwrap();
            writer.write_all(format!("{}\n", p.c[0]).as_bytes()).unwrap();
            drop(writer);
            let out = child.wait_with_output().unwrap();
            let text = String::from_utf8(out.stdout).unwrap();
            assert!(text.contains(&format!("{} {first} ", p.c[0])), "{side}: {text}");
            assert!(text.contains(&format!("{} {later} ", p.c[1])), "{side}: {text}");
            (out.status.code(), text, String::from_utf8(out.stderr).unwrap())
        });
        assert_eq!(outcomes[0], outcomes[1]);
    });
}

/// The callback for the root references removes the file that a later link leads
/// to. The link is no regular file any more when its turn comes, and stays.
#[test]
fn root_refs_removed_while_they_are_listed() {
    each_repo(&["files"], |p| {
        let [_, link] = SIDES
            .map(|side| {
                let data = format!("{}\n", p.c[1]);
                file_before_link(&p.root.join(side).join(".git"), ["X_HEAD", "Y_HEAD"], &data, str::to_owned)
            })
            .into_iter()
            .reduce(|a, b| if a == b { a } else { panic!("{a:?} {b:?}") })
            .unwrap();
        assert_eq!(p.git(&["refs", "migrate", "--ref-format=reftable"]).code, Some(0));
        assert!(p.root.join("ours/.git").join(link).is_symlink());
    });
}

/// On macOS readdir() itself is replaced, so that this is not limited to the
/// work tree.
#[cfg(target_os = "macos")]
#[test]
fn decomposed_names() {
    each_repo(&["files"], |p| {
        p.setup(&["config", "core.precomposeunicode", "true"]);
        p.write(".git/refs/heads/a\u{308}", &format!("{}\n", p.c[1]));
        p.git(&["pack-refs", "--all"]);
        let packed = fs::read_to_string(p.root.join("ours/.git/packed-refs")).unwrap();
        assert!(packed.contains("refs/heads/\u{e4}\n"), "{packed}");
    });
}

/// Processes of both implementations increment the same references. Every
/// update that was reported as successful has to be in the reflog, in a chain.
#[test]
fn concurrent_writers() {
    each_repo(FORMATS, |p| {
        p.setup(&["config", "reftable.lockTimeout", "10000"]);
        p.setup(&["config", "core.filesRefLockTimeout", "10000"]);
        p.setup(&["config", "core.packedRefsTimeout", "10000"]);
        let writer = |program: &'static str| {
            move || {
                let mut done = 0;
                for i in 0..25 {
                    let own = format!("create refs/heads/{program}/{i} {}\n", p.c[i % 4]);
                    let input = format!("update refs/heads/shared {}\n{own}", p.c[i % 4]);
                    let args = [program, "update-ref", "-m", program, "--stdin"];
                    let outcome = p.run_side("theirs", &args, &input, &[]);
                    assert_eq!(outcome.code, Some(0), "{program} {i} {outcome:?} in {}", p.root.display());
                    done += 1;
                    if i % 8 == 7 {
                        let outcome = p.run_side("theirs", &[program, "pack-refs", "--all"], "", &[]);
                        assert!(outcome.code.is_some(), "{outcome:?}");
                    }
                }
                done
            }
        };
        // Neither is "git", which is upstream for this side.
        std::thread::scope(|s| {
            let writers = [s.spawn(writer("upstream")), s.spawn(writer("ours"))];
            assert_eq!(writers.map(|w| w.join().unwrap()), [25, 25]);
        });
        let read = |program: &str, args: &[&str]| {
            let outcome = p.run_side("theirs", &[&[program], args].concat(), "", &[]);
            assert_eq!(outcome.code, Some(0), "{outcome:?}");
            outcome.out
        };
        for program in ["test-tool", "ours"] {
            let refs = read(program, &["ref-store", "main", "for-each-ref", "refs/heads/"]);
            assert_eq!(refs.lines().count(), 52, "{refs}");
            let log = read(program, &["ref-store", "main", "for-each-reflog-ent", "refs/heads/shared"]);
            let mut last = p.zero.as_str();
            for line in log.lines() {
                let (old, new) = line.split_once(' ').unwrap();
                assert_eq!(old, last, "{log}");
                last = &new[..last.len()];
            }
        }
        read("upstream", &["refs", "verify"]);
    });
}

#[test]
fn traces() {
    each_repo(FORMATS, |p| {
        let c = &p.c;
        let env = [("GIT_TRACE_REFS", "1"), ("GIT_TRACE_BARE", "1")];
        let store = |args: &[&str]| p.compare(&[&["test-tool", "ref-store", "main"], args].concat(), "", &env);
        assert!(store(&["for-each-ref", "refs/"]).err.contains("ref_iterator_begin"));
        store(&["update-ref", "m", "refs/heads/a", &c[1], "", "0"]);
        store(&["update-ref", "m", "refs/heads/a", &c[1], &c[0], "0"]);
        store(&["resolve-ref", "refs/heads/none", "0"]);
        store(&["create-symref", "refs/heads/s", "refs/heads/a", "m"]);
        store(&["rename-ref", "refs/heads/a", "refs/heads/b", "m"]);
        store(&["create-reflog", "refs/heads/l"]);
        store(&["reflog-exists", "refs/heads/l"]);
        store(&["for-each-reflog"]);
        store(&["for-each-reflog-ent", "refs/heads/main"]);
        store(&["for-each-reflog-ent-reverse", "refs/heads/main"]);
        store(&["delete-reflog", "refs/heads/l"]);
        store(&["delete-refs", "0", "m", "refs/heads/b", "refs/tags/v1"]);
        p.compare(&["git", "reflog", "expire", "--expire=now", "main"], "", &env);
        p.compare(&["git", "pack-refs", "--all"], "", &env);
        p.compare(&["git", "refs", "verify"], "", &env);
    });
}

#[test]
fn submodules() {
    each_repo(FORMATS, |p| {
        let c = &p.c;
        for side in SIDES {
            copy_dir(&p.root.join(side).join(".git"), &p.root.join(side).join("sub.git"));
            fs::create_dir(p.root.join(side).join("plain")).unwrap();
        }
        p.write("sub/.git", "gitdir: ../sub.git\n");
        p.store_of("main", &["update-ref", "m", "HEAD", &c[0], "", "0"]);
        for name in ["submodule:sub", "submodule:sub/", "submodule:plain", "submodule:none"] {
            p.store_of(name, &["for-each-ref", "refs/"]);
            p.store_of(name, &["resolve-ref", "HEAD", "0"]);
            p.store_of(name, &["for-each-reflog"]);
            p.store_of(name, &["for-each-reflog-ent", "HEAD"]);
        }
        p.store_of("submodule:sub", &["update-ref", "m", "HEAD", &c[0], "", "0"]);
    });
}
