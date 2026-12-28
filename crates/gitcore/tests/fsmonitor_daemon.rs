//! The daemon that watches the file system, compared with upstream's. Both listen
//! on the same socket, so that every client can talk to either of them.
#![cfg(any(target_os = "macos", target_os = "linux"))]

mod upstream;

use std::collections::BTreeSet;
use std::fs;
#[cfg(target_os = "macos")]
use std::os::unix::fs::PermissionsExt;
use std::os::unix::fs::symlink;
use std::process::Output;
use std::time::{Duration, Instant};
use upstream::Repo;

/// Our `git`, which is built along with the tests.
fn our_git() -> String {
    let exe = std::env::current_exe().unwrap();
    let git = exe.ancestors().skip(1).map(|p| p.join("git")).find(|p| p.is_file());
    git.expect("cargo builds the command along with the tests").to_str().unwrap().to_owned()
}

fn show(output: &Output) -> String {
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    format!("{:?}\n{}{}", output.status.code(), text(&output.stdout), text(&output.stderr))
}

/// A repository and the implementation that watches it.
struct Watched {
    repo: Repo,
    /// The program, and the directory where it finds itself.
    git: (String, String),
}

impl Watched {
    fn new(name: &str, ours: bool, separate_git_dir: bool) -> Option<Watched> {
        let repo = Repo::new(name, "sha1")?;
        let bin = repo.dir.join("bin");
        fs::create_dir(&bin).unwrap();
        upstream::programs::install(our_git().as_ref(), &bin);
        let bin = bin.to_str().unwrap().to_owned();
        if separate_git_dir {
            repo.git(&["init", "-q", "--separate-git-dir=real.git", "work"]);
        } else {
            repo.git(&["init", "-q", "work"]);
        }
        let git = if ours {
            (our_git(), bin)
        } else {
            let exec_path = repo.text(&["--exec-path"]);
            ("git".to_owned(), exec_path)
        };
        Some(Watched { repo, git })
    }

    fn daemon(&self, args: &[&str]) -> String {
        let args = [&["-C", "work", "fsmonitor--daemon"], args].concat();
        let trace = self.repo.dir.join("trace");
        let env = [
            ("GIT_EXEC_PATH", self.git.1.as_str()),
            ("GIT_TEST_FSMONITOR_TOKEN", "true"),
            ("GIT_TRACE_FSMONITOR", trace.to_str().unwrap()),
        ];
        show(&self.repo.run(&self.git.0, &args, &env, b"")).replace(self.repo.dir.to_str().unwrap(), "<dir>")
    }

    /// Whether the system told the daemon that it lost events, which happens on a
    /// busy machine. The daemon has to forget its history then.
    fn lost_events(&self) -> bool {
        let trace = fs::read(self.repo.dir.join("trace")).unwrap_or_default();
        let trace = String::from_utf8_lossy(&trace);
        ["MustScanSubDirs", "UserDropped", "KernelDropped", "IN_Q_OVERFLOW"].iter().any(|flag| trace.contains(flag))
    }

    /// What the daemon answers to both clients: the token and the paths.
    fn query(&self, token: &str) -> (String, BTreeSet<String>) {
        let args = ["-C", "work", "fsmonitor-client", "query", "--token", token];
        let parse = |out: Output| {
            assert!(out.status.success(), "{}", show(&out));
            let text = String::from_utf8(out.stdout).unwrap();
            let mut fields = text.split_terminator('\0').map(str::to_owned);
            (fields.next().unwrap(), fields.collect::<BTreeSet<_>>())
        };
        let theirs = parse(self.repo.run("t/helper/test-tool", &args, &[], b""));
        let ours = parse(self.repo.ours(&args, &[], b""));
        // The daemon may have lost events between the two.
        let trace = || fs::read_to_string(self.repo.dir.join("trace")).unwrap_or_default();
        assert!(theirs == ours || self.lost_events(), "{}: {token}: {theirs:?} and {ours:?}\n{}", self.git.0, trace());
        ours
    }
}

impl Drop for Watched {
    fn drop(&mut self) {
        if self.repo.dir.join("work/.git").exists() {
            self.daemon(&["stop"]);
        }
    }
}

/// The paths that do not depend on the speed of the daemon. On Linux it watches a new directory only
/// after the event about it, and what is in there by then is found by a scan, which reports files only.
fn certain(paths: &BTreeSet<String>) -> BTreeSet<&String> {
    let inner = |path: &str| paths.iter().any(|p| p.strip_prefix(path).is_some_and(|rest| rest.starts_with('/')));
    paths.iter().filter(|p| !cfg!(target_os = "linux") || !p.contains('/') || !inner(p)).collect()
}

