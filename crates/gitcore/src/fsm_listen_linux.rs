//! Listens to file system events with inotify. Ported from
//! compat/fsmonitor/fsm-listen-linux.c.

use crate::dir::read_dir;
use crate::fsmonitor::TRACE_FSMONITOR;
use crate::fsmonitor_daemon::{Batch, DaemonState, PathType};
use crate::fsmonitor_path_utils::resolve_alias;
use crate::hashmap::{self, strhash};
use crate::object::{S_IFDIR, S_IFMT};
use crate::simple_ipc::IpcServerHandle;
use crate::trace::gettimeofday;
use crate::usage::{b, errno};
use crate::wrapper::{close, cstr, lstat};
use libc::{
    IN_ALL_EVENTS, IN_CREATE, IN_DELETE, IN_DELETE_SELF, IN_IGNORED, IN_ISDIR, IN_MOVE, IN_MOVE_SELF, IN_MOVED_FROM,
    IN_MOVED_TO, IN_Q_OVERFLOW, IN_UNMOUNT,
};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

const MASK_NAMES: [(u32, &str); 16] = [
    (libc::IN_ACCESS, "IN_ACCESS"),
    (libc::IN_MODIFY, "IN_MODIFY"),
    (libc::IN_ATTRIB, "IN_ATTRIB"),
    (libc::IN_CLOSE_WRITE, "IN_CLOSE_WRITE"),
    (libc::IN_CLOSE_NOWRITE, "IN_CLOSE_NOWRITE"),
    (libc::IN_OPEN, "IN_OPEN"),
    (IN_MOVED_FROM, "IN_MOVED_FROM"),
    (IN_MOVED_TO, "IN_MOVED_TO"),
    (IN_CREATE, "IN_CREATE"),
    (IN_DELETE, "IN_DELETE"),
    (IN_DELETE_SELF, "IN_DELETE_SELF"),
    (IN_MOVE_SELF, "IN_MOVE_SELF"),
    (IN_UNMOUNT, "IN_UNMOUNT"),
    (IN_Q_OVERFLOW, "IN_Q_OVERFLOW"),
    (IN_IGNORED, "IN_IGNORED"),
    (IN_ISDIR, "IN_ISDIR"),
];

/// Don't allow watches to be modified.
const WATCH_MASK: u32 = (IN_ALL_EVENTS | libc::IN_ONLYDIR | libc::IN_MASK_CREATE)
    & !(libc::IN_ACCESS | libc::IN_CLOSE_WRITE | libc::IN_CLOSE_NOWRITE | libc::IN_OPEN);

/// The size of `struct inotify_event` without the name.
const EVENT_SIZE: usize = 16;

/// Seconds between checks for stale directory renames. A directory rename that is
/// not completed within this window (i.e. no matching IN_MOVED_TO for an
/// IN_MOVED_FROM) indicates missed events, forcing a shutdown.
const RENAME_INTERVAL: i64 = 1;

/// `enum shutdown_reason`; `SHUTDOWN_STOP` is the flag of the listener.
#[derive(Clone, Copy)]
enum ShutdownReason {
    Error,
    Force,
}

type Outcome = Result<(), ShutdownReason>;

struct RenameEntry {
    whence: i64,
    dir: Arc<[u8]>,
}

/// `struct fsm_listen_data`
pub struct Listener {
    state: Arc<DaemonState>,
    fd_inotify: i32,
    stop: Arc<AtomicBool>,
    watches: HashMap<i32, Arc<[u8]>>,
    /// The watch descriptors by directory. There is more than one while the
    /// removal of a directory that was created again is not handled yet; which one
    /// is found depends on the order of the table.
    revwatches: hashmap::HashMap<(Arc<[u8]>, i32)>,
    /// Pending renames by the cookie of the event. A rename is not complete until a
    /// matching IN_MOVED_TO event is received for an IN_MOVED_FROM event.
    renames: HashMap<u32, RenameEntry>,
}

/// Asks a listener to stop, from another thread.
pub struct ListenerStopper(Arc<AtomicBool>);

impl ListenerStopper {
    /// `fsm_listen__stop_async()`
    pub fn stop_async(&self) {
        self.0.store(true, SeqCst);
    }
}

fn time() -> i64 {
    gettimeofday().0
}

