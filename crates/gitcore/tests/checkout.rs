//! Runs commands that write the working tree with upstream and with `ori` in
//! copies of the same repository, which must print the same and leave the same
//! files and index.

mod upstream;

use std::fmt::Write as _;
use std::fs::{File, FileTimes};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use upstream::Repo;

/// The template and a directory with our executable under the name of git.
struct Pair {
    repo: Repo,
    bin: PathBuf,
}

/// What a command printed and what it left behind.
#[derive(PartialEq, Debug)]
struct Outcome {
    printed: String,
    files: String,
    index: String,
}

impl Drop for Pair {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.bin);
    }
}

/// Without where a message was issued and without random names.
fn text(v: &[u8]) -> String {
    let v = String::from_utf8_lossy(v);
    let mut out = String::new();
    for l in v.lines() {
        let bug = l.strip_prefix("BUG: ").and_then(|l| l.split_once(": "));
        let mut l = bug.map_or(l, |(_, msg)| msg).to_owned();
        for name in [".merge_file_", ".merge_link_"] {
            let mut from = 0;
            while let Some(at) = l[from..].find(name) {
                from += at + name.len();
                l.replace_range(from..from + 6, "*");
            }
        }
        let _ = writeln!(out, "{l}");
    }
    out
}

fn list(dir: &Path, prefix: &str, out: &mut Vec<String>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let e = e.unwrap();
        let name = format!("{prefix}{}", e.file_name().to_str().unwrap());
        let meta = e.path().symlink_metadata().unwrap();
        if name == ".git" {
        } else if meta.is_dir() {
            out.push(format!("{name}/"));
            list(&e.path(), &format!("{name}/"), out);
        } else if meta.is_symlink() {
            out.push(format!("{name} -> {}", std::fs::read_link(e.path()).unwrap().display()));
        } else {
            let content = std::fs::read(e.path()).unwrap();
            let content = if content.len() > 200 {
                format!(
                    "{} bytes {:x}",
                    content.len(),
                    content.iter().fold(7u64, |h, c| h.wrapping_mul(31) + u64::from(*c))
                )
            } else {
                String::from_utf8_lossy(&content).into_owned()
            };
            // Names of temporary files are random.
            let name = text(name.as_bytes());
            out.push(format!("{} {:o} {content:?}", name.trim_end(), meta.permissions().mode()));
        }
    }
}

impl Pair {
    fn new(name: &str, format: &str) -> Option<Pair> {
        let repo = Repo::new(name, format)?;
        // Below <target>/<profile>; how deep depends on the version of cargo.
        let exe = std::env::current_exe().unwrap();
        let git = exe.ancestors().map(|p| p.join("git")).find(|p| p.is_file()).expect("the workspace has been built");
        let bin = PathBuf::from(format!("{}-bin", repo.dir.display()));
        std::fs::create_dir(&bin).unwrap();
        upstream::programs::install(&git, &bin);
        Some(Pair { repo, bin })
    }

