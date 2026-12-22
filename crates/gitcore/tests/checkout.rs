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
        symlink(git, bin.join("git")).unwrap();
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
            "{}\n{}{}{}",
            index.join("\n"),
            more(&["ls-files", "-t", "-v"]),
            more(&["diff-files", "--raw"]),
            more(&["ls-files", "--resolve-undo"])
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
    repo.write(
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