/// Everything that is done to the work tree, and what the daemon says about it;
/// nothing if the system lost events.
fn scenario(w: &Watched) -> Option<Vec<String>> {
    let mut log = Vec::new();
    let work = w.repo.dir.join("work");
    for i in 0..3 {
        w.repo.write(&format!("work/dir{i}/file"), "x");
    }
    log.push(w.daemon(&["status"]));
    log.push(w.daemon(&["stop"]));
    log.push(w.daemon(&["start"]));
    log.push(w.daemon(&["start"]));
    log.push(w.daemon(&["run"]));
    log.push(w.daemon(&["status"]));

    // Tokens without a history, which get a trivial answer.
    for token in ["0", "garbage", "builtin:", "builtin:other:0", "builtin:test_00000001", "builtin:test_00000001:x"] {
        let (current, paths) = w.query(token);
        log.push(format!("{token}: {current} {paths:?}"));
    }

    let mut token = w.query("0").0;
    let steps: &[(&str, &dyn Fn())] = &[
        ("nothing", &|| ()),
        ("create", &|| w.repo.write("work/new", "x")),
        ("modify", &|| w.repo.write("work/dir0/file", "changed")),
        ("nested", &|| w.repo.write("work/a/b/c/file", "x")),
        ("into a new directory", &|| w.repo.write("work/a/b/c/other", "x")),
        ("rename", &|| fs::rename(work.join("new"), work.join("renamed")).unwrap()),
        ("rename a directory", &|| fs::rename(work.join("dir1"), work.join("a/moved")).unwrap()),
        ("in a renamed directory", &|| w.repo.write("work/a/moved/file", "changed")),
        ("symlink", &|| symlink("renamed", work.join("link")).unwrap()),
        ("delete", &|| fs::remove_file(work.join("renamed")).unwrap()),
        ("delete a directory", &|| fs::remove_dir_all(work.join("dir2")).unwrap()),
        #[cfg(target_os = "macos")]
        ("the top directory", &|| fs::set_permissions(&work, fs::Permissions::from_mode(0o700)).unwrap()),
        ("names like .git", &|| w.repo.write("work/.gitignore", "x")),
        ("in .git", &|| w.repo.write("work/.git-not/x", "x")),
        ("composed", &|| w.repo.write("work/\u{e9}", "x")),
        ("decomposed", &|| w.repo.write("work/a\u{308}", "x")),
        ("many", &|| (0..1500).for_each(|i| w.repo.write(&format!("work/many/{i}-{}", "n".repeat(60)), ""))),
    ];
    let start = token.clone();
    let mut all = BTreeSet::new();
    for (what, step) in steps {
        step();
        let (next, paths) = w.query(&token);
        token = next;
        all.extend(paths.iter().cloned());
        log.push(format!("{what}: {:?}", certain(&paths)));
    }
    // From the start at once.
    let at_once = w.query(&start).1;
    if w.lost_events() {
        return None;
    }
    assert_eq!(at_once, all);

    let args = ["-C", "work", "fsmonitor-client", "flush"];
    for out in [w.repo.run("t/helper/test-tool", &args, &[], b""), w.repo.ours(&args, &[], b"")] {
        log.push(show(&out));
    }
    let (next, paths) = w.query(&token);
    log.push(format!("after the flush: {next} {paths:?}"));
    log.push(w.daemon(&["stop"]));
    log.push(w.daemon(&["status"]));
    for args in [&["run", "--ipc-threads=0"][..], &["x"], &[], &["-h"], &["start", "stop"]] {
        log.push(w.daemon(args));
    }
    (!w.lost_events()).then_some(log)
}

fn compare(name: &str, separate_git_dir: bool) {
    // Without all events there is nothing to compare. A daemon that forgets its
    // history for any other reason fails.
    for attempt in 0..10 {
        // The system loses events when it is busy, which may pass.
        std::thread::sleep(std::time::Duration::from_secs(attempt));
        let watched = |ours| Watched::new(&format!("{name}-{attempt}-{ours}"), ours, separate_git_dir);
        let [Some(theirs), Some(ours)] = [false, true].map(watched) else { return };
        let logs = std::thread::scope(|s| {
            [&theirs, &ours].map(|w| s.spawn(|| scenario(w))).map(|thread| thread.join().unwrap())
        });
        let [Some(theirs), Some(ours)] = logs else {
            eprintln!("attempt {attempt}: lost events: upstream {}, ours {}", logs[0].is_none(), logs[1].is_none());
            continue;
        };
        for (theirs, ours) in theirs.iter().zip(&ours) {
            // There is no name below the top directory to report. What upstream prints then is not fixed.
            let theirs = if theirs.starts_with("the top directory: ") { "the top directory: {\"/\"}" } else { theirs };
            assert_eq!(ours, theirs);
        }
        assert!(ours.iter().any(|l| l.starts_with("create: {\"new\"")), "no events: {ours:#?}");
        return;
    }
    panic!("the system loses events every time");
}