fn log_mask_set(path: &[u8], mask: u32) {
    let names: Vec<&str> = MASK_NAMES.iter().filter(|(bit, _)| mask & bit != 0).map(|(_, name)| *name).collect();
    trace_printf_key!(&TRACE_FSMONITOR, "inotify_event: '{}', mask={mask:#010x} {}", b(path), names.join("|"));
}

struct Event<'a> {
    wd: i32,
    mask: u32,
    cookie: u32,
    name: &'a [u8],
}

/// Splits the first event off the buffer.
fn next_event<'a>(buf: &mut &'a [u8]) -> Option<Event<'a>> {
    let (head, rest) = buf.split_at_checked(EVENT_SIZE)?;
    let field = |i: usize| u32::from_ne_bytes([head[4 * i], head[4 * i + 1], head[4 * i + 2], head[4 * i + 3]]);
    let (name, rest) = rest.split_at_checked(field(3) as usize)?;
    *buf = rest;
    let name = name.split(|&c| c == 0).next().unwrap_or_default();
    Some(Event { wd: field(0) as i32, mask: field(1), cookie: field(2), name })
}

impl Listener {
    /// `fsm_listen__ctor()`
    pub fn new(state: &Arc<DaemonState>) -> Option<Listener> {
        // SAFETY: no memory is involved.
        let fd_inotify = unsafe { libc::inotify_init1(libc::O_NONBLOCK) };
        if fd_inotify < 0 {
            error_errno!("inotify_init1() failed");
            return None;
        }
        let mut listener = Listener {
            state: state.clone(),
            fd_inotify,
            stop: Arc::default(),
            watches: HashMap::new(),
            revwatches: hashmap::HashMap::new(0),
            renames: HashMap::new(),
        };
        for path in [Some(&state.path_worktree_watch), state.path_gitdir_watch.as_ref()].into_iter().flatten() {
            listener.add_watch(path).and_then(|()| listener.register_inotify(path, None)).ok()?;
        }
        Some(listener)
    }

    pub fn stopper(&self) -> ListenerStopper {
        ListenerStopper(self.stop.clone())
    }

    /// Registers an inotify watch, adds the watch descriptor to path mapping and
    /// the reverse mapping.
    fn add_watch(&mut self, path: &[u8]) -> Outcome {
        // SAFETY: the path is NUL-terminated.
        let wd = unsafe { libc::inotify_add_watch(self.fd_inotify, cstr(path).as_ptr(), WATCH_MASK) };
        if wd < 0 {
            match errno() {
                // The directory was deleted or is not a directory, or the watch
                // already exists.
                libc::ENOENT | libc::ENOTDIR | libc::EEXIST => return Ok(()),
                libc::ENOSPC => error!("inotify watch limit reached; increase fs.inotify.max_user_watches"),
                _ => error_errno!("inotify_add_watch('{}') failed", b(path)),
            };
            return Err(ShutdownReason::Error);
        }
        let dir: Arc<[u8]> = path.into();
        self.watches.insert(wd, dir.clone());
        self.revwatches.add(strhash(path), (dir, wd));
        Ok(())
    }

    /// Removes the inotify watch, the watch descriptor to path mapping and the
    /// reverse mapping.
    fn remove_watch(&mut self, wd: i32, dir: &[u8]) {
        // SAFETY: no memory is involved. It is no error if the kernel already did
        // it.
        if unsafe { libc::inotify_rm_watch(self.fd_inotify, wd) } != 0 && errno() != libc::EINVAL {
            error_errno!("inotify_rm_watch() failed");
        }
        if self.watches.remove(&wd).is_none() {
            BUG!("double remove of watch for '{}'", b(dir));
        }
        let Some(id) = self.find_reverse(dir) else { BUG!("double remove of reverse watch for '{}'", b(dir)) };
        self.revwatches.remove(id);
    }

    fn find_reverse(&self, dir: &[u8]) -> Option<u32> {
        self.revwatches.find(strhash(dir), |_, (other, _)| other[..] == *dir)
    }

    /// Tracks a pending rename, by the cookie of the event.
    fn add_dir_rename(&mut self, cookie: u32, path: &[u8]) {
        match self.find_reverse(path).map(|id| &self.revwatches.get(id).0) {
            Some(dir) => _ = self.renames.insert(cookie, RenameEntry { whence: time(), dir: dir.clone() }),
            // This can happen in rare cases where the directory was moved before we
            // had a chance to add a watch on it.
            None => trace_printf_key!(&TRACE_FSMONITOR, "no watch found for rename from '{}'", b(path)),
        }
    }

