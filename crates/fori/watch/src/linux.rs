//! A single inotify queue orders the worktrees and all cookie directories.
//! Never try to follow a renamed watch descriptor to its new path. A change
//! in directory topology requires a fresh recursive subscription and scan.
use crate::roots::{Delivery, gap};
use inotify::{EventMask, Inotify, WatchDescriptor, WatchMask, Watches};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use std::{
    collections::HashMap,
    ffi::OsStr,
    fs,
    io::{self, Read},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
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

#[test]
fn unsupported_and_nested_mounts_are_gaps() {
    let root = Path::new("/repo");
    let disk = b"1 0 8:1 / / rw - ext4 /dev/root rw\n";
    assert!(local(disk, root).is_ok());
    for further in [
        b"2 1 0:2 / /repo rw - nfs host:/repo rw\n".as_slice(),
        b"2 1 0:2 / /repo/sub rw - tmpfs tmpfs rw\n",
        b"2 1 0:2 / /repo/sub\\040name rw - tmpfs tmpfs rw\n",
    ] {
        assert!(local(&[disk.as_slice(), further].concat(), root).is_err());
    }
    assert!(local(b"", root).is_err());
}

fn coverage_lost(mask: EventMask) -> bool {
    mask.intersects(
        EventMask::Q_OVERFLOW
            | EventMask::IGNORED
            | EventMask::UNMOUNT
            | EventMask::MOVE_SELF
            | EventMask::DELETE_SELF
            | EventMask::ISDIR,
    )
}

#[test]
fn overflow_and_unsubscribed_directories_are_not_deltas() {
    assert!(coverage_lost(EventMask::Q_OVERFLOW));
    assert!(coverage_lost(EventMask::ISDIR | EventMask::CREATE));
    assert!(coverage_lost(EventMask::ISDIR | EventMask::MOVED_TO));
    assert!(!coverage_lost(EventMask::MOVED_FROM | EventMask::MOVED_TO));
}

// A directory watch alone misses link-count changes and writes made
// through a name outside the worktree. Watch for a new alias on the inode
// itself. For an existing alias also catch writes through any other name.
// These descriptors deliberately have no entry in dirs: any event on one
// is a gap, since there is no unambiguous path to report.
fn guard_aliases(watches: &mut Watches, remaining: &mut usize, path: &Path) -> io::Result<()> {
    let meta = match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => meta,
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    *remaining = remaining.checked_sub(128).ok_or_else(gap)?;
    let mut mask = WatchMask::ATTRIB | WatchMask::DONT_FOLLOW | WatchMask::MASK_ADD;
    if meta.nlink() > 1 {
        mask |= WatchMask::MODIFY | WatchMask::CLOSE_WRITE;
    }
    watches.add(path, mask)?;
    Ok(())
}

struct Directory {
    path: PathBuf,
    cookies: bool,
}
pub(crate) struct Stream {
    queue: Inotify,
    dirs: HashMap<WatchDescriptor, Directory>,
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
        self.watch(git, true)?;
        self.tree(root, 0, deadline)
    }
    fn watch(&mut self, path: &Path, cookies: bool) -> io::Result<()> {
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
            return if previous.path == path && previous.cookies == cookies { Ok(()) } else { Err(gap()) };
        }
        self.remaining = self.remaining.checked_sub(path.as_os_str().len().saturating_add(128)).ok_or_else(gap)?;
        self.dirs.insert(wd, Directory { path: path.to_owned(), cookies });
        Ok(())
    }
    fn tree(&mut self, path: &Path, depth: u8, deadline: Instant) -> io::Result<()> {
        if depth >= 128 {
            return Err(gap());
        }
        self.watch(path, false)?;
        let mut watches = self.queue.watches();
        for (n, entry) in fs::read_dir(path)?.enumerate() {
            if n.is_multiple_of(256) && Instant::now() >= deadline {
                return Err(gap());
            }
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_file() {
                guard_aliases(&mut watches, &mut self.remaining, &entry.path())?;
            } else if kind.is_dir() && !(depth == 0 && entry.file_name() == ".git") {
                self.tree(&entry.path(), depth + 1, deadline)?;
            }
        }
        Ok(())
    }
    pub(crate) fn drain(&mut self, delivery: &mut Delivery<'_>, deadline: Instant) -> io::Result<()> {
        let mut buf = [0u8; 32768];
        let mut watches = self.queue.watches();
        while !delivery.delivered() {
            let wait = deadline.checked_duration_since(Instant::now()).ok_or_else(gap)?;
            let timeout = Timespec::try_from(wait).map_err(io::Error::other)?;
            let mut fds = [PollFd::new(&self.queue, PollFlags::IN)];
            if poll(&mut fds, Some(&timeout))? == 0 {
                return Err(gap());
            }
            for event in self.queue.read_events(&mut buf)? {
                if coverage_lost(event.mask) {
                    return Err(gap());
                }
                let base = self.dirs.get(&event.wd).ok_or_else(gap)?;
                let path = base.path.join(event.name.ok_or_else(gap)?);
                if !base.cookies && event.mask.intersects(EventMask::CREATE | EventMask::MOVED_TO) {
                    guard_aliases(&mut watches, &mut self.remaining, &path)?;
                }
                delivery.event(&path)?;
            }
        }
        if mounts()? != self.mounts {
            return Err(gap());
        }
        Ok(())
    }
}
