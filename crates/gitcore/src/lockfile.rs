//! Lock files that atomically replace the file they protect.
//! Ported from lockfile.c.

use crate::abspath::{absolute_path, is_absolute_path, is_dir_sep};
use crate::repository::Repository;
use crate::stdio::Stream;
use crate::strbuf;
use crate::tempfile::{Tempfile, create_tempfile_mode, register_tempfile};
use crate::usage::{b, errno, strerror};
use crate::wrapper::*;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

pub const LOCK_SUFFIX: &[u8] = b".lock";
const LOCK_PID_INFIX: &[u8] = b"~pid";

pub const LOCK_DIE_ON_ERROR: u32 = 1;
pub const LOCK_NO_DEREF: u32 = 2;
pub const LOCK_REPORT_ON_ERROR: u32 = 4;

/// `core.lockfilePid`.
pub static LOCKFILE_PID_ENABLED: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
pub struct LockFile {
    tempfile: Option<Tempfile>,
    pid_tempfile: Option<Tempfile>,
}

fn trim_last_path_component(path: &mut Vec<u8>) {
    while path.last().is_some_and(|&c| is_dir_sep(c)) {
        path.pop();
    }
    while path.last().is_some_and(|&c| !is_dir_sep(c)) {
        path.pop();
    }
}

/// Follows at most five levels of symbolic links.
fn resolve_symlink(path: &mut Vec<u8>) {
    for _ in 0..5 {
        let Some(link) = strbuf::readlink(path) else { break };
        if is_absolute_path(&link) {
            path.clear();
        } else {
            trim_last_path_component(path);
        }
        path.extend_from_slice(&link);
    }
}

fn lock_path(path: &[u8]) -> Vec<u8> {
    [path, LOCK_SUFFIX].concat()
}

fn pid_path(path: &[u8]) -> Vec<u8> {
    [path, LOCK_PID_INFIX, LOCK_SUFFIX].concat()
}

fn create_lock_pid_file(pid_path: &[u8], mode: u32) -> Option<Tempfile> {
    if !LOCKFILE_PID_ENABLED.load(Relaxed) {
        return None;
    }
    let fd = open(pid_path, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL, mode);
    if fd < 0 {
        return None;
    }
    if !write_in_full(fd, format!("pid {}\n", std::process::id()).as_bytes()) {
        warning_errno!("could not write lock pid file '{}'", b(pid_path));
        close(fd);
        unlink(pid_path);
        return None;
    }
    close(fd);
    Some(register_tempfile(pid_path))
}

fn read_lock_pid(pid_path: &[u8]) -> Option<u64> {
    let mut content = Vec::new();
    if strbuf::read_file(&mut content, pid_path) <= 0 {
        return None;
    }
    strbuf::rtrim(&mut content);
    let pid = content.strip_prefix(b"pid ").and_then(|val| {
        let val = crate::cstdlib::c_str(val);
        let (pid, len) = crate::parse::strtoumax(val, 10);
        (pid > 0 && len == val.len()).then_some(pid)
    });
    if pid.is_none() {
        warning!("malformed lock pid file '{}'", b(pid_path));
    }
    pid
}

pub fn unable_to_lock_message(path: &[u8], err: i32) -> Vec<u8> {
    let abs = absolute_path(path);
    if err != libc::EEXIST {
        return xstrfmt!(_("Unable to create '{}.lock': {}"), b(&abs), strerror(err));
    }
    let mut buf = xstrfmt!(_("Unable to create '{}': {}.\n\n"), b(&lock_path(&abs)), strerror(err));
    let mut status = None;
    if let Some(pid) = read_lock_pid(&pid_path(&abs)) {
        // SAFETY: signal 0 only checks for the existence of the process.
        let r = unsafe { libc::kill(pid as libc::pid_t, 0) };
        if r == 0 || errno() == libc::EPERM {
            status = Some((pid, true));
        } else if errno() == libc::ESRCH {
            status = Some((pid, false));
        }
    }
    match status {
        Some((pid, true)) => addf!(
            &mut buf,
            _(
                "Lock may be held by process {}; if no git process is running, the lock file may be stale (PIDs can be reused)"
            ),
            pid
        ),
        Some((pid, false)) => addf!(
            &mut buf,
            _("Lock was held by process {}, which is no longer running; the lock file appears to be stale"),
            pid
        ),
        None => addf!(
            &mut buf,
            _("Another git process seems to be running in this repository, or the lock file may be stale")
        ),
    }
    buf
}

pub fn unable_to_lock_die(path: &[u8], err: i32) -> ! {
    die!("{}", b(&unable_to_lock_message(path, err)))
}

/// Jitter for the back-off only; upstream uses `rand()` seeded by the pid.
fn jitter() -> u32 {
    static STATE: AtomicU32 = AtomicU32::new(0);
    let mut x = STATE.load(Relaxed);
    if x == 0 {
        x = std::process::id() | 1;
    }
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    STATE.store(x, Relaxed);
    x
}

impl LockFile {
    pub const fn new() -> LockFile {
        LockFile { tempfile: None, pid_tempfile: None }
    }

    fn lock_file(&mut self, r: &'static Repository, path: &[u8], flags: u32, mode: u32) -> i32 {
        let mut base = path.to_vec();
        if flags & LOCK_NO_DEREF == 0 {
            resolve_symlink(&mut base);
        }
        self.tempfile = create_tempfile_mode(r, &lock_path(&base), mode);
        match &self.tempfile {
            Some(t) => {
                let fd = t.fd();
                self.pid_tempfile = create_lock_pid_file(&pid_path(&base), mode);
                fd
            }
            None => -1,
        }
    }

