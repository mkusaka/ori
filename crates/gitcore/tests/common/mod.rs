//! Repositories made by upstream git, which is a test observer only.
//!
//! Upstream is looked for in `$ORI_WORK/upstream`, and otherwise in
//! `.work/upstream` below any parent directory. The tests are skipped with a
//! message when it has not been built.
#![allow(dead_code)] // each test crate uses a part

#[path = "../../../ori/tests/programs/mod.rs"]
mod programs;

use gitcore::repository::{Repository, the_repository};
use gitcore::setup::setup_git_directory;
use std::ffi::OsString;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

fn upstream() -> Option<PathBuf> {
    let candidates: Vec<PathBuf> = match std::env::var_os("ORI_WORK") {
        Some(work) => vec![Path::new(&work).join("upstream")],
        None => Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().map(|p| p.join(".work/upstream")).collect(),
    };
    let found = candidates.into_iter().find(|p| p.join("git").is_file());
    if found.is_none() {
        assert!(std::env::var_os("ORI_WORK").is_none(), "ORI_WORK is set, but has no upstream build");
        eprintln!("SKIPPED: no upstream git build found; set ORI_WORK");
    }
    found
}

pub struct Repo {
    upstream: PathBuf,
    pub dir: PathBuf,
    /// Whether commands report what they run (`GIT_TRACE`).
    pub trace: bool,
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
        programs::check_others(&self.others());
    }
}

fn isolate(cmd: &mut Command) -> &mut Command {
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_") {
            cmd.env_remove(name);
        }
    }
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TEMPLATE_DIR", "")
        .env("GIT_COMMITTER_NAME", "C")
        .env("GIT_COMMITTER_EMAIL", "c@example.com")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("GIT_AUTHOR_NAME", "A")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
}

fn run(cmd: &mut Command, input: &[u8]) -> Output {
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let input = input.to_vec();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let out = child.wait_with_output().unwrap();
    writer.join().unwrap();
    out
}

