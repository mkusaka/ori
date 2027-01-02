//! The delivery barrier and subscription lifetimes. One request at a time;
//! a stream error discards the whole set, not just the root being queried.
use crate::{journal::Journal, system::Stream};
use fori_core::watch::{Query, reply};
use rustix::fs::{self, AtFlags, Mode, OFlags};
use std::{
    fs::File,
    io::{self, BufWriter, Read, Write},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const MAX_ROOTS: usize = 256;
#[cfg(not(test))]
const WAIT: Duration = Duration::from_secs(1);
// Exercise delivery, not the speed of fseventsd on a loaded build host.
#[cfg(test)]
const WAIT: Duration = Duration::from_secs(60);

#[derive(Debug)]
pub(crate) struct Gap;
impl std::fmt::Display for Gap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("watch coverage interrupted")
    }
}
impl std::error::Error for Gap {}

#[track_caller]
pub(crate) fn gap() -> io::Error {
    #[cfg(test)]
    eprintln!("watch coverage interrupted at {}", std::panic::Location::caller());
    io::Error::other(Gap)
}

#[derive(PartialEq, Eq)]
struct Identity(u64, u64);
impl Identity {
    fn read(path: &Path) -> io::Result<Self> {
        let meta = path.symlink_metadata()?;
        if path.canonicalize()? != path {
            return Err(gap());
        }
        Self::directory(&meta)
    }
    fn directory(meta: &std::fs::Metadata) -> io::Result<Self> {
        if !meta.is_dir() || meta.uid() != rustix::process::geteuid().as_raw() {
            return Err(gap());
        }
        Ok(Self(meta.dev(), meta.ino()))
    }
}

struct Root {
    path: PathBuf,
    git: PathBuf,
    work_id: Identity,
    git_id: Identity,
    log: Journal,
}
impl Root {
    fn unchanged(&self) -> io::Result<()> {
        if self.work_id != Identity::read(&self.path)? || self.git_id != Identity::read(&self.git)? {
            return Err(gap());
        }
        Ok(())
    }
}

pub(crate) struct Roots {
    stream: Stream,
    subscriptions: Vec<Root>,
    random: File,
}

struct Cookie {
    parent: File,
    file: rustix::fd::OwnedFd,
    name: String,
    path: PathBuf,
    key: u128,
}
impl Cookie {
    fn create(dir: &Path, identity: &Identity, key: u128) -> io::Result<Self> {
        let parent = File::from(fs::open(
            dir,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?);
        if Identity::directory(&parent.metadata()?)? != *identity {
            return Err(gap());
        }
        let name = format!("fori-cookie-{key:032x}");
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
        let file = fs::openat(&parent, name.as_str(), flags, Mode::RUSR | Mode::WUSR)?;
        Ok(Self { path: dir.join(&name), parent, file, name, key })
    }
}
impl Drop for Cookie {
    fn drop(&mut self) {
        if let Ok(created) = fs::fstat(&self.file)
            && let Ok(current) = fs::statat(&self.parent, self.name.as_str(), AtFlags::SYMLINK_NOFOLLOW)
            && (created.st_dev, created.st_ino) == (current.st_dev, current.st_ino)
        {
            let _ = fs::unlinkat(&self.parent, self.name.as_str(), AtFlags::empty());
        }
    }
}

#[test]
fn cookie_does_not_remove_a_replacement() -> io::Result<()> {
    let scratch = crate::tests::Scratch::new("cookie-replacement")?;
    let identity = Identity::read(&scratch.0)?;
    let cookie = Cookie::create(&scratch.0, &identity, 0)?;
    let path = cookie.path.clone();
    std::fs::remove_file(&path)?;
    std::fs::write(&path, b"replacement")?;
    drop(cookie);
    assert_eq!(std::fs::read(&path)?, b"replacement");
    Ok(())
}

pub(crate) struct Delivery<'a> {
    roots: &'a mut [Root],
    target: usize,
    cookie: &'a Cookie,
    #[cfg(target_os = "macos")]
    posted: Instant,
}
impl Delivery<'_> {
    #[cfg(target_os = "macos")]
    pub(crate) fn trace_notification(&self, received: Instant) {
        eprintln!(
            "watch barrier callback={}us handover={}us",
            received.saturating_duration_since(self.posted).as_micros(),
            received.elapsed().as_micros()
        );
    }

    pub(crate) fn delivered(&self) -> bool {
        self.roots.get(self.target).is_some_and(|r| r.log.delivered())
    }
    pub(crate) fn event(&mut self, path: &Path) -> io::Result<bool> {
        let mut known = false;
        let mut worktree = false;
        for (n, root) in self.roots.iter_mut().enumerate() {
            if path == self.cookie.path && n == self.target {
                root.log.observe(self.cookie.key);
            }
            if path.starts_with(&root.git) {
                known = true;
            }
            if let Ok(relative) = path.strip_prefix(&root.path) {
                known = true;
                let bytes = relative.as_os_str().as_bytes();
                if bytes.is_empty() || bytes == b".git" {
                    return Err(gap());
                }
                // Component boundary is essential: .gitignore and .github
                // affect status just like any other worktree paths.
                if !bytes.starts_with(b".git/") {
                    root.log.record(bytes);
                    worktree = true;
                }
            }
        }
        if !known {
            return Err(gap());
        }
        Ok(worktree)
    }
}