    /// Runs the command in a fresh copy of the template that `prepare` changes.
    fn side(
        &self,
        ours: bool,
        cwd: &str,
        args: &[&str],
        env: &[(&str, &str)],
        input: &str,
        prepare: &dyn Fn(&Repo),
    ) -> Outcome {
        let dir = PathBuf::from(format!("{}-copy", self.repo.dir.display()));
        let status = std::process::Command::new("cp").arg("-Rp").args([&self.repo.dir, &dir]).status().unwrap();
        assert!(status.success());
        let copy = self.repo.at(dir);
        // The copies have other inodes.
        copy.run("git", &["update-index", "-q", "--refresh"], &[], b"");
        prepare(&copy);
        let bin = self.bin.to_str().unwrap();
        let mut env = env.to_vec();
        if ours {
            env.push(("GIT_EXEC_PATH", bin));
        }
        let program = if ours { self.bin.join("git") } else { "git".into() };
        let args = [&["-C", cwd], args].concat();
        let out = copy.run(program.to_str().unwrap(), &args, &env, input.as_bytes());
        let mut files = Vec::new();
        list(&copy.dir, "", &mut files);
        files.sort();
        // What depends on the inode is checked by the comparison with the files.
        let index = copy.run("git", &["ls-files", "--stage", "--debug"], &[], b"");
        let index = text(&index.stdout);
        let index: Vec<_> = index
            .lines()
            .filter(|l| !["  ctime", "  mtime", "  dev"].iter().any(|p| l.starts_with(p)))
            .map(|l| if l.starts_with("  uid") && l.ends_with("gid: 0") { "  no uid" } else { l })
            .collect();
        let more = |args: &[&str]| text(&copy.run("git", args, &[], b"").stdout);
        let index = format!(
            "{}\n{}{}{}{}{}{}",
            index.join("\n"),
            more(&["ls-files", "-t", "-v"]),
            more(&["diff-files", "--raw"]),
            more(&["ls-files", "--resolve-undo"]),
            more(&["ls-files", "--sparse", "--stage"]),
            more(&["count-objects"]),
            text(&copy.run("t/helper/test-tool", &["dump-cache-tree"], &[], b"").stdout)
        );
        Outcome {
            printed: format!("{:?}\n{}--\n{}", out.status.code(), text(&out.stdout), text(&out.stderr)),
            files: files.join("\n"),
            index,
        }
    }

    fn compare_with(
        &self,
        cwd: &str,
        args: &[&str],
        env: &[(&str, &str)],
        input: &str,
        prepare: &dyn Fn(&Repo),
    ) -> Outcome {
        let theirs = self.side(false, cwd, args, env, input, prepare);
        let ours = self.side(true, cwd, args, env, input, prepare);
        let what = format!("{args:?} {env:?} {input:?}");
        assert_eq!(ours.printed, theirs.printed, "{what}");
        assert_eq!(ours.files, theirs.files, "{what}");
        assert_eq!(ours.index, theirs.index, "{what}");
        theirs
    }

    fn compare(&self, args: &[&str], prepare: &dyn Fn(&Repo)) -> Outcome {
        self.compare_with(".", args, &[], "", prepare)
    }
}

/// Old files are not racy.
fn write_old(repo: &Repo, path: &str, content: &str) {
    repo.write(path, content);
    let time = SystemTime::now() - Duration::from_secs(1000);
    File::open(repo.dir.join(path)).unwrap().set_times(FileTimes::new().set_modified(time)).unwrap();
}

