//! One FSEvents stream. notify 9 resumes a replaced stream from the last
//! delivered event ID and forwards ancestor rescan notices to the callback.
use crate::roots::{Delivery, gap};
use nix::sys::{
    event::{EvFlags, EventFilter, FilterFlag, KEvent, Kqueue},
    statfs::statfs,
};
use notify::{Config, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher, event::ModifyKind};
use std::{
    fs, io,
    os::unix::fs::MetadataExt,
    path::Path,
    sync::{
        Arc,
        atomic::AtomicBool,
        mpsc::{self, Receiver},
    },
    time::{Duration, Instant},
};

// There may be no dropped-event flag when the system service itself dies.
// A PID comparison alone is not a generation check; keep the original exit
// registration alive across all barriers, including subscription changes.
struct Service {
    kq: Kqueue,
    process: KEvent,
}
impl Service {
    fn listen() -> io::Result<Self> {
        use std::io::Read;
        use std::process::{Command, Stdio};
        // Query only at stream creation. Do not include arguments, which
        // can be arbitrarily long and can be supplied by another process.
        let mut ps = Command::new("/bin/ps").env_clear().args(["-axo", "pid=,comm="]).stdout(Stdio::piped()).spawn()?;
        let mut data = Vec::new();
        let read = ps.stdout.take().ok_or_else(gap)?.take(8 << 20).read_to_end(&mut data);
        let status = fori_core::child::wait(&mut ps)?;
        if !status.success() || read? >= 8 << 20 {
            return Err(gap());
        }
        let mut candidates = data.split(|&b| b == b'\n').filter_map(|line| {
            let line = line.trim_ascii();
            let (pid, name) = line.split_at_checked(line.iter().position(u8::is_ascii_whitespace)?)?;
            let name = name.trim_ascii_start();
            if !name.starts_with(b"/System/") || !name.ends_with(b"/fseventsd") {
                return None;
            }
            std::str::from_utf8(pid).ok()?.parse::<u32>().ok()
        });
        let pid = candidates.next().ok_or_else(gap)?;
        if candidates.next().is_some() {
            return Err(gap());
        }
        Self::watch(pid)
    }
    fn watch(pid: u32) -> io::Result<Self> {
        let kq = Kqueue::new()?;
        let process = KEvent::new(pid as usize, EventFilter::EVFILT_PROC, EvFlags::EV_ADD, FilterFlag::NOTE_EXIT, 0, 0);
        kq.kevent(&[process], &mut [], None)?;
        Ok(Self { kq, process })
    }
    fn check(&self) -> io::Result<()> {
        let now = nix::libc::timespec { tv_sec: 0, tv_nsec: 0 };
        if self.kq.kevent(&[], &mut [self.process], Some(now))? != 0 {
            return Err(gap());
        }
        Ok(())
    }
}

pub(crate) struct Stream {
    service: Service,
    watcher: RecommendedWatcher,
    events: Receiver<(notify::Result<Event>, Option<Instant>)>,
    overflow: Arc<AtomicBool>,
}

#[path = "macos/overflow.rs"]
mod overflow;

