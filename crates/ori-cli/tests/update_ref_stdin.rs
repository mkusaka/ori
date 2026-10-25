mod support;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

static NEXT: AtomicUsize = AtomicUsize::new(0);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(3);

#[test]
fn update_ref_stdin_2000_refs_is_fast_and_matches_git() {
    let repo = TestRepo::new();
    let git = support::reference_git();
    run_git(
        &git,
        &repo.path,
        &["config", "core.logAllRefUpdates", "false"],
    );
    let input = (0..2000)
        .map(|index| format!("create refs/heads/b/{index} {}\n", repo.oid))
        .collect::<String>();
    let home = repo.path.join("home");
    fs::create_dir_all(&home).expect("create isolated home");

    let started = Instant::now();
    let mut child = Command::new(env!("CARGO_BIN_EXE_ori"))
        .args(["update-ref", "--stdin"])
        .current_dir(&repo.path)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TEST_FSYNC", "0")
        .env("HOME", &home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn large update-ref transaction");
    child
        .stdin
        .take()
        .expect("child stdin is open")
        .write_all(input.as_bytes())
        .expect("send 2000 ref updates");
    let output = child
        .wait_with_output()
        .expect("wait for large transaction");
    let elapsed = started.elapsed();
    assert!(
        output.status.success(),
        "large update-ref failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        elapsed < Duration::from_secs(10),
        "creating 2000 refs took {elapsed:?}, expected under 10 seconds in a debug build"
    );

    let twin = support::Twin::new();
    twin.fixture("", &["init", "-q", "-b", "main", "repo"]);
    twin.fixture("repo", &["commit", "--allow-empty", "-q", "-m", "base"]);
    let oid = twin.both("repo", &["rev-parse", "HEAD"]);
    twin.fixture("repo", &["config", "core.logAllRefUpdates", "false"]);
    let twin_input = (0..2000)
        .map(|index| format!("create refs/heads/b/{index} {}\n", oid.stdout.trim()))
        .collect::<String>();
    twin.both_stdin("repo", &["update-ref", "--stdin"], twin_input.as_bytes());
    twin.assert_same_state("repo");
}

#[test]
fn prepared_transaction_flushes_replies_and_blocks_a_second_writer() {
    let repo = TestRepo::new();
    let mut child = Command::new(env!("CARGO_BIN_EXE_ori"))
        .args(["update-ref", "--stdin"])
        .current_dir(&repo.path)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ori update-ref --stdin");
    let stdout = child.stdout.take().unwrap();
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if sender.send(line).is_err() {
                break;
            }
        }
    });

    send(&mut child, b"start\n");
    expect_reply(&mut child, &receiver, "start: ok");
    send(
        &mut child,
        format!("create refs/heads/locked {}\n", repo.oid).as_bytes(),
    );
    send(&mut child, b"prepare\n");
    expect_reply(&mut child, &receiver, "prepare: ok");

    let competing = Command::new(env!("CARGO_BIN_EXE_ori"))
        .args(["update-ref", "refs/heads/locked", &repo.oid])
        .current_dir(&repo.path)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("run competing ref update");
    if competing.status.success() {
        let _ = child.kill();
        let _ = child.wait();
        panic!("a prepared transaction must keep the ref locked until commit");
    }
    let stderr = String::from_utf8_lossy(&competing.stderr);
    assert!(
        stderr.contains("fatal: update_ref failed for ref 'refs/heads/locked': cannot lock ref 'refs/heads/locked':"),
        "unexpected competing-writer error: {stderr}"
    );

    send(&mut child, b"commit\n");
    expect_reply(&mut child, &receiver, "commit: ok");
    drop(child.stdin.take());
    let status = child.wait().expect("wait for update-ref");
    assert!(status.success(), "update-ref exited with {status}");
}

#[test]
fn prepared_transaction_releases_locks_when_stdin_closes() {
    let repo = TestRepo::new();
    let mut child = Command::new(env!("CARGO_BIN_EXE_ori"))
        .args(["update-ref", "--stdin"])
        .current_dir(&repo.path)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ori update-ref --stdin");
    let stdout = child.stdout.take().unwrap();
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if sender.send(line).is_err() {
                break;
            }
        }
    });

    send(&mut child, b"start\n");
    expect_reply(&mut child, &receiver, "start: ok");
    send(
        &mut child,
        format!("create refs/heads/eof {}\n", repo.oid).as_bytes(),
    );
    send(&mut child, b"prepare\n");
    expect_reply(&mut child, &receiver, "prepare: ok");
    drop(child.stdin.take());
    let status = child.wait().expect("wait for EOF-aborted transaction");
    assert!(status.success(), "update-ref exited with {status}");

    let writer = Command::new(env!("CARGO_BIN_EXE_ori"))
        .args(["update-ref", "refs/heads/eof", &repo.oid])
        .current_dir(&repo.path)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("write ref after EOF abort");
    assert!(
        writer.status.success(),
        "EOF must remove prepared lockfiles: {}",
        String::from_utf8_lossy(&writer.stderr)
    );
}

fn send(child: &mut Child, bytes: &[u8]) {
    let stdin = child.stdin.as_mut().expect("child stdin is open");
    stdin.write_all(bytes).expect("write stdin command");
    stdin.flush().expect("flush stdin command");
}

fn expect_reply(child: &mut Child, receiver: &Receiver<std::io::Result<String>>, want: &str) {
    match receiver.recv_timeout(RESPONSE_TIMEOUT) {
        Ok(Ok(got)) if got == want => (),
        other => {
            let _ = child.kill();
            let _ = child.wait();
            panic!("expected {want:?} within {RESPONSE_TIMEOUT:?}, got {other:?}");
        }
    }
}

struct TestRepo {
    path: PathBuf,
    oid: String,
}

impl TestRepo {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "ori-update-ref-stdin-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create test repository");
        let git = support::reference_git();
        run_git(&git, &path, &["init", "-q"]);
        fs::write(path.join("file"), b"initial\n").expect("write test file");
        run_git(&git, &path, &["add", "file"]);
        let commit = Command::new(&git)
            .args(["commit", "-q", "-m", "initial"])
            .current_dir(&path)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "A U Thor")
            .env("GIT_AUTHOR_EMAIL", "author@example.com")
            .env("GIT_COMMITTER_NAME", "C O Mitter")
            .env("GIT_COMMITTER_EMAIL", "committer@example.com")
            .output()
            .expect("create initial commit");
        assert!(
            commit.status.success(),
            "reference git commit failed: {}",
            String::from_utf8_lossy(&commit.stderr)
        );
        let output = Command::new(git)
            .args(["rev-parse", "HEAD"])
            .current_dir(&path)
            .output()
            .expect("read initial commit id");
        assert!(output.status.success());
        let oid = String::from_utf8(output.stdout)
            .expect("ASCII object id")
            .trim()
            .to_owned();
        Self { path, oid }
    }
}

impl Drop for TestRepo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn run_git(git: &std::path::Path, cwd: &std::path::Path, args: &[&str]) {
    let output = Command::new(git)
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("run reference git");
    assert!(
        output.status.success(),
        "reference git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