/// Files of all types, conversions and filters, with conflicts and skipped
/// entries in the index.
fn checkout_index_template(name: &str) -> Option<Pair> {
    let pair = Pair::new(name, "sha1")?;
    let repo = &pair.repo;
    write_old(
        repo,
        ".gitattributes",
        "*.crlf text eol=crlf\n*.id ident\n*.up filter=up\n*.utf working-tree-encoding=UTF-16LE\n",
    );
    for i in 0..12 {
        write_old(repo, &format!("dir{}/sub/file{i}", i % 3), &format!("content {i}\n"));
    }
    write_old(repo, "top", "top\n");
    write_old(repo, "big", &"0123456789abcdef\n".repeat(10000));
    write_old(repo, "empty", "");
    write_old(repo, "a.crlf", "one\ntwo\n");
    write_old(repo, "a.id", "$Id$\n");
    write_old(repo, "a.up", "upper\n");
    write_old(repo, "caf\u{e9}", "quoted\n");
    write_old(repo, "x/script", "#!/bin/sh\n");
    std::fs::set_permissions(repo.dir.join("x/script"), std::fs::Permissions::from_mode(0o755)).unwrap();
    symlink("../top", repo.dir.join("x/link")).unwrap();
    // Everything is old: ext4 can give a new file the inode of the one that was just removed, so that
    // within a second the index does not notice it.
    let link = std::ffi::CString::new(repo.dir.join("x/link").to_str().unwrap()).unwrap();
    let times = [libc::timespec { tv_sec: 1_700_000_000, tv_nsec: 0 }; 2];
    // SAFETY: the path is NUL-terminated, and there are two times.
    let set = unsafe { libc::utimensat(libc::AT_FDCWD, link.as_ptr(), times.as_ptr(), libc::AT_SYMLINK_NOFOLLOW) };
    assert_eq!(set, 0);
    repo.git(&["config", "filter.up.clean", "tr A-Z a-z"]);
    repo.git(&["config", "filter.up.smudge", "tr a-z A-Z"]);
    repo.git(&["add", "."]);
    let blob = |content: &str| {
        let oid = repo.git_with(&["hash-object", "-w", "--stdin"], &[], content.as_bytes());
        String::from_utf8(oid).unwrap().trim().to_owned()
    };
    let mut info = String::new();
    for stage in 1..4 {
        let _ = writeln!(info, "100644 {} {stage}\tconflict", blob(&format!("stage {stage}\n")));
    }
    let _ = writeln!(info, "100644 {} 2\tdir0/ours only", blob("ours\n"));
    let _ = writeln!(info, "120000 {} 3\tx/link3", blob("link target"));
    let _ = writeln!(info, "100644 {}\tb.utf", blob("wide\n"));
    let _ = writeln!(info, "100644 {}\tskipped", blob("skipped\n"));
    let _ = writeln!(info, "160000 {}\tmodule", "1".repeat(40));
    let _ = writeln!(info, "100644 {}\tz/missing", "2".repeat(40));
    repo.git_with(&["update-index", "--index-info"], &[], info.as_bytes());
    repo.git(&["update-index", "--skip-worktree", "skipped"]);
    Some(pair)
}

fn remove_files(repo: &Repo) {
    for e in std::fs::read_dir(&repo.dir).unwrap() {
        let e = e.unwrap();
        if e.file_name() == ".git" {
        } else if e.file_type().unwrap().is_dir() {
            std::fs::remove_dir_all(e.path()).unwrap();
        } else {
            std::fs::remove_file(e.path()).unwrap();
        }
    }
}

#[test]
fn checkout_index() {
    let Some(pair) = checkout_index_template("checkout-index") else { return };
    let nothing = |_: &Repo| ();
    let out = pair.compare(&["checkout-index", "-a"], &remove_files);
    assert!(out.files.contains("a.crlf 100644 \"one\\r\\ntwo\\r\\n\"") && out.files.contains("UPPER"), "{}", out.files);
    for args in [
        &["-a"][..],
        &["-a", "-f"],
        &["-a", "-u", "-f"],
        &["-a", "-u"],
        &["-a", "-n", "-f", "-u"],
        &["-a", "-q"],
        &["-a", "--prefix=out/"],
        &["-a", "--prefix=out-"],
        &["-a", "--ignore-skip-worktree-bits", "-f", "-q"],
        &["-a", "--stage=2", "-f"],
        &["-a", "--stage=3", "-u"],
        &["-a", "--stage=all"],
        &["-a", "--stage=all", "-z"],
        &["-a", "--stage=all", "--no-temp"],
        &["-a", "--temp"],
        &["-a", "--stage=4"],
        &["--temp", "conflict"],
        &["--temp", "--stage=1", "conflict", "x/link3", "top"],
        &["--stage=all", "conflict", "x/link3", "top", "dir0/ours only", "caf\u{e9}", "none"],
        &["-f", "top", "conflict", "skipped", "none", "module", "x"],
        &["-f", "-u", "--", "top", "x/link", "a.id"],
        &["--stage=2", "top", "x/link3"],
        &["-a", "top"],
        &["-a", "--stdin"],
        &["--stdin", "top"],
        &["-h"],
        &["--nonsense"],
    ] {
        // The options that matter with existing files, and the others.
        let existing = args.iter().any(|a| ["-f", "-q", "-n", "-u"].contains(a));
        let prepare: &dyn Fn(&Repo) = if existing { &nothing } else { &remove_files };
        pair.compare(&[&["checkout-index"], args].concat(), prepare);
    }
}

