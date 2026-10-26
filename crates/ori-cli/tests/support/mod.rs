//! Differential harness: run one scenario against the pinned reference Git and
//! against ori in sibling sandboxes, then require identical observable results.
//!
//! The reference binary is `$ORI_REFERENCE_GIT`, else
//! `<workspace>/.build/git-install/bin/git` (see README). Setup steps marked
//! `fixture` always use the reference binary on both sides; only `both` steps
//! exercise ori. The only normalization is the sandbox root path.
#![allow(dead_code)]

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);

pub fn reference_git() -> PathBuf {
    let path = std::env::var_os("ORI_REFERENCE_GIT")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.build/git-install/bin/git")
        });
    assert!(
        path.exists(),
        "reference Git not found at {}; build it per README or set ORI_REFERENCE_GIT",
        path.display()
    );
    path
}

#[derive(Debug, PartialEq, Eq)]
pub struct Outcome {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

pub struct Side {
    root: PathBuf,
    bin: PathBuf,
}

impl Side {
    fn new(root: PathBuf, git: &Path) -> Self {
        let bin = root.join("bin");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(root.join("home")).unwrap();
        fs::create_dir_all(root.join("work")).unwrap();
        symlink(git, bin.join("git")).unwrap();
        Side { root, bin }
    }

    pub fn work(&self) -> PathBuf {
        self.root.join("work")
    }

    fn command(&self, git: &Path, cwd: &str, args: &[&str], extra_env: &[(&str, &str)]) -> Command {
        let mut cmd = Command::new(git);
        cmd.args(args)
            .current_dir(self.work().join(cwd))
            .env_clear();
        let path = format!("{}:/usr/bin:/bin", self.bin.display());
        for (k, v) in [
            ("PATH", path.as_str()),
            ("HOME", &self.root.join("home").to_string_lossy()),
            ("LC_ALL", "C"),
            ("TZ", "UTC"),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_ATTR_NOSYSTEM", "1"),
            ("GIT_AUTHOR_NAME", "A U Thor"),
            ("GIT_AUTHOR_EMAIL", "author@example.com"),
            ("GIT_AUTHOR_DATE", "1112911993 -0700"),
            ("GIT_COMMITTER_NAME", "C O Mitter"),
            ("GIT_COMMITTER_EMAIL", "committer@example.com"),
            ("GIT_COMMITTER_DATE", "1112911993 -0700"),
            ("GIT_CEILING_DIRECTORIES", &self.root.to_string_lossy()),
            ("GIT_PAGER", "cat"),
            ("EDITOR", ":"),
        ] {
            cmd.env(k, v);
        }
        cmd.envs(extra_env.iter().copied());
        cmd
    }

    fn run(&self, git: &Path, cwd: &str, args: &[&str], stdin: &[u8]) -> Outcome {
        self.run_env(git, cwd, args, stdin, &[])
    }

    fn run_env(
        &self,
        git: &Path,
        cwd: &str,
        args: &[&str],
        stdin: &[u8],
        extra_env: &[(&str, &str)],
    ) -> Outcome {
        let mut child = self
            .command(git, cwd, args, extra_env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("spawn {}: {e}", git.display()));
        std::io::Write::write_all(child.stdin.as_mut().unwrap(), stdin).ok();
        let out = child.wait_with_output().unwrap();
        let root = self.root.to_string_lossy().into_owned();
        let clean = |b: &[u8]| String::from_utf8_lossy(b).replace(&root, "<ROOT>");
        Outcome {
            code: out.status.code(),
            stdout: clean(&out.stdout),
            stderr: clean(&out.stderr),
        }
    }
}

pub struct Twin {
    dir: PathBuf,
    reference: PathBuf,
    ori: PathBuf,
    git: Side,
    candidate: Side,
}

impl Default for Twin {
    fn default() -> Self {
        Self::new()
    }
}

impl Twin {
    pub fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "ori-twin-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        let reference = reference_git();
        let ori = PathBuf::from(env!("CARGO_BIN_EXE_ori"));
        // Both sides live at paths of equal shape so normalized output matches.
        let git = Side::new(dir.join("a"), &reference);
        let candidate = Side::new(dir.join("b"), &ori);
        Twin {
            dir,
            reference,
            ori,
            git,
            candidate,
        }
    }

    /// Runs `args` with the reference Git on both sides (fixture setup).
    pub fn fixture(&self, cwd: &str, args: &[&str]) -> &Self {
        for side in [&self.git, &self.candidate] {
            let out = side.run(&self.reference, cwd, args, b"");
            assert_eq!(out.code, Some(0), "fixture git {args:?} failed: {out:?}");
        }
        self
    }

