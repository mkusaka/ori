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
        if !meta.is_dir() || path.canonicalize()? != path || meta.uid() != rustix::process::geteuid().as_raw() {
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
    name: String,
    path: PathBuf,
    key: u128,
}
impl Cookie {
    fn create(dir: &Path, key: u128) -> io::Result<Self> {
        let parent = File::from(fs::open(
            dir,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?);
        let name = format!("fori-cookie-{key:032x}");
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
        drop(fs::openat(&parent, name.as_str(), flags, Mode::RUSR | Mode::WUSR)?);
        Ok(Self { path: dir.join(&name), parent, name, key })
    }
}
impl Drop for Cookie {
    fn drop(&mut self) {
        let _ = fs::unlinkat(&self.parent, self.name.as_str(), AtFlags::empty());
    }
}

pub(crate) struct Delivery<'a> {
    roots: &'a mut [Root],
    target: usize,
    cookie: &'a Cookie,
}
impl Delivery<'_> {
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
        root.unchanged()?;
        root.log.begin(key);
        let cookie = Cookie::create(&root.git, key)?;
        let mut delivery = Delivery { roots: &mut self.subscriptions, target: n, cookie: &cookie };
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