#[test]
fn watches_the_work_tree() {
    compare("fsm", false);
}

#[test]
fn watches_a_separate_git_dir() {
    compare("fsm-gitdir", true);
}

#[test]
fn stops_without_its_repository() {
    for (i, change) in ["remove", "rename", "rename the work tree"].into_iter().enumerate() {
        let Some(w) = Watched::new(&format!("fsm-stop{i}"), true, false) else { return };
        let work = w.repo.dir.join("work");
        let pid = start_with_pid(&w);
        match change {
            "remove" => fs::remove_dir_all(work.join(".git")).unwrap(),
            "rename" => fs::rename(work.join(".git"), work.join(".other")).unwrap(),
            _ => fs::rename(&work, w.repo.dir.join("moved")).unwrap(),
        }
        if cfg!(target_os = "linux") && change == "rename the work tree" {
            // There, upstream ignores IN_MOVE_SELF, and goes on.
            std::thread::sleep(Duration::from_secs(2));
            // SAFETY: ends the daemon that was started above.
            assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0, "the daemon is gone");
        }
        let start = Instant::now();
        // SAFETY: signal 0 only checks whether the process exists.
        while unsafe { libc::kill(pid, 0) } == 0 {
            assert!(start.elapsed() < Duration::from_secs(20), "{change}: the daemon is still there");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Starts the daemon. The names of its cookie files begin with the process id.
fn start_with_pid(w: &Watched) -> i32 {
    let trace = w.repo.dir.join("trace");
    let env = [("GIT_EXEC_PATH", w.git.1.as_str()), ("GIT_TRACE_FSMONITOR", trace.to_str().unwrap())];
    let out = w.repo.run(&w.git.0, &["-C", "work", "fsmonitor--daemon", "start"], &env, b"");
    assert!(out.status.success(), "{}", show(&out));
    w.query("0");
    let trace = fs::read_to_string(trace).unwrap();
    let cookie = trace.split("cookie-seen: '").nth(1).unwrap();
    cookie.split('-').next().unwrap().parse().unwrap()
}

/// Commands use the daemon through the index.
#[test]
fn index_uses_the_daemon() {
    // `Err` if the system lost events, `None` without upstream.
    let use_index = |ours: bool, attempt: u32| {
        let Some(w) = Watched::new(&format!("fsm-index-{attempt}-{ours}"), ours, false) else { return Ok(None) };
        let git = |args: &[&str]| w.repo.text(&[&["-C", "work"], args].concat());
        // The state of the entries, without the sequence number, which depends on
        // how the system groups the events.
        let dump = || {
            let args = ["-C", "work", "dump-fsmonitor"];
            let theirs = show(&w.repo.run("t/helper/test-tool", &args, &[], b""));
            assert_eq!(show(&w.repo.ours(&args, &[], b"")), theirs);
            assert!(theirs.contains("builtin:test_00000001:") || w.lost_events(), "{theirs}");
            theirs.lines().last().unwrap().to_owned()
        };
        w.repo.write("work/a", "a");
        w.repo.write("work/b", "b");
        git(&["add", "."]);
        git(&["commit", "-qm", "x"]);
        assert!(w.daemon(&["start"]).starts_with("Some(0)"));
        git(&["config", "core.fsmonitor", "true"]);
        git(&["update-index", "--fsmonitor"]);
        let mut log = vec![git(&["status", "--porcelain"]), dump()];
        w.repo.write("work/a", "changed");
        w.repo.write("work/new", "new");
        log.extend([git(&["status", "--porcelain"]), dump()]);
        git(&["add", "a"]);
        log.extend([git(&["status", "--porcelain"]), dump()]);
        if w.lost_events() { Err(()) } else { Ok(Some(log)) }
    };
    for attempt in 0..10 {
        let (Ok(theirs), Ok(ours)) = (use_index(false, attempt), use_index(true, attempt)) else {
            eprintln!("attempt {attempt}: lost events");
            continue;
        };
        let (Some(theirs), Some(ours)) = (theirs, ours) else { return };
        assert_eq!(ours, theirs);
        assert_eq!([&ours[0], &ours[2], &ours[4]], ["", " M a\n?? new", "M  a\n?? new"]);
        return;
    }
    panic!("the system loses events every time");
}
