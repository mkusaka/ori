//! A single inotify queue orders the worktrees and all cookie directories.
//! Never try to follow a renamed watch descriptor to its new path. A change
//! in directory topology requires a fresh recursive subscription and scan.
use crate::roots::{Delivery, gap};
use inotify::{EventMask, Inotify, WatchDescriptor, WatchMask};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use std::{
    collections::HashMap,
    ffi::OsStr,
    fs,
    io::{self, Read},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    time::Instant,
};

const MOUNT_LIMIT: usize = 2 * 1024 * 1024;
const PATH_BUDGET: usize = 16 * 1024 * 1024;

fn mounts() -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    fs::File::open("/proc/self/mountinfo")?.take(MOUNT_LIMIT as u64 + 1).read_to_end(&mut data)?;
    if data.len() > MOUNT_LIMIT || !data.ends_with(b"\n") {
        return Err(gap());
    }
    Ok(data)
}

fn local(data: &[u8], root: &Path) -> io::Result<()> {
    let mut best = None;
    for line in data.split(|&b| b == b'\n').filter(|s| !s.is_empty()) {
        let mut fields = line.split(|&b| b == b' ');
        let name = fields.nth(4).ok_or_else(gap)?;
        // Do not guess at octal escapes in a mount boundary.
        if name.contains(&b'\\') {
            return Err(gap());
        }
        let point = Path::new(OsStr::from_bytes(name));
        if root.starts_with(point) {
            if best.is_none_or(|(n, _)| name.len() >= n) {
                fields.find(|s| *s == b"-").ok_or_else(gap)?;
                best = Some((name.len(), fields.next().ok_or_else(gap)?));
            }
        } else if point.starts_with(root) {
            return Err(gap());
        }
    }
    match best {
        Some((_, b"ext4" | b"xfs" | b"btrfs" | b"tmpfs" | b"overlay")) => Ok(()),
        _ => Err(gap()),
    }
}

pub(crate) struct Stream {
    queue: Inotify,
    dirs: HashMap<WatchDescriptor, PathBuf>,
    remaining: usize,
    mounts: Vec<u8>,
}
impl Stream {
    pub(crate) fn new() -> io::Result<Self> {
        Ok(Self { queue: Inotify::init()?, dirs: HashMap::new(), remaining: PATH_BUDGET, mounts: mounts()? })
    }
    pub(crate) fn subscribe(&mut self, root: &Path, git: &Path, deadline: Instant) -> io::Result<()> {
        local(&self.mounts, root)?;
        local(&self.mounts, git)?;
        self.watch(git)?;
        self.tree(root, 0, deadline)
    }
    fn watch(&mut self, path: &Path) -> io::Result<()> {
        let flags = WatchMask::ATTRIB
            | WatchMask::MODIFY
            | WatchMask::CLOSE_WRITE
            | WatchMask::CREATE
            | WatchMask::DELETE
            | WatchMask::MOVED_FROM
            | WatchMask::MOVED_TO
            | WatchMask::DELETE_SELF
            | WatchMask::MOVE_SELF
            | WatchMask::ONLYDIR
            | WatchMask::DONT_FOLLOW;
        let wd = self.queue.watches().add(path, flags)?;
        if let Some(previous) = self.dirs.get(&wd) {
            return if previous == path { Ok(()) } else { Err(gap()) };
        }
        self.remaining = self.remaining.checked_sub(path.as_os_str().len().saturating_add(128)).ok_or_else(gap)?;
        self.dirs.insert(wd, path.to_owned());
        Ok(())
    }
    fn tree(&mut self, path: &Path, depth: u8, deadline: Instant) -> io::Result<()> {
        if depth >= 128 {
            return Err(gap());
        }
        self.watch(path)?;
        for (n, entry) in fs::read_dir(path)?.enumerate() {
            if n.is_multiple_of(256) && Instant::now() >= deadline {
                return Err(gap());
            }
            let entry = entry?;
            if entry.file_type()?.is_dir() && !(depth == 0 && entry.file_name() == ".git") {
                self.tree(&entry.path(), depth + 1, deadline)?;
            }
        }
        Ok(())
    }
    pub(crate) fn drain(&mut self, delivery: &mut Delivery<'_>, deadline: Instant) -> io::Result<()> {
        let mut buf = [0u8; 32768];
        while !delivery.delivered() {
            let wait = deadline.checked_duration_since(Instant::now()).ok_or_else(gap)?;
            let timeout = Timespec::try_from(wait).map_err(io::Error::other)?;
            let mut fds = [PollFd::new(&self.queue, PollFlags::IN)];
            if poll(&mut fds, Some(&timeout))? == 0 {
                return Err(gap());
            }
            for event in self.queue.read_events(&mut buf)? {
                if event.mask.intersects(
                    EventMask::Q_OVERFLOW
                        | EventMask::IGNORED
                        | EventMask::UNMOUNT
                        | EventMask::MOVE_SELF
                        | EventMask::DELETE_SELF
                        | EventMask::ISDIR,
                ) {
                    return Err(gap());
                }
                let base = self.dirs.get(&event.wd).ok_or_else(gap)?;
                let path = base.join(event.name.ok_or_else(gap)?);
                delivery.event(&path)?;
            }
        }
        if mounts()? != self.mounts {
            return Err(gap());
        }
        Ok(())
    }
}
