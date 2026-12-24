//! Runs upstream git, which is a test observer only. Tests are skipped with a
//! message when it has not been built: it is looked for in
//! `$ORI_WORK/upstream`, and otherwise in `.work/upstream` below any parent
//! directory.

#![allow(dead_code)]

#[path = "../../../ori/tests/programs/mod.rs"]
pub mod programs;

use gitcore::repository::{Repository, the_repository};
use std::ffi::OsString;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn upstream() -> Option<PathBuf> {
    let candidates: Vec<PathBuf> = match std::env::var_os("ORI_WORK") {
        Some(work) => vec![Path::new(&work).join("upstream")],
        None => Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().map(|p| p.join(".work/upstream")).collect(),
    };
    let found = candidates.into_iter().find(|p| p.join("git").is_file());
    if found.is_none() {
        eprintln!("SKIPPED: no upstream git build found; set ORI_WORK");
    }
    found
}

/// A repository in a temporary directory.
pub struct Repo {
    upstream: PathBuf,
    pub dir: PathBuf,
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir("/");
        let _ = std::fs::remove_dir_all(&self.dir);
        programs::check_others(&self.others());
    }
}

impl Repo {
    pub fn new(name: &str, format: &str) -> Option<Repo> {
        let upstream = upstream()?;
        let dir = std::env::temp_dir().join(format!("{name}-{format}-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let repo = Repo { upstream, dir: dir.canonicalize().unwrap() };
        repo.git(&["init", "-q", "-b", "main", "--object-format", format, "."]);
        // Maintenance in the background would change the repository while it is copied.
        repo.git(&["config", "maintenance.auto", "false"]);
        Some(repo)
    }

    /// The repository in another directory, which will be removed as well.
    pub fn at(&self, dir: PathBuf) -> Repo {
        Repo { upstream: self.upstream.clone(), dir }
    }

    /// Beside the repository, where it does not show up as untracked.
    fn others(&self) -> PathBuf {
        PathBuf::from(format!("{}-another-git", self.dir.display()))
    }

    /// `$PATH` with upstream's programs.
    pub fn path(&self) -> OsString {
        let mut path = self.upstream.clone().into_os_string();
        path.push(":");
        path.push(programs::refuse_others(&self.others()));
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap_or_default());
        path
    }

    fn command(&self, program: &str) -> Command {
        let mut cmd = Command::new(self.upstream.join(program));
        // Also what ours runs is upstream's git.
        cmd.current_dir(&self.dir)
            .env("PATH", self.path())
            .env("GIT_EXEC_PATH", &self.upstream)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TEMPLATE_DIR", "")
            .envs([("GIT_AUTHOR_NAME", "A U Thor"), ("GIT_AUTHOR_EMAIL", "author@example.com")])
            .envs([("GIT_COMMITTER_NAME", "C O Mitter"), ("GIT_COMMITTER_EMAIL", "committer@example.com")])
            .envs([("GIT_AUTHOR_DATE", "1112911993 -0700"), ("GIT_COMMITTER_DATE", "1112911993 -0700")]);
        cmd
    }

    pub fn run(&self, program: &str, args: &[&str], env: &[(&str, &str)], input: &[u8]) -> Output {
        let mut cmd = self.command(program);
        cmd.args(args).envs(env.iter().copied());
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let input = input.to_vec();
        let writer = std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
        let out = child.wait_with_output().unwrap();
        writer.join().unwrap();
        out
    }

    /// Runs the `test_tool` example, in the same environment as upstream.
    pub fn ours(&self, args: &[&str], env: &[(&str, &str)], input: &[u8]) -> Output {
        // Below <target>/<profile>; how deep depends on the version of cargo.
        let exe = std::env::current_exe().unwrap();
        let tool = exe.ancestors().map(|p| p.join("examples/test_tool")).find(|p| p.is_file());
        self.run(tool.expect("cargo builds the examples along with the tests").to_str().unwrap(), args, env, input)
    }

    /// Both commands must have the same output and exit code.
    pub fn compare(&self, ours: &[&str], theirs: &[&str], env: &[(&str, &str)]) -> String {
        self.compare_with(ours, theirs, env, b"")
    }

    pub fn compare_with(&self, ours: &[&str], theirs: &[&str], env: &[(&str, &str)], input: &[u8]) -> String {
        let (a, b) = (self.ours(ours, env, input), self.run("git", theirs, env, input));
        let text = |out: &Output| {
            let (out, err) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            format!("{out}--\n{err}")
        };
        let (a, b) = (format!("{:?}\n{}", a.status.code(), text(&a)), format!("{:?}\n{}", b.status.code(), text(&b)));
        assert_eq!(a, b, "{ours:?} vs {theirs:?} for {:?}", String::from_utf8_lossy(input));
        a
    }

    /// The output of a git command that must succeed.
    pub fn git_with(&self, args: &[&str], env: &[(&str, &str)], input: &[u8]) -> Vec<u8> {
        let out = self.run("git", args, env, input);
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        out.stdout
    }

    pub fn git(&self, args: &[&str]) -> Vec<u8> {
        self.git_with(args, &[], b"")
    }

    /// The output without the final newline.
    pub fn text(&self, args: &[&str]) -> String {
        String::from_utf8(self.git(args)).unwrap().trim_end().to_owned()
    }

    pub fn write(&self, path: &str, data: impl AsRef<[u8]>) {
        let path = self.dir.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, data).unwrap();
    }

    /// Commits everything at the given time.
    pub fn commit(&self, message: &str, author_date: u32, date: u32) -> String {
        self.git(&["add", "-A"]);
        let (author_date, date) = (format!("{author_date} +0100"), format!("{date} -0230"));
        let env = [("GIT_AUTHOR_DATE", author_date.as_str()), ("GIT_COMMITTER_DATE", date.as_str())];
        self.git_with(&["commit", "-q", "--allow-empty", "-m", message], &env, b"");
        self.text(&["rev-parse", "HEAD"])
    }

    /// Enters the repository, which only one test per process can do.
    pub fn open(&self) -> &'static Repository {
        std::env::set_current_dir(&self.dir).unwrap();
        gitcore::wrapper::setenv("GIT_CONFIG_NOSYSTEM", b"1");
        gitcore::wrapper::setenv("GIT_CONFIG_GLOBAL", b"/dev/null");
        let repo = the_repository();
        repo.initialize();
        gitcore::setup::setup_git_directory(repo);
        repo
    }
}