    /// Retries with quadratic back-off for `timeout_ms`; -1 means forever.
    fn lock_file_timeout(
        &mut self,
        r: &'static Repository,
        path: &[u8],
        flags: u32,
        timeout_ms: i64,
        mode: u32,
    ) -> i32 {
        const INITIAL_BACKOFF_MS: i64 = 1;
        const BACKOFF_MAX_MULTIPLIER: i64 = 1000;
        if timeout_ms == 0 {
            return self.lock_file(r, path, flags, mode);
        }
        let (mut n, mut multiplier) = (1, 1);
        let mut remaining_ms = timeout_ms.max(0);
        loop {
            let fd = self.lock_file(r, path, flags, mode);
            if fd >= 0 {
                return fd;
            }
            if errno() != libc::EEXIST || (timeout_ms > 0 && remaining_ms <= 0) {
                return -1;
            }
            let backoff_ms = multiplier * INITIAL_BACKOFF_MS;
            // Wait between 0.75 and 1.25 times the back-off.
            let wait_ms = (750 + i64::from(jitter() % 500)) * backoff_ms / 1000;
            sleep_millisec(wait_ms as i32);
            remaining_ms -= wait_ms;
            multiplier += 2 * n + 1;
            if multiplier > BACKOFF_MAX_MULTIPLIER {
                multiplier = BACKOFF_MAX_MULTIPLIER;
            } else {
                n += 1;
            }
        }
    }

    /// Locks `path`; returns the descriptor or -1 with `errno` set.
    pub fn hold_timeout_mode(
        &mut self,
        r: &'static Repository,
        path: &[u8],
        flags: u32,
        timeout_ms: i64,
        mode: u32,
    ) -> i32 {
        let fd = self.lock_file_timeout(r, path, flags, timeout_ms, mode);
        if fd < 0 {
            let err = errno();
            if flags & LOCK_DIE_ON_ERROR != 0 {
                unable_to_lock_die(path, err);
            }
            if flags & LOCK_REPORT_ON_ERROR != 0 {
                error!("{}", b(&unable_to_lock_message(path, err)));
                crate::usage::set_errno(err);
            }
        }
        fd
    }

    pub fn hold_timeout(&mut self, r: &'static Repository, path: &[u8], flags: u32, timeout_ms: i64) -> i32 {
        self.hold_timeout_mode(r, path, flags, timeout_ms, 0o666)
    }

    pub fn hold_mode(&mut self, r: &'static Repository, path: &[u8], flags: u32, mode: u32) -> i32 {
        self.hold_timeout_mode(r, path, flags, 0, mode)
    }

    pub fn hold(&mut self, r: &'static Repository, path: &[u8], flags: u32) -> i32 {
        self.hold_timeout_mode(r, path, flags, 0, 0o666)
    }

    pub fn is_locked(&self) -> bool {
        self.tempfile.is_some()
    }

    /// `lk->tempfile`
    pub(crate) fn temp(&mut self) -> &mut Tempfile {
        self.tempfile.as_mut().unwrap_or_else(|| BUG!("lock file is not held"))
    }

    pub fn fdopen(&mut self) -> &mut Stream {
        self.temp().fdopen()
    }

    pub fn fp(&mut self) -> Option<&mut Stream> {
        self.temp().fp()
    }

    pub fn fd(&self) -> i32 {
        self.tempfile.as_ref().unwrap_or_else(|| BUG!("lock file is not held")).fd()
    }

    /// Path of the lock file itself.
    pub fn path(&self) -> &[u8] {
        self.tempfile.as_ref().unwrap_or_else(|| BUG!("lock file is not held")).path()
    }

    /// Path of the file being protected.
    pub fn locked_path(&self) -> Vec<u8> {
        match self.path().strip_suffix(LOCK_SUFFIX) {
            Some(p) if !p.is_empty() => p.to_vec(),
            _ => BUG!("get_locked_file_path() called for malformed lock object"),
        }
    }

    pub fn close(&mut self) -> bool {
        self.tempfile.as_mut().is_none_or(Tempfile::close)
    }

    #[cfg(kani)]
    pub(crate) fn held_for_proof(tempfile: Tempfile) -> Self {
        Self { tempfile: Some(tempfile), pid_tempfile: None }
    }

    pub fn reopen(&mut self) -> i32 {
        self.temp().reopen()
    }

    /// Moves the lock file to an arbitrary path. The lock is gone afterwards,
    /// also on failure, for which `errno` is set.
    pub fn commit_to(&mut self, path: &[u8]) -> bool {
        let mut t = self.tempfile.take().unwrap_or_else(|| BUG!("lock file is not held"));
        t.rename(path)
    }

    pub fn commit(&mut self) -> bool {
        let dest = self.locked_path();
        if let Some(mut p) = self.pid_tempfile.take() {
            p.delete();
        }
        self.commit_to(&dest)
    }

    /// Releases the lock without changing the file. No-op if not locked.
    pub fn rollback(&mut self) -> bool {
        if let Some(mut p) = self.pid_tempfile.take() {
            p.delete();
        }
        self.tempfile.take().is_none_or(|mut t| t.delete())
    }
}