#[test]
fn checkout_index_paths_and_obstacles() {
    let Some(pair) = checkout_index_template("checkout-paths") else { return };
    let nothing = |_: &Repo| ();
    for (args, input) in [
        (&["--stdin"][..], "top\n\"caf\\303\\251\"\nconflict\n"),
        (&["--stdin", "-z", "-f"], "top\0caf\u{e9}\0x/script"),
        (&["--stdin"], "\"bad\n"),
        (&["--stdin"], "\"top\"x\n"),
        (&["--stdin"], "../outside\n"),
    ] {
        pair.compare_with(".", &[&["checkout-index"], args].concat(), &[], input, &remove_files);
    }
    for args in [&["-a", "-f"][..], &["-a", "--prefix=out/"], &["-a", "--stage=all"], &["-f", "sub/file0", "../top"]] {
        pair.compare_with("dir0", &[&["checkout-index"], args].concat(), &[], "", &nothing);
    }

    // What is in the way.
    let obstacles = |repo: &Repo| {
        remove_files(repo);
        repo.write("top/is/a/directory", "x");
        repo.write("dir0", "a file");
        symlink("dir2", repo.dir.join("dir1")).unwrap();
        symlink("elsewhere", repo.dir.join("a.id")).unwrap();
        repo.write("module/file", "in a submodule");
        repo.write("empty", "not empty");
        repo.write("out", "a file");
    };
    for args in [&["-a"][..], &["-a", "-f"], &["-a", "-f", "-u"], &["-a", "--prefix=out/"], &["-a", "-n"]] {
        let partly = |repo: &Repo| {
            for path in ["top", "dir0", "x", "a.crlf"] {
                let path = repo.dir.join(path);
                let _ = std::fs::remove_file(&path).or_else(|_| std::fs::remove_dir_all(&path));
            }
        };
        pair.compare(&[&["checkout-index"], args].concat(), &partly);
        pair.compare(&[&["checkout-index"], args].concat(), &obstacles);
        pair.compare(&[&["-c", "core.symlinks=false", "checkout-index"], args].concat(), &obstacles);
    }
}

#[test]
fn parallel_checkout() {
    let Some(pair) = checkout_index_template("parallel-checkout") else { return };
    for workers in ["2", "5"] {
        let env = [("GIT_TEST_CHECKOUT_WORKERS", workers)];
        for args in
            [&["-a"][..], &["-a", "-u"], &["-a", "-f", "-u", "--ignore-skip-worktree-bits"], &["-a", "--prefix=o/"]]
        {
            pair.compare_with(".", &[&["checkout-index"], args].concat(), &env, "", &remove_files);
        }
    }
    for config in ["checkout.thresholdForParallelism=1000", "checkout.thresholdForParallelism=-1"] {
        pair.compare(&["-c", "checkout.workers=4", "-c", config, "checkout-index", "-a", "-u"], &remove_files);
    }
    pair.compare_with(".", &["checkout-index", "-a"], &[("GIT_TEST_CHECKOUT_WORKERS", "x")], "", &remove_files);

    // Colliding names, if the file system folds case.
    let repo = &pair.repo;
    let oid = repo.text(&["hash-object", "-w", "top"]);
    for name in ["TOP", "DIR0/sub/file0", "X/link", "dir1/SUB/file4/below"] {
        repo.git(&["update-index", "--add", "--replace", "--cacheinfo", &format!("100644,{oid},{name}")]);
    }
    // Which one remains depends on the order in which the workers write.
    let env = [("GIT_TEST_CHECKOUT_WORKERS", "1")];
    pair.compare_with(".", &["checkout-index", "-a", "-f", "-u"], &env, "", &remove_files);
    pair.compare_with(".", &["checkout-index", "-a", "-f", "-u"], &[], "", &remove_files);
}

/// A small generator of pseudo-random numbers.
struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as usize % n
    }

    fn pick<'a, T>(&mut self, of: &'a [T]) -> &'a T {
        &of[self.below(of.len())]
    }
}