impl Repo {
    /// An empty repository.
    pub fn new(format: &str) -> Option<Repo> {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let upstream = upstream()?;
        let nr = COUNT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("packs-test-{format}-{}-{nr}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let repo = Repo { upstream, dir, trace: false };
        repo.git(&["init", "-q", "-b", "main", "--object-format", format, "."]);
        for (name, value) in [("core.logAllRefUpdates", "false"), ("gc.auto", "0"), ("maintenance.auto", "false")] {
            repo.git(&["config", name, value]);
        }
        Some(repo)
    }

    /// Beside the repository, where it does not show up as untracked.
    fn others(&self) -> PathBuf {
        PathBuf::from(format!("{}-another-git", self.dir.display()))
    }

    /// Commands that are run must not be those of another version.
    fn path(&self) -> OsString {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let others = programs::refuse_others(&self.others()).to_owned();
        let dirs = [self.upstream.clone(), others].into_iter().chain(std::env::split_paths(&path));
        std::env::join_paths(dirs).unwrap()
    }

    pub fn try_git(&self, args: &[&str], input: &[u8]) -> Output {
        let mut cmd = Command::new(self.upstream.join("git"));
        cmd.arg(format!("--exec-path={}", self.upstream.display())).args(args).current_dir(&self.dir);
        isolate(&mut cmd);
        if self.trace {
            cmd.env("GIT_TRACE", "1");
        }
        run(&mut cmd, input)
    }

    pub fn git_in(&self, args: &[&str], input: &[u8]) -> Vec<u8> {
        let out = self.try_git(args, input);
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        out.stdout
    }

    pub fn git(&self, args: &[&str]) -> String {
        String::from_utf8(self.git_in(args, b"")).unwrap()
    }

    pub fn test_tool(&self, args: &[&str]) -> Output {
        self.test_tool_in(args, b"")
    }

    pub fn test_tool_in(&self, args: &[&str], input: &[u8]) -> Output {
        let mut cmd = Command::new(self.upstream.join("t/helper/test-tool"));
        cmd.args(args).current_dir(&self.dir).env("GIT_EXEC_PATH", &self.upstream).env("PATH", self.path());
        run(isolate(&mut cmd), input)
    }

    /// Runs the test `name` of this program in another process, with this
    /// repository as the current directory; `job` tells it what to do.
    pub fn worker(&self, name: &str, job: &str, input: &[u8]) -> Output {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args([name, "--exact", "--nocapture", "--test-threads=1"]).current_dir(&self.dir);
        isolate(&mut cmd).env("PACKS_TEST_JOB", job).env("GIT_EXEC_PATH", &self.upstream);
        cmd.env("PATH", self.path());
        if self.trace {
            cmd.env("GIT_TRACE", "1");
        }
        run(&mut cmd, input)
    }

    /// Adds `commits` commits to a branch: a text that changes a little each time,
    /// some that does not compress, and small files.
    pub fn import(&self, branch: &str, seed: u32, commits: u32) {
        let mut rng = Rng(seed);
        let mut lines: Vec<String> =
            (0..300).map(|i| format!("line {i} {:08x} {:08x}", rng.next(), rng.next())).collect();
        let mut stream = Vec::new();
        for n in 0..commits {
            for _ in 0..3 {
                let at = rng.next() as usize % lines.len();
                lines[at] = format!("changed in {n}: {:08x}", rng.next());
            }
            let who = format!("C <c@example.com> {} +0000", 1_700_000_000 + n * 60);
            write!(stream, "commit refs/heads/{branch}\ncommitter {who}\ndata 9\ncommit {:02}\n", n % 100).unwrap();
            let mut file = |name: &str, data: &[u8]| {
                write!(stream, "M 100644 inline {name}\ndata {}\n", data.len()).unwrap();
                stream.extend_from_slice(data);
                stream.push(b'\n');
            };
            file("dir/text", lines.join("\n").as_bytes());
            file(&format!("small/{}", n % 17), format!("{seed} {n}\n").as_bytes());
            if n % 40 == 0 {
                file("noise", &rng.bytes(200_000));
            }
        }
        self.git_in(&["fast-import", "--quiet", "--force"], &stream);
    }

    pub fn pack_dir(&self) -> PathBuf {
        self.dir.join(".git/objects/pack")
    }

    /// The files of the pack directory with an extension, sorted.
    pub fn packs(&self, ext: &str) -> Vec<PathBuf> {
        let mut paths: Vec<_> = std::fs::read_dir(self.pack_dir())
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == ext))
            .collect();
        paths.sort();
        paths
    }
}

pub struct Rng(pub u32);

impl Rng {
    pub fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        self.0 ^ (self.0 >> 15)
    }

    pub fn bytes(&mut self, n: usize) -> Vec<u8> {
        std::iter::repeat_with(|| (self.next() >> 8) as u8).take(n).collect()
    }
}

/// Overwrites a file that is not writable.
pub fn overwrite(path: &Path, data: &[u8]) {
    std::fs::remove_file(path).unwrap();
    std::fs::write(path, data).unwrap();
}

/// The job of a worker process, or `None` if this is not one.
pub fn job() -> Option<String> {
    std::env::var("PACKS_TEST_JOB").ok()
}

/// Opens the repository in the current directory.
pub fn open() -> &'static Repository {
    let repo = the_repository();
    repo.initialize();
    setup_git_directory(repo);
    repo
}

/// The lines a worker printed after the marker, without those of the test
/// harness.
pub fn worker_output(out: &Output) -> String {
    let text = String::from_utf8_lossy(&out.stdout);
    let lines = text
        .lines()
        .filter_map(|l| l.find("> ").filter(|&at| at == 0 || l.starts_with("test ")).map(|at| &l[at + 2..]));
    lines.map(|l| format!("{l}\n")).collect()
}
