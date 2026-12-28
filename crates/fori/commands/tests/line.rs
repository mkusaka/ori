#![forbid(unsafe_code)]
//! Re-exec this test binary as the driver so environment and signals stay local to each command.
#[path = "line/interruption.rs"]
mod interruption;
use std::{
    env, fs,
    path::PathBuf,
    process::{Command, Output},
};

type Test<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn main() -> Test {
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--driver")) {
        let args = env::args_os().skip(2).collect::<Vec<_>>();
        std::process::exit(fori_commands::run(&args) as i32);
    }
    for hash in ["sha1", "sha256"] {
        let repo = Fixture::new(hash)?;
        repo.read_commands()?;
        println!("{hash}: rev-parse, status, cached diff match upstream");
        repo.add_cases()?;
        println!("{hash}: foreign lock, filter visibility, concurrent refresh and racy index passed");
        repo.hooks()?;
        println!("{hash}: staged and -a pre-commit replacement and prepared veto passed");
        repo.changed_file()?;
        repo.kill()?;
        println!("{hash}: file replacement and SIGKILL recovery passed");
        if hash == "sha1" {
            repo.packed_abbreviation()?;
            println!("{hash}: packed object count controls staged abbreviation");
        }
    }
    Ok(())
}

struct Fixture {
    dir: PathBuf,
    git: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Fixture {
    fn new(hash: &str) -> Test<Self> {
        let git = env::var_os("FORI_GIT").map(PathBuf::from).unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git")
        });
        let git = git.canonicalize().map_err(|_| "set FORI_GIT to a built upstream git")?;
        let dir = env::temp_dir().join(format!("fori-line-{hash}-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let repo = Self { dir, git };
        repo.setup(&["init", "-q", "-b", "main", &format!("--object-format={hash}"), "--ref-format=files"])?;
        repo.write("a", b"one\n")?;
        repo.setup(&["add", "a"])?;
        repo.setup(&["commit", "-qm", "first"])?;
        Ok(repo)
    }

    fn command(&self, driver: bool) -> Test<Command> {
        let mut cmd = if driver {
            let mut cmd = Command::new(env::current_exe()?);
            cmd.arg("--driver");
            cmd
        } else {
            Command::new(&self.git)
        };
        cmd.current_dir(&self.dir)
            .env_clear()
            .env("HOME", &self.dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .env("TZ", "UTC")
            .env("FORI_GIT", &self.git);
        for role in ["AUTHOR", "COMMITTER"] {
            cmd.env(format!("GIT_{role}_NAME"), "Test")
                .env(format!("GIT_{role}_EMAIL"), "test@example.org")
                .env(format!("GIT_{role}_DATE"), "1700000000 +0000");
        }
        Ok(cmd)
    }

    fn setup(&self, args: &[&str]) -> Test<Output> {
        let out = self.command(false)?.args(args).output()?;
        assert!(out.status.success(), "{args:?}: {out:?}");
        Ok(out)
    }

    fn compare(&self, args: &[&str]) -> Test {
        let expected = self.command(false)?.args(args).output()?;
        let actual = self.command(true)?.args(args).output()?;
        assert_eq!(actual.status, expected.status, "{args:?} {actual:?}");
        assert_eq!(actual.stdout, expected.stdout, "{args:?}");
        Ok(())
    }

    fn write(&self, name: &str, bytes: &[u8]) -> Test {
        fs::write(self.dir.join(name), bytes)?;
        Ok(())
    }

    fn driver(&self, args: &[&str]) -> Test<Output> {
        let out = self.command(true)?.args(args).output()?;
        assert!(out.status.success(), "{args:?}: {out:?}");
        Ok(out)
    }

    fn add_cases(&self) -> Test {
        self.write(".git/index.lock", b"foreign")?;
        self.compare(&["add", "--", "a"])?;
        assert_eq!(fs::read(self.dir.join(".git/index.lock"))?, b"foreign");
        fs::remove_file(self.dir.join(".git/index.lock"))?;
        self.write(".gitattributes", b"a filter=test\n")?;
        self.setup(&["config", "filter.test.required", "true"])?;
        self.setup(&[
            "config",
            "filter.test.clean",
            "test -f .git/index.lock && echo yes >>.git/observed && tr a-z A-Z",
        ])?;
        self.write("a", b"changed\n")?;
        self.driver(&["add", "--", "a"])?;
        assert_eq!(fs::read(self.dir.join(".git/observed"))?, b"yes\n");
        assert_eq!(self.setup(&["show", ":a"])?.stdout, b"CHANGED\n");
        self.setup(&[
            "config",
            "filter.test.clean",
            r#"test ! -f .git/index.lock && echo extra >extra && "$FORI_GIT" add b extra && tr a-z A-Z"#,
        ])?;
        self.write("b", b"new")?;
        self.write("a", b"CHANGED\n")?;
        let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        fs::File::open(self.dir.join("a"))?.set_modified(old)?;
        let status = self.driver(&["status", "--porcelain=v2", "-z"])?;
        assert!(status.stdout.split(|b| *b == 0).any(|line| line == b"? extra"), "{status:?}");
        assert_eq!(self.setup(&["show", ":extra"])?.stdout, b"extra\n");
        assert_eq!(self.setup(&["show", ":b"])?.stdout, b"new");
        fs::remove_file(self.dir.join(".gitattributes"))?;
        self.setup(&["config", "core.trustctime", "false"])?;
        self.setup(&["add", "a"])?;
        self.write("a", b"another\n")?;
        for file in ["a", ".git/index"] {
            fs::File::open(self.dir.join(file))?.set_modified(old)?;
        }
        self.write("b", b"changed b")?;
        self.driver(&["add", "--", "b"])?;
        assert_eq!(self.setup(&["diff", "--name-only"])?.stdout, b"a\n");
        self.setup(&["fsck", "--full"])?;
        Ok(())
    }

    fn packed_abbreviation(&self) -> Test {
        use std::{io::Write, process::Stdio};
        // The first automatic width transition needs 2^14 packed objects, not a large worktree.
        let mut stream = Vec::new();
        for n in 0..16384u32 {
            stream.extend_from_slice(b"blob\ndata 4\n");
            stream.extend_from_slice(&n.to_be_bytes());
            stream.push(b'\n');
        }
        let mut child = self
            .command(false)?
            .args(["-c", "core.compression=0", "fast-import", "--quiet"])
            .stdin(Stdio::piped())
            .spawn()?;
        child.stdin.take().ok_or("fast-import stdin")?.write_all(&stream)?;
        assert!(child.wait()?.success());
        self.write("bench-input", b"xxxxxxxxxx")?;
        self.setup(&["add", "bench-input"])?;
        self.compare(&["diff", "--cached", "--raw", "-z"])?;
        self.compare(&["rev-parse", "--short", "HEAD"])?;
        Ok(())
    }

    fn read_commands(&self) -> Test {
        self.setup(&["tag", "main"])?;
        for spec in ["HEAD", "HEAD:a", "HEAD:a/", "HEAD@{0}", "HEAD~0", "HEAD^"] {
            self.compare(&["rev-parse", "--verify", spec])?;
        }
        self.compare(&["rev-parse", "--abbrev-ref", "HEAD"])?;
        self.compare(&["rev-parse", "--short", "HEAD"])?;
        self.compare(&["rev-parse", "--git-dir", "--show-toplevel", "--is-inside-work-tree"])?;
        self.write("a", b"two\n")?;
        self.write("odd\nname", b"untracked")?;
        self.write(".git/index.lock", b"not ours")?;
        for version in ["--porcelain=v2", "--porcelain"] {
            self.compare(&["status", version, "--branch", "-z"])?;
        }
        assert_eq!(fs::read(self.dir.join(".git/index.lock"))?, b"not ours");
        fs::remove_file(self.dir.join(".git/index.lock"))?;
        self.setup(&["add", "a"])?;
        for format in ["--no-abbrev", "--name-only", "--name-status", "--quiet", "--exit-code"] {
            self.compare(&["diff", "--cached", "--raw", "-z", format])?;
        }
        self.compare(&["--no-optional-locks", "status", "--porcelain=v2", "--untracked-files=no"])?;
        Ok(())
    }
}