/// Names of which some contain others, with neighbours in between.
const NAMES: &[&str] =
    &["a", "a/b", "a/b/c", "a-", "a/b-", "a0", "a/b0/x", "d/e", "d/f/g", "d/f/h", "d.x", "d", "z/deep/er", "z/y"];

/// `git update-index --index-info` lines of a random tree.
fn random_entries(random: &mut Random, blobs: &[String], links: bool) -> String {
    let mut chosen: Vec<&str> = Vec::new();
    for name in NAMES {
        let clashes = |a: &str, b: &str| a.strip_prefix(b).is_some_and(|rest| rest.starts_with('/'));
        if random.below(2) == 0 && !chosen.iter().any(|c| clashes(c, name) || clashes(name, c)) {
            chosen.push(name);
        }
    }
    chosen.iter().fold(String::new(), |mut out, name| {
        // Mostly the same content, so that there is something to merge.
        let blob = if random.below(3) == 0 { random.pick(blobs) } else { &blobs[0] };
        let _ = match random.below(12) {
            0 => writeln!(out, "100755 {blob}\t{name}"),
            1 if links => writeln!(out, "120000 {blob}\t{name}"),
            2 if links => writeln!(out, "160000 {}\t{name}", "1".repeat(blob.len())),
            _ => writeln!(out, "100644 {blob}\t{name}"),
        };
        out
    })
}

fn random_tree(repo: &Repo, random: &mut Random, blobs: &[String], links: bool) -> String {
    let env = [("GIT_INDEX_FILE", ".git/scratch")];
    let _ = std::fs::remove_file(repo.dir.join(".git/scratch"));
    repo.git_with(&["update-index", "--index-info"], &env, random_entries(random, blobs, links).as_bytes());
    let tree = String::from_utf8(repo.git_with(&["write-tree"], &env, b"")).unwrap();
    tree.trim().to_owned()
}

fn blobs(repo: &Repo) -> Vec<String> {
    let write = |content: &str| repo.git_with(&["hash-object", "-w", "--stdin"], &[], content.as_bytes());
    ["one\n", "two\n", "three\n"].map(|c| String::from_utf8(write(c)).unwrap().trim().to_owned()).to_vec()
}

