use super::*;
use fori_core::watch::{Cursor, response};
use std::{
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
};

pub(super) struct Scratch(pub(super) PathBuf);
impl Scratch {
    pub(super) fn new(case: &str) -> io::Result<Self> {
        let path = std::env::temp_dir().join(format!("fw-{case}-{}", std::process::id()));
        fs::create_dir(&path)?;
        Ok(Self(path.canonicalize()?))
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn ask(roots: &mut Roots, root: &Path, since: Option<Cursor>) -> io::Result<(Cursor, Option<Vec<u8>>)> {
    let mut out = Vec::new();
    if let Err(e) = roots.answer(Query { root: root.to_owned(), git_dir: root.join(".git"), since }, &mut out) {
        assert!(out.is_empty(), "a gap must not issue a cursor");
        return Err(e);
    }
    response(&mut out.as_slice())
}

#[test]
fn cookie_and_two_readers_on_one_stream() -> io::Result<()> {
    // On macOS a newly subscribed stream can receive delayed root events
    // from creating the fixture. A gap gives the client no answer. As in
    // serve(), discard that entire subscription, never an individual event.
    // Require a complete uninterrupted run; never retry a wrong answer,
    // a timeout, a missing path, or any other I/O error.
    let dir = Scratch::new("cookie")?;
    for _ in 0..4 {
        match two_readers(&dir) {
            Err(e) if e.get_ref().is_some_and(|e| e.is::<roots::Gap>()) => (),
            other => return other,
        }
    }
    two_readers(&dir)
}

fn two_readers(dir: &Scratch) -> io::Result<()> {
    let a = dir.0.join("a");
    let b = dir.0.join("b");
    for path in [&a, &b] {
        fs::create_dir_all(path.join(".git"))?;
        fs::create_dir_all(path.join("sub"))?;
    }
    let mut roots = Roots::new()?;
    let (first, paths) = ask(&mut roots, &a, None)?;
    assert!(paths.is_none());
    fs::write(a.join(".gitignore"), b"ignored")?;
    let (other, paths) = ask(&mut roots, &b, Some(first))?;
    assert!(paths.is_none());
    let (middle, paths) = ask(&mut roots, &a, Some(first))?;
    assert!(paths.unwrap().split(|&c| c == 0).any(|p| p == b".gitignore"));
    fs::write(a.join("sub/f"), b"changed")?;
    for reader in [first, middle] {
        let (_, paths) = ask(&mut roots, &a, Some(reader))?;
        let paths = paths.unwrap();
        assert!(paths.split(|&c| c == 0).any(|p| p == b"sub/f"));
        if reader == first {
            assert!(paths.split(|&c| c == 0).any(|p| p == b".gitignore"));
        }
    }
    assert_eq!(ask(&mut roots, &b, Some(other))?, (other, Some(Vec::new())));
    // Test restart with a stable root. A pending rename notice is itself
    // a valid gap, even when delivered to the replacement subscription.
    drop(roots);
    let mut roots = Roots::new()?;
    let (new, paths) = ask(&mut roots, &a, Some(middle))?;
    assert!(paths.is_none());
    assert_ne!(new.epoch, middle.epoch);
    fs::rename(&a, dir.0.join("old"))?;
    fs::create_dir_all(a.join(".git"))?;
    let failure = ask(&mut roots, &a, Some(new)).unwrap_err();
    assert!(failure.get_ref().is_some_and(|e| e.is::<roots::Gap>()));
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn outside_link_requires_a_new_baseline() -> io::Result<()> {
    let dir = Scratch::new("alias")?;
    let root = dir.0.join("root");
    fs::create_dir_all(root.join(".git"))?;
    let tracked = root.join("tracked");
    let alias = dir.0.join("outside");
    fs::write(&tracked, b"before")?;
    let mut roots = Roots::new()?;
    let (first, _) = ask(&mut roots, &root, None)?;
    fs::hard_link(&tracked, &alias)?;
    fs::write(&alias, b"after")?;
    let error = ask(&mut roots, &root, Some(first)).unwrap_err();
    assert!(error.get_ref().is_some_and(|e| e.is::<roots::Gap>()));
    // The same alias is present at subscription time. Now there is no
    // link-count event before a write through the other name.
    let mut roots = Roots::new()?;
    let (second, _) = ask(&mut roots, &root, None)?;
    fs::write(&alias, b"again")?;
    let error = ask(&mut roots, &root, Some(second)).unwrap_err();
    assert!(error.get_ref().is_some_and(|e| e.is::<roots::Gap>()));
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn queue_overflow_requires_a_new_epoch() -> io::Result<()> {
    let cap: usize =
        fs::read_to_string("/proc/sys/fs/inotify/max_queued_events")?.trim().parse().map_err(io::Error::other)?;
    if cap > 65536 {
        eprintln!("Skipping overflow fixture above bounded queue budget");
        return Ok(());
    }
    let dir = Scratch::new("overflow")?;
    fs::create_dir(dir.0.join(".git"))?;
    let paths = [dir.0.join("a"), dir.0.join("b")];
    for path in &paths {
        fs::write(path, b"initial")?;
    }
    let mut roots = Roots::new()?;
    let (prior, _) = ask(&mut roots, &dir.0, None)?;
    // Alternate names so adjacent notifications cannot be coalesced.
    for n in 0..=cap {
        fs::write(&paths[n % 2], b"modified")?;
    }
    let error = ask(&mut roots, &dir.0, Some(prior)).unwrap_err();
    assert!(error.get_ref().is_some_and(|e| e.is::<roots::Gap>()));
    drop(roots);
    let mut roots = Roots::new()?;
    let (fresh, suffix) = ask(&mut roots, &dir.0, Some(prior))?;
    assert_ne!(fresh.epoch, prior.epoch);
    assert!(suffix.is_none());
    Ok(())
}

#[test]
fn idle_exit_after_bad_request() -> io::Result<()> {
    let dir = Scratch::new("idle")?;
    let socket = dir.0.join("sock");
    let listener = UnixListener::bind(&socket)?;
    drop(UnixStream::connect(&socket)?);
    serve(&listener, Duration::from_millis(10))
}

#[cfg(target_os = "macos")]
#[test]
fn service_restart_forces_full_scan() -> io::Result<()> {
    use std::process::{Command, Stdio};
    // Substitute only the identity registered with NOTE_EXIT. Leave the
    // actual FSEvents stream and delivery barriers running throughout.
    let start = || Command::new("/bin/sh").args(["-c", "read line"]).stdin(Stdio::piped()).spawn();
    let dir = Scratch::new("service")?;
    fs::create_dir(dir.0.join(".git"))?;
    let mut original = start()?;
    let mut roots = Roots::new()?;
    roots.observe_service(original.id())?;
    let (old, paths) = ask(&mut roots, &dir.0, None)?;
    assert!(paths.is_none());
    assert_eq!(ask(&mut roots, &dir.0, Some(old))?, (old, Some(Vec::new())));
    original.wait()?;
    let mut replacement = start()?;
    // The cookie can still arrive. Even a completely empty interval must
    // not be returned from the generation whose service exited.
    let failure = ask(&mut roots, &dir.0, Some(old)).unwrap_err();
    assert!(failure.get_ref().is_some_and(|e| e.is::<roots::Gap>()));
    drop(roots);
    let mut fresh = Roots::new()?;
    fresh.observe_service(replacement.id())?;
    let (new, paths) = ask(&mut fresh, &dir.0, Some(old))?;
    assert!(paths.is_none());
    assert_ne!(old.epoch, new.epoch);
    fs::write(dir.0.join("after"), b"changed")?;
    let (_, paths) = ask(&mut fresh, &dir.0, Some(new))?;
    assert!(paths.unwrap().split(|&c| c == 0).any(|p| p == b"after"));
    replacement.wait()?;
    Ok(())
}