impl Roots {
    pub(crate) fn new() -> io::Result<Self> {
        Ok(Self { stream: Stream::new()?, subscriptions: Vec::new(), random: File::open("/dev/urandom")? })
    }
    fn nonce(&mut self) -> io::Result<u128> {
        let mut bytes = [0; 16];
        self.random.read_exact(&mut bytes)?;
        Ok(u128::from_ne_bytes(bytes))
    }
    fn subscribe(&mut self, path: PathBuf, git: PathBuf, deadline: Instant) -> io::Result<usize> {
        if let Some(n) = self.subscriptions.iter().position(|r| r.path == path && r.git == git) {
            return Ok(n);
        }
        let n = self.subscriptions.len();
        let work_id = Identity::read(&path)?;
        let git_id = Identity::read(&git)?;
        if n >= MAX_ROOTS || work_id.0 != git_id.0 || path.starts_with(&git) || path.parent().is_none() {
            return Err(gap());
        }
        self.stream.subscribe(&path, &git, deadline)?;
        let log = Journal::new(self.nonce()?);
        self.subscriptions.push(Root { path, git, work_id, git_id, log });
        Ok(n)
    }
    pub(crate) fn answer(&mut self, q: Query, out: &mut impl Write) -> io::Result<()> {
        let deadline = Instant::now() + WAIT;
        let n = self.subscribe(q.root, q.git_dir, deadline)?;
        let key = self.nonce()?;
        let root = self.subscriptions.get_mut(n).ok_or_else(gap)?;
        root.log.begin(key);
        // Bind creation to the subscribed directory itself. Verify the
        // canonical spellings and both identities before answering.
        let cookie = Cookie::create(&root.git, &root.git_id, key)?;
        let mut delivery = Delivery {
            roots: &mut self.subscriptions,
            target: n,
            cookie: &cookie,
            #[cfg(target_os = "macos")]
            posted: Instant::now(),
        };
        self.stream.drain(&mut delivery, deadline)?;
        let root = self.subscriptions.get_mut(n).ok_or_else(gap)?;
        root.unchanged()?;
        if Instant::now() >= deadline {
            return Err(gap());
        }
        let answer = root.log.finish(q.since).ok_or_else(gap)?;
        let mut response = BufWriter::new(out);
        reply(&mut response, answer.through, answer.suffix)?;
        response.flush()
    }
}

#[cfg(all(test, target_os = "macos"))]
impl Roots {
    pub(crate) fn observe_service(&mut self, pid: u32) -> io::Result<()> {
        self.stream.observe_service(pid)
    }
}