fn random_merges(name: &str, format: &str, seed: u64, sparse: &[&str], sparse_index: bool) {
    let Some(pair) = Pair::new(name, format) else { return };
    let repo = &pair.repo;
    let mut random = Random(seed);
    let blobs = blobs(repo);
    if !sparse.is_empty() {
        repo.git(&["config", "core.sparseCheckout", "true"]);
        repo.git(&["config", "core.sparseCheckoutCone", if sparse.contains(&"/*") { "true" } else { "false" }]);
        repo.write(".git/info/sparse-checkout", format!("{}\n", sparse.join("\n")));
    }
    repo.git(&["config", "index.sparse", if sparse_index { "true" } else { "false" }]);
    repo.write(".git/info/exclude", "*0\n");
    let (mut succeeded, mut sparse_dirs) = (0, false);
    for _ in 0..20 {
        let trees: Vec<String> = (0..3).map(|_| random_tree(repo, &mut random, &blobs, true)).collect();
        // The second or third tree is the one that was checked out.
        let count = 1 + random.below(3);
        let head = if count == 1 { &trees[2] } else { &trees[count - 2] };
        let changes: Vec<(usize, &str, usize)> =
            (0..random.below(3)).map(|_| (random.below(6), *random.pick(NAMES), random.below(3))).collect();
        let prepare = |repo: &Repo| {
            repo.run("git", &["read-tree", "-m", "-u", head], &[], b"");
            for (change, name, content) in &changes {
                let path = repo.dir.join(name);
                let content = ["one\n", "two\n", "new\n"][*content];
                match change {
                    0 | 1 => {
                        let _ = std::fs::create_dir_all(path.parent().unwrap());
                        // Always another time than that of the entry, instead of only if
                        // the second has changed.
                        if std::fs::write(&path, content).is_ok() {
                            let time = SystemTime::now() - Duration::from_secs(1000);
                            File::open(&path).unwrap().set_times(FileTimes::new().set_modified(time)).unwrap();
                        }
                    }
                    2 => _ = std::fs::remove_file(&path).or_else(|_| std::fs::remove_dir_all(&path)),
                    3 => {
                        // Upstream adds a file again, and so invalidates the trees above
                        // it, if the index is of the same second.
                        let time = SystemTime::now() + Duration::from_secs(10);
                        let index = File::options().append(true).open(repo.dir.join(".git/index")).unwrap();
                        index.set_times(FileTimes::new().set_modified(time)).unwrap();
                        repo.run("git", &["add", "-A"], &[], b"");
                    }
                    4 => _ = repo.run("git", &["update-index", "--force-remove", name], &[], b""),
                    _ => {
                        let line = format!("0 {} 0\t{name}\n", "0".repeat(blobs[0].len()));
                        let line = format!("{line}100644 {} 2\t{name}\n100644 {} 3\t{name}\n", blobs[0], blobs[1]);
                        repo.run("git", &["update-index", "--index-info"], &[], line.as_bytes());
                    }
                }
            }
        };
        let mode: &[&str] = match random.below(8) {
            0 => &["-m"],
            1 => &["-m", "-i"],
            2 | 3 => &["--reset", "-u"],
            4 if count == 1 => &["--prefix=d/new", "-u"],
            5 => &["-m", "-u", "-v", "--aggressive"],
            6 => &["-m", "--trivial", "-u"],
            _ => &["-m", "-u"],
        };
        let trees: Vec<&str> = trees[..count].iter().map(String::as_str).collect();
        let args = [&["read-tree"], mode, &trees].concat();
        eprintln!("head {head}, {changes:?}, {args:?}");
        let outcome = pair.compare(&args, &prepare);
        succeeded += usize::from(outcome.printed.starts_with("Some(0)"));
        sparse_dirs |= outcome.index.contains("\n040000 ");
        if random.below(4) == 0 {
            pair.compare(&[&["read-tree", "--debug-unpack", "-m"], &trees[..]].concat(), &prepare);
        }
    }
    assert!((3..20).contains(&succeeded), "{succeeded} merges succeeded");
    assert_eq!(sparse_dirs, sparse_index);
}

#[test]
fn random_merges_sha1() {
    random_merges("read-tree", "sha1", 0x1234_5678_9abc_def1, &[], false);
}

#[test]
fn random_merges_sha256() {
    random_merges("read-tree", "sha256", 0xfeed_beef_dead_cafe, &[], false);
}

#[test]
fn random_merges_with_patterns() {
    random_merges("read-tree-patterns", "sha1", 0x9e37_79b9_7f4a_7c15, &["a", "/d/*", "!g"], false);
}

#[test]
fn random_merges_in_cone_mode() {
    random_merges("read-tree-cone", "sha1", 0x2545_f491_4f6c_dd1d, &["/*", "!/*/", "/a/", "!/a/*/", "/d/f/"], false);
}

#[test]
fn random_merges_with_a_sparse_index() {
    random_merges("read-tree-sparse", "sha1", 0x1357_9bdf_0246_8ace, &["/*", "!/*/", "/z/"], true);
}