impl Stream {
    pub(crate) fn new() -> io::Result<Self> {
        use rustix::process::{Resource, getrlimit, setrlimit};
        // FSEvents limits the number of stream roots to about a tenth
        // of the soft descriptor limit. Linked trees can need two each.
        let mut limits = getrlimit(Resource::Nofile);
        let desired = limits.maximum.unwrap_or(8192).min(8192);
        if limits.current.is_some_and(|n| n < desired) {
            limits.current = Some(desired);
            let _ = setrlimit(Resource::Nofile, limits);
        }
        let service = Service::listen()?;
        let (send, events) = mpsc::sync_channel(8192);
        let overflow = Arc::new(AtomicBool::new(false));
        let lost = overflow.clone();
        let latency = std::env::var("FORI_TEST_WATCH_LATENCY_US").ok().and_then(|s| s.parse::<u64>().ok());
        let watcher = RecommendedWatcher::new(
            move |event| {
                if send.try_send((event, latency.map(|_| Instant::now()))).is_err() {
                    overflow::mark(&lost);
                }
            },
            Config::default().with_fsevent_latency(Duration::from_micros(latency.unwrap_or_default())),
        )
        .map_err(io::Error::other)?;
        Ok(Self { service, watcher, events, overflow })
    }
    pub(crate) fn subscribe(&mut self, root: &Path, git: &Path, deadline: Instant) -> io::Result<()> {
        if statfs(root)?.filesystem_type_name() != "apfs" || root.to_str().is_none() || git.to_str().is_none() {
            return Err(gap());
        }
        self.watcher.watch(root, RecursiveMode::Recursive).map_err(io::Error::other)?;
        if !git.starts_with(root) {
            self.watcher.watch(git, RecursiveMode::NonRecursive).map_err(io::Error::other)?;
        }
        // Existing mounts need not generate an event at subscription time.
        // Check once after subscribing; subsequent mounts are stream gaps.
        check_directories(root, root.metadata()?.dev(), 0, deadline)
    }
    pub(crate) fn drain(&mut self, delivery: &mut Delivery<'_>, deadline: Instant) -> io::Result<()> {
        while !delivery.delivered() {
            let remaining = deadline.checked_duration_since(Instant::now()).ok_or_else(gap)?;
            let (e, received) = self.events.recv_timeout(remaining).map_err(io::Error::other)?;
            let e = e.map_err(io::Error::other)?;
            if e.need_rescan() || matches!(e.info(), Some("root changed" | "mount")) || e.paths.is_empty() {
                return Err(gap());
            }
            // The backend may report just one name of a multiply linked inode.
            let hardlink = e.info() == Some("is: hardlink");
            for path in e.paths {
                if delivery.event(&path)?
                    && (hardlink
                        || matches!(
                            e.kind,
                            EventKind::Create(_)
                                | EventKind::Modify(
                                    ModifyKind::Name(_) | ModifyKind::Metadata(_) | ModifyKind::Data(_)
                                )
                        ) && path.symlink_metadata().is_ok_and(|m| m.is_file() && m.nlink() > 1))
                {
                    return Err(gap());
                }
            }
            if let Some(received) = received
                && delivery.delivered()
            {
                delivery.trace_notification(received);
            }
        }
        if overflow::seen(&self.overflow) {
            return Err(gap());
        }
        self.service.check()
    }
}

#[test]
fn changed_device_is_a_gap() -> io::Result<()> {
    let root = std::env::temp_dir().canonicalize()?;
    let other_device = root.symlink_metadata()?.dev() ^ 1;
    let result = check_directories(&root, other_device, 0, Instant::now() + Duration::from_secs(60));
    assert!(result.is_err_and(|e| e.get_ref().is_some_and(|e| e.is::<crate::roots::Gap>())));
    Ok(())
}

#[test]
fn service_exit_is_a_gap() -> io::Result<()> {
    use std::process::{Command, Stdio};
    // Never disturb fseventsd. Exercise the same registration against a
    // process we can stop, with no file event to indicate its death.
    let mut child = Command::new("/bin/sh").args(["-c", "read line"]).stdin(Stdio::piped()).spawn()?;
    let service = Service::watch(child.id())?;
    service.check()?;
    fori_core::child::wait(&mut child)?;
    assert!(service.check().is_err());
    Ok(())
}

fn check_directories(path: &Path, dev: u64, depth: u8, deadline: Instant) -> io::Result<()> {
    if depth >= 128 || path.symlink_metadata()?.dev() != dev {
        return Err(gap());
    }
    for (n, child) in fs::read_dir(path)?.enumerate() {
        if n.is_multiple_of(256) && Instant::now() >= deadline {
            return Err(gap());
        }
        let child = child?;
        if child.file_type()?.is_dir() && !(depth == 0 && child.file_name() == ".git") {
            check_directories(&child.path(), dev, depth + 1, deadline)?;
        }
    }
    Ok(())
}

#[cfg(test)]
impl Stream {
    pub(crate) fn observe_service(&mut self, pid: u32) -> io::Result<()> {
        self.service = Service::watch(pid)?;
        Ok(())
    }
}