    /// Writes a file on both sides, creating parent directories.
    pub fn write(&self, path: &str, contents: impl AsRef<[u8]>) -> &Self {
        for side in [&self.git, &self.candidate] {
            let p = side.work().join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, contents.as_ref()).unwrap();
        }
        self
    }

    pub fn symlink(&self, target: &str, path: &str) -> &Self {
        for side in [&self.git, &self.candidate] {
            let link = side.work().join(path);
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            symlink(target, link).unwrap();
        }
        self
    }

    pub fn chmod(&self, path: &str, mode: u32) -> &Self {
        for side in [&self.git, &self.candidate] {
            fs::set_permissions(side.work().join(path), fs::Permissions::from_mode(mode)).unwrap();
        }
        self
    }

    pub fn mkdir(&self, path: &str) -> &Self {
        for side in [&self.git, &self.candidate] {
            fs::create_dir_all(side.work().join(path)).unwrap();
        }
        self
    }

    /// Runs `args` with only the reference Git, leaving ori's side untouched.
    pub fn reference(&self, cwd: &str, args: &[&str]) -> Outcome {
        self.git.run(&self.reference, cwd, args, b"")
    }

    /// Runs `args` with only ori, leaving the reference side untouched.
    pub fn candidate(&self, cwd: &str, args: &[&str]) -> Outcome {
        self.candidate.run(&self.ori, cwd, args, b"")
    }

    /// Runs `args` with Git on one side and ori on the other and asserts the
    /// exit code, stdout and stderr are identical. Returns the reference outcome.
    pub fn both(&self, cwd: &str, args: &[&str]) -> Outcome {
        self.both_stdin(cwd, args, b"")
    }

    pub fn both_stdin(&self, cwd: &str, args: &[&str], stdin: &[u8]) -> Outcome {
        self.both_stdin_env(cwd, args, stdin, &[])
    }

    pub fn both_with_env(&self, cwd: &str, args: &[&str], env: &[(&str, &str)]) -> Outcome {
        self.both_stdin_env(cwd, args, b"", env)
    }

    fn both_stdin_env(
        &self,
        cwd: &str,
        args: &[&str],
        stdin: &[u8],
        env: &[(&str, &str)],
    ) -> Outcome {
        let want = self.git.run_env(&self.reference, cwd, args, stdin, env);
        let got = self.candidate.run_env(&self.ori, cwd, args, stdin, env);
        assert_eq!(got, want, "ori differs from git for {args:?} in {cwd:?}");
        want
    }

    /// Asserts the repository at `repo` (relative to the work dir) has the same
    /// refs, index entries, objects and work tree on both sides, as observed by
    /// the reference Git with read-only plumbing.
    pub fn assert_same_state(&self, repo: &str) {
        assert_eq!(
            self.state(&self.candidate, repo),
            self.state(&self.git, repo),
            "repository state differs in {repo:?}"
        );
    }

    fn state(&self, side: &Side, repo: &str) -> String {
        let mut out = String::new();
        let git_dir = side.run(&self.reference, repo, &["rev-parse", "--git-dir"], b"");
        out += &format!("git-dir: {git_dir:?}\n");
        for args in [
            &["symbolic-ref", "-q", "HEAD"][..],
            &["for-each-ref", "--format=%(refname) %(objectname)"],
            &["config", "--local", "--list"],
            &["ls-files", "--stage", "--debug"],
            &["cat-file", "--batch-all-objects", "--batch"],
        ] {
            let mut o = side.run(&self.reference, repo, args, b"");
            if args[0] == "ls-files" {
                o.stdout = strip_stat(&o.stdout);
            }
            out += &format!("$ git {}\n{o:?}\n", args.join(" "));
        }
        let mut files = Vec::new();
        walk(&side.work().join(repo), Path::new(""), &mut files);
        let dir = side.work().join(repo).join(git_dir.stdout.trim());
        let mut meta = Vec::new();
        walk_names(&dir, Path::new(""), &mut meta);
        meta.sort();
        out += &format!("git-dir files:\n{}\n", meta.join("\n"));
        files.sort();
        out + &files.join("\n")
    }
}

impl Drop for Twin {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            restore_permissions(&self.dir);
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

fn strip_stat(debug: &str) -> String {
    debug
        .lines()
        .filter(|l| !l.starts_with("  ctime:") && !l.starts_with("  mtime:"))
        .filter(|l| !l.starts_with("  dev:") && !l.starts_with("  uid:"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn walk(base: &Path, rel: &Path, out: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(base.join(rel)) else {
        return;
    };
    for entry in entries.flatten() {
        let name = rel.join(entry.file_name());
        if name == Path::new(".git") {
            continue;
        }
        let meta = fs::symlink_metadata(base.join(&name)).unwrap();
        if meta.is_dir() {
            walk(base, &name, out);
        } else if meta.file_type().is_symlink() {
            let target = fs::read_link(base.join(&name)).unwrap();
            out.push(format!("{} -> {}", name.display(), target.display()));
        } else {
            let bytes = fs::read(base.join(&name)).unwrap();
            let exec = meta.permissions().mode() & 0o111 != 0;
            out.push(format!(
                "{} {exec} {:?}",
                name.display(),
                String::from_utf8_lossy(&bytes)
            ));
        }
    }
}

/// Lists git-dir paths, skipping object files and the index (compared logically).
fn walk_names(base: &Path, rel: &Path, out: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(base.join(rel)) else {
        return;
    };
    for entry in entries.flatten() {
        let name = rel.join(entry.file_name());
        let s = name.to_string_lossy();
        if s == "index" || (s.starts_with("objects/") && s.len() == 10) {
            continue;
        }
        if entry.file_type().unwrap().is_dir() {
            walk_names(base, &name, out);
        } else {
            out.push(s.into_owned());
        }
    }
}

/// Tests may chmod directories unreadable; make the sandbox removable again.
fn restore_permissions(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o755));
            restore_permissions(&path);
        }
    }
}