#[test]
fn read_tree() {
    let Some(pair) = Pair::new("read-tree-cases", "sha1") else { return };
    let repo = &pair.repo;
    let nothing = |_: &Repo| ();
    for i in 0..30 {
        write_old(repo, &format!("dir{}/sub/file{i}", i % 3), &format!("content {i}\n"));
    }
    write_old(repo, "top", "top\n");
    write_old(repo, "sub/a", "a\n");
    write_old(repo, "sub/b/c", "c\n");
    let first = repo.commit("first", 1_700_000_000, 1_700_000_000);
    write_old(repo, "top", "changed\n");
    std::fs::remove_dir_all(repo.dir.join("dir1")).unwrap();
    std::fs::remove_dir_all(repo.dir.join("sub")).unwrap();
    write_old(repo, "sub", "a file now\n");
    write_old(repo, "added/file", "added\n");
    let second = repo.commit("second", 1_700_000_001, 1_700_000_001);
    let second_tree = format!("{second}^{{tree}}");
    let (first, second) = (first.as_str(), second.as_str());

    for args in [
        &["--empty"][..],
        &[],
        &["--empty", first],
        &[first],
        &["-m", first],
        &["-m"],
        &["-m", "--reset", first],
        &["-u", first],
        &["-i", first],
        &["-m", "-u", "-i", first],
        &["--prefix=/x", first],
        &["--prefix=x/", first],
        &["--prefix=x", "-u", first],
        &["--prefix=top", "-u", first],
        &["--prefix=added/", first],
        &["-m", "-u", second, first],
        &["-m", "-u", "-n", second, first],
        &["-m", "-u", first, second],
        &["-m", "-u", "--exclude-per-directory=.gitignore", second, first],
        &["-m", "--exclude-per-directory=.gitignore", second, first],
        &["-m", "-u", "--exclude-per-directory=x", second, first],
        &["--reset", "-u", first],
        &["--reset", "-u", "--super-prefix=outer/", first],
        &["-m", "-u", "--super-prefix=outer/", "-q", first],
        &["-m", first, second, second_tree.as_str()],
        &["-m", "-u", first, first, second, second],
        &["-m", "none"],
        &["-m", "HEAD:top"],
        &["-m", "--index-output=.git/other", first],
        &["-h"],
        &["-m", second, second, second, second, second, second, second, second, second],
    ] {
        pair.compare(&[&["read-tree"], args].concat(), &nothing);
    }

    // What must not be lost.
    let dirty = |repo: &Repo| {
        repo.write("top", "local\n");
        repo.write("dir1/sub/file1", "untracked\n");
        repo.write("dir0/sub/file0", "local\n");
        repo.write("added/untracked", "x\n");
    };
    let ignored = |repo: &Repo| {
        repo.write(".git/info/exclude", "file1\nuntracked\n");
        dirty(repo);
    };
    let blocked = |repo: &Repo| {
        std::fs::remove_dir_all(repo.dir.join("dir0")).unwrap();
        repo.write("dir0", "a file\n");
        symlink("dir2", repo.dir.join("dir1")).unwrap();
        repo.write("x", "a file\n");
    };
    let conflicts = |repo: &Repo| {
        let oid = repo.text(&["rev-parse", "HEAD:top"]);
        let info =
            format!("0 {} 0\ttop\n100644 {oid} 1\ttop\n100644 {oid} 3\ttop\n100644 {oid} 2\tdir1\n", "0".repeat(40));
        repo.git_with(&["update-index", "--index-info"], &[], info.as_bytes());
    };
    for prepare in [&dirty as &dyn Fn(&Repo), &ignored, &blocked, &conflicts] {
        for args in [
            &["-m", "-u", second, first][..],
            &["-m", second, first],
            &["-m", "-i", second, first],
            &["-m", "-u", first],
            &["--reset", first],
            &["--reset", "-u", first],
            &["--reset", "-u", second],
            &["-m", "-u", first, second, first],
            &["-m", "-u", "--aggressive", first, second, first],
            &["--prefix=x/", "-u", first],
        ] {
            pair.compare(&[&["read-tree"], args].concat(), prepare);
        }
    }

    // The index keeps its form.
    for form in [&["--split-index"][..], &["--index-version=4"], &["--index-version", "4", "--split-index"]] {
        let prepare = |repo: &Repo| drop(repo.git(&[&["update-index"], form].concat()));
        pair.compare(&["read-tree", "-m", "-u", second, first], &prepare);
        pair.compare(&["read-tree", "--reset", "-u", first], &prepare);
    }
    let env = [("GIT_TEST_CHECKOUT_WORKERS", "3"), ("GIT_PROGRESS_DELAY", "0")];
    pair.compare_with(".", &["read-tree", "-m", "-u", second, first], &env, "", &nothing);
    pair.compare_with("dir0", &["read-tree", "-m", "-u", second, first], &[], "", &nothing);
}