    /// Once an IN_MOVED_TO event is received, look up the rename tracking
    /// information via the event cookie and use this information to update the
    /// watch.
    fn rename_dir(&mut self, cookie: u32, path: &[u8]) {
        let Some(rename) = self.renames.remove(&cookie) else {
            // Directory was moved from outside the watch tree
            trace_printf_key!(&TRACE_FSMONITOR, "no matching cookie for rename to '{}'", b(path));
            return;
        };
        let Some((_, wd)) = self.find_reverse(&rename.dir).map(|id| self.revwatches.get(id).clone()) else {
            // Directory was moved out of watch tree
            trace_printf_key!(&TRACE_FSMONITOR, "no matching watch for rename to '{}'", b(path));
            return;
        };
        self.remove_watch(wd, &rename.dir);
        if self.add_watch(path).is_err() {
            trace_printf_key!(&TRACE_FSMONITOR, "failed to add watch for renamed dir '{}'", b(path));
        }
    }

    /// Recursively adds watches to every directory under path
    fn register_inotify(&mut self, path: &[u8], mut batch: Option<&mut Batch>) -> Outcome {
        let Some(dir) = read_dir(path) else {
            if matches!(errno(), libc::ENOENT | libc::ENOTDIR) {
                return Ok(()); // directory was deleted
            }
            error_errno!("opendir('{}') failed", b(path));
            return Err(ShutdownReason::Error);
        };
        for de in dir {
            let current = [path, b"/", &de.name].concat();
            let Some(st) = lstat(&current) else {
                if errno() == libc::ENOENT {
                    continue; // file was deleted
                }
                error_errno!("lstat('{}') failed", b(&current));
                return Err(ShutdownReason::Error);
            };
            if st.st_mode & S_IFMT == S_IFDIR {
                self.add_watch(&current)?;
                self.register_inotify(&current, batch.as_deref_mut())?;
            } else if let Some(batch) = batch.as_deref_mut()
                && let Some(rel) = self.state.workdir_path(&current)
            {
                trace_printf_key!(&TRACE_FSMONITOR, "explicitly adding '{}'", b(rel));
                self.state.batch_add_path(batch, rel);
            }
        }
        Ok(())
    }

    /// Processes a single inotify event and queues it for publication.
    fn process_event(
        &mut self,
        path: &[u8],
        event: &Event<'_>,
        batch: &mut Option<Batch>,
        cookie_list: &mut Vec<Vec<u8>>,
    ) -> Outcome {
        let is_dir = event.mask & IN_ISDIR != 0;
        match self.state.classify_path_absolute(path) {
            PathType::InsideDotGitWithCookiePrefix | PathType::InsideGitdirWithCookiePrefix => {
                // Use just the filename of the cookie file.
                cookie_list.push(path.rsplit(|&c| c == b'/').next().unwrap_or(path).to_vec());
            }
            PathType::InsideDotGit | PathType::InsideGitdir => (),
            PathType::DotGit | PathType::Gitdir => {
                // If .git directory is deleted or renamed away, we have to quit.
                if is_dir && event.mask & IN_DELETE != 0 {
                    trace_printf_key!(&TRACE_FSMONITOR, "event: gitdir removed");
                    return Err(ShutdownReason::Force);
                }
                if is_dir && event.mask & IN_MOVE != 0 {
                    trace_printf_key!(&TRACE_FSMONITOR, "event: gitdir renamed");
                    return Err(ShutdownReason::Force);
                }
            }
            PathType::Workdir => {
                // normal events in the working directory
                log_mask_set(path, event.mask);
                let Some(rel) = self.state.workdir_path(path) else { return Ok(()) };
                let batch = batch.get_or_insert_default();
                self.state.batch_add_path(batch, rel);
                if !is_dir || event.mask & IN_DELETE != 0 {
                    return Ok(());
                }

                // received IN_MOVE_FROM, add tracking for expected IN_MOVE_TO
                if event.mask & IN_MOVED_FROM != 0 {
                    self.add_dir_rename(event.cookie, path);
                }
                // received IN_MOVE_TO, update watch to reflect new path
                if event.mask & IN_MOVED_TO != 0 {
                    self.rename_dir(event.cookie, path);
                    self.register_inotify(path, Some(batch))?;
                }
                if event.mask & IN_CREATE != 0 {
                    self.add_watch(path)?;
                    self.register_inotify(path, Some(batch))?;
                }
            }
            PathType::OutsideCone => trace_printf_key!(&TRACE_FSMONITOR, "ignoring '{}'", b(path)),
        }
        Ok(())
    }

