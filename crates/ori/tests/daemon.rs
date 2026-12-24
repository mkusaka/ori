//! Talks to `git daemon` over a socket, both to ours and to the one of
//! upstream if it has been built, and compares what they do. The handling of
//! single requests is compared by `compat/diff/cases/servers`.

mod programs;

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::unix::fs::symlink;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        for side in ["ours", "theirs"] {
            programs::check_others(&self.0.join(side).join("another-git"));
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Daemon {
    child: Child,
    port: u16,
    log: PathBuf,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(start.elapsed() < Duration::from_secs(120), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

impl Daemon {
    fn start(program: &Path, exec_path: &Path, dir: &Path, args: &[&str]) -> Daemon {
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let log = dir.join("log");
        let others = dir.join("another-git");
        let path = format!("{}:{}:/usr/bin:/bin", exec_path.display(), programs::refuse_others(&others).display());
        let child = Command::new(program)
            .args(["--verbose", "--reuseaddr", "--listen=127.0.0.1", &format!("--port={port}")])
            .arg(format!("--base-path={}", dir.display()))
            .args(["--export-all", "--enable=upload-archive", "--pid-file=pid"])
            .args(args)
            .current_dir(dir)
            .env("GIT_EXEC_PATH", exec_path)
            // The daemon looks for "git" only here; the one of the system must not take its place.
            .env("PATH", path)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HOME", dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
        let daemon = Daemon { child, port, log };
        daemon.wait_for_log("Ready to rumble", 1);
        daemon
    }

    fn log(&self) -> String {
        String::from_utf8(std::fs::read(&self.log).unwrap()).unwrap()
    }

    fn wait_for_log(&self, what: &str, count: usize) {
        wait_for(what, || self.log().matches(what).count() >= count);
    }

    fn connect(&self) -> TcpStream {
        let s = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(120))).unwrap();
        s
    }

    /// The log without the numbers of processes and ports.
    fn stable_log(&self) -> Vec<String> {
        let dir = self.log.parent().unwrap().to_str().unwrap();
        let mut lines: Vec<String> = self
            .log()
            .replace(dir, "<dir>")
            .replace(&format!("127.0.0.1:{}", self.port), "<address>")
            .lines()
            .map(|l| {
                let l = l.split_once("] ").map_or(l, |(_, l)| l);
                if l.starts_with("Connection from ") {
                    l.rsplit_once(':').unwrap().0.to_string()
                } else if l.starts_with('[') {
                    l.split_once("] ").unwrap().1.to_string()
                } else {
                    l.to_string()
                }
            })
            .collect();
        // The processes write independently.
        lines.sort();
        lines
    }
}

fn packet(data: &str) -> Vec<u8> {
    format!("{:04x}{data}", data.len() + 4).into_bytes()
}

fn read_all(mut s: TcpStream) -> Vec<u8> {
    let mut out = Vec::new();
    // The other side may reset the connection.
    let _ = s.read_to_end(&mut out);
    out
}

fn request(daemon: &Daemon, path: &str) -> Vec<u8> {
    let mut s = daemon.connect();
    let mut msg = packet(&format!("git-upload-archive {path}\0host=127.0.0.1:{}\0", daemon.port));
    msg.extend(packet("argument --format=tar\n"));
    msg.extend(packet("argument 4b825dc642cb6eb9a060e54bf8d69288fbee4904\n"));
    msg.extend(b"0000");
    s.write_all(&msg).unwrap();
    s.shutdown(Shutdown::Write).unwrap();
    read_all(s)
}

fn session(program: &Path, root: &Path) -> (Vec<u8>, Vec<u8>, Vec<String>) {
    let repo = root.join("repo.git");
    for dir in ["objects", "refs"] {
        std::fs::create_dir_all(repo.join(dir)).unwrap();
    }
    std::fs::write(repo.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(repo.join("config"), "[uploadarchive]\n\tallowunreachable = true\n").unwrap();

    let mut daemon = Daemon::start(program, &root.join("bin"), root, &["--max-connections=2"]);
    assert_eq!(std::fs::read_to_string(root.join("pid")).unwrap(), format!("{}\n", daemon.child.id()));
    let good = request(&daemon, "/repo");
    daemon.wait_for_log("Disconnected", 1);
    let bad = request(&daemon, "/missing");
    daemon.wait_for_log("Disconnected", 2);

    // A third connection gets rid of the newer one of those from its address.
    let first = daemon.connect();
    daemon.wait_for_log("Connection from", 3);
    let second = daemon.connect();
    daemon.wait_for_log("Connection from", 4);
    assert_eq!(request(&daemon, "/repo"), good);
    assert_eq!(read_all(second), b"");
    daemon.wait_for_log("Disconnected", 4);
    first.set_nonblocking(true).unwrap();
    let err = (&first).read(&mut [0]).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock, "the older connection is still open");
    drop(first);
    daemon.wait_for_log("Disconnected", 5);

    let log = daemon.stable_log();
    // SAFETY: signals a child that has not been waited for.
    assert_eq!(unsafe { libc::kill(daemon.child.id() as i32, libc::SIGTERM) }, 0);
    assert_eq!(daemon.child.wait().unwrap().signal(), Some(libc::SIGTERM));
    (good, bad, log)
}

#[test]
fn serves_connections() {
    let root = std::env::temp_dir().join(format!("ori-daemon-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let root = TempDir(root.canonicalize().unwrap());
    for side in ["ours", "theirs"] {
        std::fs::create_dir_all(root.0.join(side).join("bin")).unwrap();
    }
    programs::install(Path::new(env!("CARGO_BIN_EXE_git")), &root.0.join("ours/bin"));
    let ours = session(Path::new(env!("CARGO_BIN_EXE_git-daemon")), &root.0.join("ours"));
    assert!(ours.0.starts_with(b"0008ACK\n0000"), "{}", ours.0.escape_ascii());
    assert_eq!(ours.1.escape_ascii().to_string(), "003aERR access denied or repository not exported: /missing");

    let candidates: Vec<PathBuf> = match std::env::var_os("ORI_WORK") {
        Some(work) => vec![Path::new(&work).join("upstream")],
        None => Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().map(|p| p.join(".work/upstream")).collect(),
    };
    let Some(upstream) = candidates.into_iter().find(|p| p.join("git-daemon").is_file()) else {
        assert!(std::env::var_os("ORI_WORK").is_none(), "ORI_WORK is set, but has no upstream build");
        eprintln!("SKIPPED: no upstream git build found; set ORI_WORK");
        return;
    };
    symlink(upstream.join("git"), root.0.join("theirs/bin/git")).unwrap();
    let theirs = session(&upstream.join("git-daemon"), &root.0.join("theirs"));
    assert_eq!(ours.0, theirs.0);
    assert_eq!(ours.1, theirs.1);
    assert_eq!(ours.2, theirs.2);
}