/// Every index that a merge or a file can leave behind.
#[test]
fn write_tree() {
    for format in ["sha1", "sha256"] {
        let Some(pair) = Pair::new("write-tree", format) else { return };
        let repo = &pair.repo;
        let blobs = blobs(repo);
        let mut random = Random(0xabcd_ef01_2345_6789);
        for i in 0..6 {
            let entries = random_entries(&mut random, &blobs, true);
            let prepare = |repo: &Repo| {
                repo.git_with(&["update-index", "--index-info"], &[], entries.as_bytes());
                match i {
                    1 => _ = repo.git(&["write-tree"]),
                    2 => _ = repo.git(&["update-index", "--index-version=4", "--split-index"]),
                    _ => {}
                }
                if i == 3 {
                    repo.git(&["write-tree"]);
                    repo.write("d.y/new", "new\n");
                    repo.git(&["add", "d.y/new"]);
                }
            };
            assert!(pair.compare(&["write-tree"], &prepare).printed.starts_with("Some(0)"));
            for args in [&["--prefix=a/"][..], &["--prefix=d"], &["--prefix=none/"], &["--ignore-cache-tree"]] {
                pair.compare(&[&["write-tree"], args].concat(), &prepare);
            }
        }
        let conflict = format!("100644 {} 2\tb\n100644 {} 3\tb\n", blobs[0], blobs[1]);
        let missing = format!("100644 {}\tgone\n", "2".repeat(blobs[0].len()));
        let index = |info: String| {
            move |repo: &Repo| drop(repo.git_with(&["update-index", "--index-info"], &[], info.as_bytes()))
        };
        pair.compare(&["write-tree"], &index(conflict));
        pair.compare(&["write-tree"], &index(missing.clone()));
        pair.compare(&["write-tree", "--missing-ok"], &index(missing));
        pair.compare(&["write-tree"], &|repo| repo.write(".git/index", "garbage"));
        pair.compare(&["write-tree"], &|repo| repo.write(".git/index.lock", ""));
        pair.compare(&["write-tree"], &|_| ());
        pair.compare(&["write-tree", "-h"], &|_| ());
        pair.compare(&["write-tree"], &|repo| {
            repo.write("later", "x\n");
            repo.write("now", "x\n");
            repo.git(&["add", "now"]);
            repo.git(&["add", "-N", "later"]);
        });
    }
}

/// `ls-files --with-tree` shows what this makes of the index.
#[test]
fn overlays_a_tree() {
    let Some(pair) = Pair::new("overlay", "sha1") else { return };
    let repo = &pair.repo;
    let blobs = blobs(repo);
    let mut random = Random(0x0bad_cafe_1234_5678);
    for _ in 0..8 {
        let tree = random_tree(repo, &mut random, &blobs, true);
        let _ = std::fs::remove_file(repo.dir.join(".git/index"));
        let mut entries = random_entries(&mut random, &blobs, true);
        let _ = write!(entries, "100644 {0} 1\tm\n100644 {0} 2\tm\n100644 {0} 3\tn/n\n", blobs[0]);
        repo.git_with(&["update-index", "--index-info"], &[], entries.as_bytes());
        std::fs::create_dir_all(repo.dir.join("a")).unwrap();
        for prefix in ["", "a"] {
            let dir = format!("./{prefix}");
            let tree = format!("--with-tree={tree}");
            let theirs = repo.git(&["-C", &dir, "ls-files", "--full-name", &tree]);
            let ours = repo.ours(&["-C", &dir, "overlay-tree", &tree["--with-tree=".len()..]], &[], b"");
            assert_eq!(text(&ours.stdout), text(&theirs), "{entries}");
        }
    }
}