    /// Reads the inotify event stream and pre-processes events before further
    /// processing and eventual publishing.
    fn handle_events(&mut self) -> Outcome {
        let mut buf = [0; 4096];
        loop {
            // SAFETY: reads at most as much as the buffer holds.
            let len = unsafe { libc::read(self.fd_inotify, buf.as_mut_ptr().cast(), buf.len()) };
            if len < 0 {
                if matches!(errno(), libc::EAGAIN | libc::EINTR) {
                    return Ok(());
                }
                error_errno!("reading inotify message stream failed");
                return Err(ShutdownReason::Error);
            }
            if len == 0 {
                return Ok(());
            }

            let (mut batch, mut cookie_list) = (None, Vec::new());
            let mut events = &buf[..len as usize];
            while let Some(event) = next_event(&mut events) {
                if event.mask & (IN_IGNORED | IN_MOVE_SELF) != 0 {
                    continue;
                }
                // File system was unmounted or event queue overflowed
                if event.mask & (IN_UNMOUNT | IN_Q_OVERFLOW) != 0 {
                    log_mask_set(b"forcing shutdown", event.mask);
                    return Err(ShutdownReason::Force);
                }
                let Some(dir) = self.watches.get(&event.wd) else {
                    continue; // Watch was removed, skip event
                };
                // directory watch was removed
                if event.mask & IN_DELETE_SELF != 0 {
                    let dir = dir.clone();
                    self.remove_watch(event.wd, &dir);
                    continue;
                }
                let path = [dir, &b"/"[..], event.name].concat();
                let path = resolve_alias(&path, &self.state.alias).unwrap_or(path);
                self.process_event(&path, &event, &mut batch, &mut cookie_list)?;
            }
            self.state.publish(batch, &cookie_list);
        }
    }

    fn wait_for_shutdown(&mut self) -> Outcome {
        let mut checked = time();
        while !self.stop.load(SeqCst) {
            // The inotify fd is polled frequently to help minimize the number of
            // queue overflows.
            let mut fds = libc::pollfd { fd: self.fd_inotify, events: libc::POLLIN, revents: 0 };
            // SAFETY: passes one valid structure.
            let poll_num = unsafe { libc::poll(&mut fds, 1, 50) };
            if poll_num == -1 {
                if errno() == libc::EINTR {
                    continue;
                }
                error_errno!("polling inotify message stream failed");
                return Err(ShutdownReason::Error);
            }

            let now = time();
            if now - checked >= RENAME_INTERVAL {
                checked = now;
                // Allow for some small timeout to account for the fact that insertion
                // of the IN_MOVED_FROM+IN_MOVED_TO event pair is not atomic, and the
                // possibility that there may not be any IN_MOVED_TO event.
                if self.renames.values().any(|rename| rename.whence <= checked - RENAME_INTERVAL) {
                    trace_printf_key!(&TRACE_FSMONITOR, "missed IN_MOVED_TO events, forcing shutdown");
                    return Err(ShutdownReason::Force);
                }
            }

            if poll_num > 0 && fds.revents & libc::POLLIN != 0 {
                self.handle_events()?;
            }
        }
        Ok(())
    }

    /// `fsm_listen__loop()`: returns `listen_error_code`.
    pub fn run(&mut self, ipc_server: &IpcServerHandle) -> i32 {
        // Our fs event listener is now running, so it's safe to start serving
        // client requests.
        ipc_server.start_async();
        let Err(reason) = self.wait_for_shutdown() else { return 0 };
        ipc_server.stop_async();
        match reason {
            ShutdownReason::Error => -1,
            ShutdownReason::Force => 0,
        }
    }
}

impl Drop for Listener {
    /// `fsm_listen__dtor()`; closing the descriptor removes the watches.
    fn drop(&mut self) {
        if close(self.fd_inotify) < 0 {
            error_errno!("closing inotify file descriptor failed");
        }
    }
}
