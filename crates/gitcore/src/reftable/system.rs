// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

//! The interface between the reftable library and its surroundings. Ported from
//! system.c, system.h and reftable-system.h.
//!
//! Upstream builds temporary files and locks on tempfile.c and lockfile.c. The
//! parts needed here are implemented locally, with the same guarantee: files
//! that are still active are removed on [`crate::stdio::exit`] and on the
//! signals handled by `sigchain_push_common()`. What depends on the repository
//! configuration comes in through [`Hooks`].

use super::error::{Error, Result};
use crate::mmap::Mmap;
/// In proofs, functions that stand for those of zlib.
#[cfg(kani)]
use crate::proofs::libz_sys;
use crate::usage::{b, errno, set_errno};
use crate::{sigchain, stdio, wrapper};
use std::ffi::{CString, c_char};
use std::mem::MaybeUninit;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, Ordering::SeqCst};
use std::sync::{Mutex, Once, OnceLock};
use std::time::Instant;

/// Configuration-dependent behaviour that upstream reaches through globals.
#[derive(Clone, Copy)]
pub struct Hooks {
    /// `fsync_component(FSYNC_COMPONENT_REFERENCE, fd)`: negative on error.
    pub fsync: fn(i32) -> i32,
    /// `adjust_shared_perm(the_repository, path)`: nonzero, with errno set, on
    /// error.
    pub adjust_shared_perm: fn(&[u8]) -> i32,
    /// `lockfile_pid_enabled`, i.e. core.lockfilePid.
    pub lockfile_pid: bool,
}

impl Hooks {
    /// Used until [`set_hooks`] is called: always syncs, no shared permissions,
    /// no PID files.
    pub const DEFAULT: Hooks = Hooks { fsync: default_fsync, adjust_shared_perm: |_| 0, lockfile_pid: false };
}

fn default_fsync(fd: i32) -> i32 {
    #[cfg(test)]
    {
        // Unit tests count the calls instead of waiting for the disk.
        let _ = fd;
        FSYNCS.with(|n| n.set(n.get() + 1));
        0
    }
    #[cfg(not(test))]
    wrapper::git_fsync(fd, wrapper::FsyncAction::HardwareFlush)
}

#[cfg(test)]
thread_local! {
    pub(super) static FSYNCS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

static HOOKS: Mutex<Hooks> = Mutex::new(Hooks::DEFAULT);

pub fn set_hooks(hooks: Hooks) {
    *HOOKS.lock().unwrap_or_else(|e| e.into_inner()) = hooks;
}

fn hooks() -> Hooks {
    *HOOKS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Returns a random 32-bit integer.
pub(super) fn rand() -> u32 {
    wrapper::git_rand()
}

/// Reports the time in milliseconds.
pub(super) fn time_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

pub(super) fn fsync(fd: i32) -> Result<()> {
    if (hooks().fsync)(fd) < 0 { Err(Error::Io) } else { Ok(()) }
}

/// `reftable_write_data()`.
pub(super) fn write_data(fd: i32, data: &[u8]) -> Result<()> {
    if wrapper::write_in_full(fd, data) { Ok(()) } else { Err(Error::Io) }
}

pub(super) fn chmod(path: &[u8], mode: u32) -> Result<()> {
    if wrapper::chmod(path, mode) < 0 { Err(Error::Io) } else { Ok(()) }
}

/// A file descriptor that is closed on drop.
pub(super) struct Fd(i32);

impl Fd {
    /// Opens `path` for reading.
    pub fn open(path: &[u8]) -> Option<Fd> {
        let fd = wrapper::open(path, libc::O_RDONLY, 0);
        // Not then_some(), whose dropped argument would clobber errno.
        (fd >= 0).then(|| Fd(fd))
    }

    /// The device and inode number, if known.
    pub fn file_id(&self) -> Option<(u64, u64)> {
        wrapper::fstat(self.0).map(|st| file_id(&st)).filter(|&(dev, ino)| dev != 0 && ino != 0)
    }

    /// Reads the whole file, as `fd_read_lines()` does.
    pub fn read_all(&self) -> Result<Vec<u8>> {
        // SAFETY: lseek has no memory effects.
        let size = unsafe { libc::lseek(self.0, 0, libc::SEEK_END) };
        // SAFETY: as above.
        if size < 0 || unsafe { libc::lseek(self.0, 0, libc::SEEK_SET) } < 0 {
            return Err(Error::Io);
        }
        let mut buf = super::basics::try_zeroed(usize::try_from(size).map_err(|_| Error::OutOfMemory)?)?;
        if wrapper::read_in_full(self.0, &mut buf) != buf.len() as isize {
            return Err(Error::Io);
        }
        Ok(buf)
    }
}

impl Drop for Fd {
    fn drop(&mut self) {
        wrapper::close(self.0);
    }
}

#[allow(clippy::unnecessary_cast)] // The types differ between platforms.
pub(super) fn file_id(st: &libc::stat) -> (u64, u64) {
    (st.st_dev as u64, st.st_ino as u64)
}

/// `strtoull()` with base 16, as a parser: returns what follows the number, or
/// `None` if errno was set.
pub(super) fn strtoull_hex(s: &[u8]) -> Option<&[u8]> {
    let c = wrapper::cstr(s);
    let mut end: *mut c_char = ptr::null_mut();
    set_errno(0);
    // SAFETY: `c` is NUL-terminated and outlives the call; `end` is valid.
    unsafe { libc::strtoull(c.as_ptr(), &mut end, 16) };
    if errno() != 0 {
        return None;
    }
    // SAFETY: strtoull() points `end` into the string it was given.
    let consumed = unsafe { end.offset_from(c.as_ptr()) } as usize;
    Some(&s[consumed..c.as_bytes().len()])
}

/// Maps the named file into memory.
pub(super) fn mmap_file(name: &[u8]) -> Result<Mmap> {
    let fd = Fd::open(name).ok_or_else(|| if errno() == libc::ENOENT { Error::NotExist } else { Error::General })?;
    let st = wrapper::fstat(fd.0).ok_or(Error::Io)?;
    let size = usize::try_from(st.st_size).map_err(|_| Error::Io)?;
    Mmap::map(fd.0, 0, size).ok_or(Error::Io)
}

// Registry of active files.
//
// The list is append-only and its entries are never freed, so that a signal
// handler can walk it at any time; entries are reused. A file is active while
// `path` is set.

struct Entry {
    path: AtomicPtr<c_char>,
    fd: AtomicI32,
    /// The PID that created the file. This prevents a forked process from
    /// deleting a temporary file created by its parent.
    owner: AtomicI32,
    claimed: AtomicBool,
    next: AtomicPtr<Entry>,
}

static ENTRIES: AtomicPtr<Entry> = AtomicPtr::new(ptr::null_mut());
static IN_SIGNAL_HANDLER: AtomicBool = AtomicBool::new(false);

fn entries() -> impl Iterator<Item = &'static Entry> {
    // SAFETY: entries are leaked allocations and published fully initialised.
    let get = |p: &AtomicPtr<Entry>| unsafe { p.load(SeqCst).as_ref() };
    std::iter::successors(get(&ENTRIES), move |e| get(&e.next))
}

/// `remove_tempfiles()`. Async-signal-safe if `in_signal_handler` is set.
fn remove_active(in_signal_handler: bool) {
    // SAFETY: getpid is always safe.
    let me = unsafe { libc::getpid() };
    for e in entries() {
        let path = e.path.load(SeqCst);
        if path.is_null() || e.owner.load(SeqCst) != me {
            continue;
        }
        let fd = e.fd.load(SeqCst);
        if fd >= 0 {
            wrapper::close(fd);
        }
        if in_signal_handler {
            // SAFETY: `Entry::deactivate` does not free a path that a signal
            // handler may have loaded.
            unsafe { libc::unlink(path) };
        } else {
            // SAFETY: at exit, no other thread deactivates files anymore.
            let path = unsafe { std::ffi::CStr::from_ptr(path) };
            wrapper::unlink_or_warn(path.to_bytes());
        }
    }
}

extern "C" fn remove_on_signal(sig: i32) {
    IN_SIGNAL_HANDLER.store(true, SeqCst);
    remove_active(true);
    sigchain::pop_and_raise(sig);
}

fn install_cleanup() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        sigchain::push_common(remove_on_signal);
        stdio::atexit(|| remove_active(false));
    });
}

impl Entry {
    /// `activate_tempfile()`.
    fn activate(path: &[u8], fd: i32) -> &'static Entry {
        install_cleanup();
        let entry = entries().find(|e| e.claimed.compare_exchange(false, true, SeqCst, SeqCst).is_ok());
        let entry = entry.unwrap_or_else(|| {
            let e: &'static Entry = Box::leak(Box::new(Entry {
                path: AtomicPtr::new(ptr::null_mut()),
                fd: AtomicI32::new(-1),
                owner: AtomicI32::new(0),
                claimed: AtomicBool::new(true),
                next: AtomicPtr::new(ENTRIES.load(SeqCst)),
            }));
            let this = ptr::from_ref(e).cast_mut();
            while let Err(head) = ENTRIES.compare_exchange(e.next.load(SeqCst), this, SeqCst, SeqCst) {
                e.next.store(head, SeqCst);
            }
            e
        });
        entry.fd.store(fd, SeqCst);
        // SAFETY: getpid is always safe.
        entry.owner.store(unsafe { libc::getpid() }, SeqCst);
        entry.path.store(wrapper::cstr(path).into_raw(), SeqCst);
        entry
    }

    fn deactivate(&self) {
        let path = self.path.swap(ptr::null_mut(), SeqCst);
        // If no handler has started yet, one that starts from now on finds the
        // null pointer. Otherwise it may be using the path, so leak it.
        if !path.is_null() && !IN_SIGNAL_HANDLER.load(SeqCst) {
            // SAFETY: `path` came from `CString::into_raw` and is unreachable.
            drop(unsafe { CString::from_raw(path) });
        }
        self.claimed.store(false, SeqCst);
    }
}

/// `strbuf_add_absolute_path()`: a relative path would break with chdir().
fn absolute_path(path: &[u8]) -> Vec<u8> {
    if path.starts_with(b"/") {
        return path.to_vec();
    }
    let mut p = wrapper::xgetcwd();
    if !p.ends_with(b"/") {
        p.push(b'/');
    }
    p.extend_from_slice(path);
    p
}

/// An active `struct tempfile`. Deleted on drop.
struct ActiveFile {
    /// Unset once the file has been deleted or renamed.
    entry: Option<&'static Entry>,
    path: Vec<u8>,
    fd: i32,
}

impl ActiveFile {
    fn new(path: Vec<u8>, fd: i32) -> ActiveFile {
        ActiveFile { entry: Some(Entry::activate(&path, fd)), path, fd }
    }

    /// `close_tempfile_gently()`.
    fn close(&mut self) -> bool {
        if self.fd < 0 {
            return true;
        }
        let fd = std::mem::replace(&mut self.fd, -1);
        if let Some(entry) = self.entry {
            entry.fd.store(-1, SeqCst);
        }
        wrapper::close(fd) == 0
    }

    /// `delete_tempfile()`.
    fn delete(mut self) -> bool {
        self.remove()
    }

    fn remove(&mut self) -> bool {
        let closed = self.close();
        let Some(entry) = self.entry.take() else { return closed };
        let removed = wrapper::unlink_or_warn(&self.path) == 0;
        entry.deactivate();
        closed && removed
    }

    /// `rename_tempfile()`: the file is deleted if this fails.
    fn rename(mut self, to: &[u8]) -> bool {
        if !self.close() || wrapper::rename(&self.path, to) != 0 {
            let saved = errno();
            self.delete();
            set_errno(saved);
            return false;
        }
        if let Some(entry) = self.entry.take() {
            entry.deactivate();
        }
        true
    }
}

impl Drop for ActiveFile {
    fn drop(&mut self) {
        self.remove();
    }
}

#[cfg(kani)]
#[allow(dead_code, reason = "effects named by Kani stubs")]
mod publication {
    use super::*;
    use std::sync::atomic::AtomicU8;

    static ENTRY: Entry = Entry {
        path: AtomicPtr::new(ptr::null_mut()),
        fd: AtomicI32::new(7),
        owner: AtomicI32::new(1),
        claimed: AtomicBool::new(true),
        next: AtomicPtr::new(ptr::null_mut()),
    };
    static PHASE: AtomicU8 = AtomicU8::new(0);
    static FAIL: AtomicU8 = AtomicU8::new(0);

    fn write(fd: i32, bytes: &[u8]) -> bool {
        assert!(fd == 7 && bytes == b"a.ref\n" && PHASE.swap(1, SeqCst) == 0, "write lock only");
        FAIL.load(SeqCst) != 1
    }
    fn sync(fd: i32) -> Result<()> {
        assert!(fd == 7 && PHASE.swap(2, SeqCst) == 1 && FAIL.load(SeqCst) != 1, "sync written lock");
        if FAIL.load(SeqCst) == 2 { Err(Error::Io) } else { Ok(()) }
    }
    fn close(fd: i32) -> i32 {
        assert!(fd == 7 && ENTRY.fd.load(SeqCst) == -1 && PHASE.swap(3, SeqCst) < 3, "close lock once");
        if FAIL.load(SeqCst) == 3 { -1 } else { 0 }
    }
    fn rename(from: &[u8], to: &[u8]) -> i32 {
        assert!(from == b"tables.list.lock" && to == b"tables.list", "replace list only from lock");
        assert!(PHASE.swap(4, SeqCst) == 3 && !(1..=3).contains(&FAIL.load(SeqCst)), "rename after close");
        if FAIL.load(SeqCst) == 4 { -1 } else { 0 }
    }
    fn unlink(path: &[u8]) -> i32 {
        assert!(path == b"tables.list.lock" && (1..=4).contains(&FAIL.load(SeqCst)), "only failed lock removed");
        assert!((3..=4).contains(&PHASE.swap(5, SeqCst)));
        if kani::any() { -1 } else { 0 }
    }
    #[kani::proof]
    #[kani::unwind(20)]
    #[kani::stub(crate::wrapper::write_in_full, write)]
    #[kani::stub(crate::reftable::system::fsync, sync)]
    #[kani::stub(crate::wrapper::close, close)]
    #[kani::stub(crate::wrapper::rename, rename)]
    #[kani::stub(crate::wrapper::unlink_or_warn, unlink)]
    #[kani::stub(crate::usage::errno, crate::tempfile::publication::errno)]
    #[kani::stub(crate::usage::set_errno, crate::tempfile::publication::set_errno)]
    fn s10_names() {
        let fail: u8 = kani::any();
        FAIL.store(fail, SeqCst);
        let file = ActiveFile { entry: Some(&ENTRY), path: b"tables.list.lock".to_vec(), fd: 7 };
        let mut lock = Flock(Some(LockFile { file, pid_file: None }));
        let mut attempted = false;
        let result = crate::reftable::stack::write_list(&mut lock, b"a.ref\n", || attempted = true);
        assert!(attempted == (fail != 1 && fail != 2));
        let _ = lock.release();
        assert!(result.is_ok() == !(1..=4).contains(&fail));
        assert!(PHASE.load(SeqCst) == if result.is_ok() { 4 } else { 5 });
        kani::cover!(true, "the end is reached");
    }
}

fn check(ok: bool) -> Result<()> {
    if ok { Ok(()) } else { Err(Error::Io) }
}

/// A temporary file, deleted on drop unless it has been renamed.
#[derive(Default)]
pub(super) struct TmpFile(Option<ActiveFile>);

impl TmpFile {
    /// Creates a temporary file from a pattern similar to how mkstemp(3p)
    /// would.
    pub fn from_pattern(pattern: &[u8]) -> Result<TmpFile> {
        let mut path = absolute_path(pattern);
        let fd = wrapper::git_mkstemps_mode(&mut path, 0, 0o600);
        if fd < 0 {
            return Err(Error::Io);
        }
        Ok(TmpFile(Some(ActiveFile::new(path, fd))))
    }

    pub fn path(&self) -> &[u8] {
        self.0.as_ref().map_or(&[], |f| &f.path)
    }

    pub fn fd(&self) -> i32 {
        self.0.as_ref().map_or(-1, |f| f.fd)
    }

    /// Closes the file descriptor without removing the file. This is a no-op in
    /// case the file has already been closed beforehand.
    pub fn close(&mut self) -> Result<()> {
        check(self.0.as_mut().is_none_or(ActiveFile::close))
    }

    /// Renames the file, which must be active, and deactivates it.
    pub fn rename(&mut self, path: &[u8]) -> Result<()> {
        check(self.0.take().ok_or(Error::Api)?.rename(path))
    }
}

struct LockFile {
    file: ActiveFile,
    pid_file: Option<ActiveFile>,
}

/// A file lock, released on drop unless it has been committed.
#[derive(Default)]
pub(super) struct Flock(Option<LockFile>);

const LOCK_SUFFIX: &[u8] = b".lock";
const LOCK_PID_SUFFIX: &[u8] = b"~pid.lock";

fn create_lock_pid_file(target: &[u8]) -> Option<ActiveFile> {
    let pid_path = absolute_path(&[target, LOCK_PID_SUFFIX].concat());
    let fd = wrapper::open(&pid_path, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL, 0o666);
    if fd < 0 {
        return None;
    }
    let ok = wrapper::write_in_full(fd, format!("pid {}\n", std::process::id()).as_bytes());
    if !ok {
        warning_errno!("could not write lock pid file '{}'", b(&pid_path));
    }
    wrapper::close(fd);
    if !ok {
        wrapper::unlink(&pid_path);
        return None;
    }
    Some(ActiveFile::new(pid_path, -1))
}

/// `lock_file()`. Fails with errno set.
fn lock_file(target: &[u8]) -> Option<LockFile> {
    let hooks = hooks();
    let path = absolute_path(&[target, LOCK_SUFFIX].concat());
    let fd = wrapper::open(&path, libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC, 0o666);
    if fd < 0 {
        return None;
    }
    let file = ActiveFile::new(path, fd);
    if (hooks.adjust_shared_perm)(&file.path) != 0 {
        let saved = errno();
        error!("cannot fix permission bits on {}", b(&file.path));
        file.delete();
        set_errno(saved);
        return None;
    }
    let pid_file = if hooks.lockfile_pid { create_lock_pid_file(target) } else { None };
    Some(LockFile { file, pid_file })
}

/// `lock_file_timeout()`: retries with quadratic backoff for at least
/// `timeout_ms` milliseconds.
fn lock_file_timeout(target: &[u8], timeout_ms: i64) -> Option<LockFile> {
    const INITIAL_BACKOFF_MS: i64 = 1;
    const BACKOFF_MAX_MULTIPLIER: i64 = 1000;

    if timeout_ms == 0 {
        return lock_file(target);
    }

    let mut n = 1;
    let mut multiplier = 1;
    let mut remaining_ms = timeout_ms.max(0);
    loop {
        if let Some(lock) = lock_file(target) {
            return Some(lock);
        }
        if errno() != libc::EEXIST || (timeout_ms > 0 && remaining_ms <= 0) {
            return None;
        }

        let backoff_ms = multiplier * INITIAL_BACKOFF_MS;
        // Back off for between 0.75*backoff_ms and 1.25*backoff_ms.
        let wait_ms = (750 + i64::from(rand() % 500)) * backoff_ms / 1000;
        wrapper::sleep_millisec(wait_ms as i32);
        remaining_ms -= wait_ms;

        // Recursion: (n+1)^2 = n^2 + 2n + 1
        multiplier += 2 * n + 1;
        if multiplier > BACKOFF_MAX_MULTIPLIER {
            multiplier = BACKOFF_MAX_MULTIPLIER;
        } else {
            n += 1;
        }
    }
}

impl Flock {
    /// Acquires the lock for the given target path by exclusively creating a
    /// file with ".lock" appended to it. If that lock exists, waits up to
    /// `timeout_ms`; 0 does not wait, a negative value blocks indefinitely.
    pub fn acquire(target: &[u8], timeout_ms: i64) -> Result<Flock> {
        match lock_file_timeout(target, timeout_ms) {
            Some(lock) => Ok(Flock(Some(lock))),
            None if errno() == libc::EEXIST => Err(Error::Lock),
            None => Err(Error::Io),
        }
    }

    pub fn path(&self) -> &[u8] {
        self.0.as_ref().map_or(&[], |l| &l.file.path)
    }

    pub fn fd(&self) -> i32 {
        self.0.as_ref().map_or(-1, |l| l.file.fd)
    }

    /// Closes the file descriptor without removing the lock itself.
    pub fn close(&mut self) -> Result<()> {
        check(self.0.as_mut().ok_or(Error::Api)?.file.close())
    }

    /// Releases the lock by unlinking the lockfile. This is a no-op in case the
    /// lock has already been released or committed beforehand.
    pub fn release(&mut self) -> Result<()> {
        let Some(LockFile { file, pid_file }) = self.0.take() else { return Ok(()) };
        pid_file.map(ActiveFile::delete);
        check(file.delete())
    }

    /// Commits the lock by renaming the lockfile into place.
    pub fn commit(&mut self) -> Result<()> {
        let LockFile { file, pid_file } = self.0.take().ok_or(Error::Api)?;
        pid_file.map(ActiveFile::delete);
        let target = file.path[..file.path.len() - LOCK_SUFFIX.len()].to_vec();
        check(file.rename(&target))
    }

    /// The path that this locks.
    pub fn target(&self) -> &[u8] {
        let path = self.path();
        path.strip_suffix(LOCK_SUFFIX).unwrap_or(path)
    }
}

/// zlib's running CRC-32 of `data`.
pub(super) fn crc32(data: &[u8]) -> u32 {
    // SAFETY: the pointer and length describe `data`; callers pass footers.
    unsafe { libz_sys::crc32(0, data.as_ptr(), data.len() as u32) as u32 }
}

/// zlib refers to the stream by address, so it must not move.
type ZStream = Box<MaybeUninit<libz_sys::z_stream>>;

const Z_STREAM_SIZE: i32 = size_of::<libz_sys::z_stream>() as i32;

/// A reusable deflate stream with the highest compression level.
pub(super) struct Deflate(ZStream);

impl Deflate {
    pub fn new() -> Result<Deflate> {
        let mut s: ZStream = Box::new(MaybeUninit::zeroed());
        // SAFETY: a zeroed stream selects the default allocator, which is what
        // C code passes; the version and size are those of the linked zlib.
        let ret = unsafe { libz_sys::deflateInit_(s.as_mut_ptr(), 9, libz_sys::zlibVersion(), Z_STREAM_SIZE) };
        if ret == libz_sys::Z_OK { Ok(Deflate(s)) } else { Err(Error::Zlib) }
    }

    /// Compresses `src` in a single step, replacing the contents of `out`.
    pub fn compress(&mut self, src: &[u8], out: &mut Vec<u8>) -> Result<()> {
        let src_len = u32::try_from(src.len()).map_err(|_| Error::Zlib)?;
        let s = self.0.as_mut_ptr();
        // SAFETY: `s` was initialised by deflateInit_(). The input and output
        // pointers describe `src` and `out`, which outlive the calls.
        unsafe {
            if libz_sys::deflateReset(s) != libz_sys::Z_OK {
                return Err(Error::Zlib);
            }
            // Precompute the upper bound of how many bytes the compressed data
            // may end up with. Combined with `Z_FINISH`, `deflate()` is
            // guaranteed to return `Z_STREAM_END`.
            let bound = u32::try_from(libz_sys::deflateBound(s, src_len.into())).map_err(|_| Error::Zlib)?;
            out.clear();
            out.resize(bound as usize, 0);
            (*s).next_out = out.as_mut_ptr();
            (*s).avail_out = bound;
            (*s).next_in = src.as_ptr().cast_mut();
            (*s).avail_in = src_len;
            if libz_sys::deflate(s, libz_sys::Z_FINISH) != libz_sys::Z_STREAM_END {
                return Err(Error::Zlib);
            }
            out.truncate((*s).total_out as usize);
        }
        Ok(())
    }
}

impl Drop for Deflate {
    fn drop(&mut self) {
        // SAFETY: the stream was initialised by deflateInit_().
        unsafe { libz_sys::deflateEnd(self.0.as_mut_ptr()) };
    }
}

/// A reusable inflate stream.
pub(super) struct Inflate(ZStream);

impl Inflate {
    pub fn new() -> Result<Inflate> {
        let mut s: ZStream = Box::new(MaybeUninit::zeroed());
        // SAFETY: as for `Deflate::new`.
        let ret = unsafe { libz_sys::inflateInit_(s.as_mut_ptr(), libz_sys::zlibVersion(), Z_STREAM_SIZE) };
        if ret == libz_sys::Z_OK { Ok(Inflate(s)) } else { Err(Error::Zlib) }
    }

    /// Inflates a complete stream at the start of `src` into `dst`. Returns the
    /// number of bytes read and written.
    pub fn inflate(&mut self, src: &[u8], dst: &mut [u8]) -> Result<(usize, usize)> {
        let src_len = u32::try_from(src.len()).map_err(|_| Error::Zlib)?;
        let dst_len = u32::try_from(dst.len()).map_err(|_| Error::Zlib)?;
        let s = self.0.as_mut_ptr();
        // SAFETY: `s` was initialised by inflateInit_(). The input and output
        // pointers describe `src` and `dst`, which outlive the calls.
        unsafe {
            if libz_sys::inflateReset(s) != libz_sys::Z_OK {
                return Err(Error::Zlib);
            }
            (*s).next_in = src.as_ptr().cast_mut();
            (*s).avail_in = src_len;
            (*s).next_out = dst.as_mut_ptr();
            (*s).avail_out = dst_len;
            // We know both input as well as output size. We can thus use
            // `Z_FINISH` here to instruct zlib to inflate the data in one go,
            // which is more efficient than using `Z_NO_FLUSH`.
            if libz_sys::inflate(s, libz_sys::Z_FINISH) != libz_sys::Z_STREAM_END {
                return Err(Error::Zlib);
            }
            Ok((src.len() - (*s).avail_in as usize, (*s).total_out as usize))
        }
    }
}

impl Drop for Inflate {
    fn drop(&mut self) {
        // SAFETY: the stream was initialised by inflateInit_().
        unsafe { libz_sys::inflateEnd(self.0.as_mut_ptr()) };
    }
}

/// Harnesses for functions that are private here, see proofs.rs.
#[cfg(kani)]
mod proofs {
    use super::*;
    use crate::proofs::any_memory;
    use crate::proofs::libz_sys::{SUMMED, any_msg, open, state_of};

    /// The most that a compressed block takes here.
    const ROOM: usize = 16;

    /// Any bound that there is room for, or one that does not fit into 32 bits.
    unsafe extern "C" fn any_bound(strm: libz_sys::z_streamp, _length: libz_sys::uLong) -> libz_sys::uLong {
        // SAFETY: Kani checks that the stream is live and has not moved.
        let state = unsafe { state_of(strm) };
        // SAFETY: the state is checked for null before use.
        assert!(!state.is_null() && unsafe { (*state).kind == libz_sys::Kind::Deflate }, "open deflater for bound");
        kani::any_where(|&bound| bound <= ROOM as u64 || bound > u32::MAX.into())
    }

    /// What earlier calls leave behind: their buffers may be gone.
    fn used_before(s: &mut ZStream) {
        let s = s.as_mut_ptr();
        // SAFETY: the stream is there.
        unsafe {
            assert!(!state_of(s).is_null(), "the stream is open");
            (*s).next_in = ptr::without_provenance_mut(kani::any());
            (*s).next_out = ptr::without_provenance_mut(kani::any());
            (*s).avail_in = kani::any();
            (*s).avail_out = kani::any();
            (*s).total_in = kani::any();
            (*s).total_out = kani::any();
            (*s).msg = any_msg();
        }
    }

    #[kani::proof]
    #[kani::unwind(18)]
    #[kani::stub(libz_sys::deflateBound, any_bound)]
    fn u06_reftable_deflate() {
        if let Ok(mut deflate) = Deflate::new() {
            used_before(&mut deflate.0);
            let mut out = Vec::with_capacity(kani::any_where(|&n| n <= 2 * ROOM));
            if kani::any() && out.capacity() > 0 {
                out.push(1);
            }
            let done = deflate.compress(any_memory(1 << 33), &mut out).is_ok();
            assert!(!done || out.len() <= ROOM, "within the bound");
            used_before(&mut deflate.0);
            // The value may move before it is dropped.
            drop(Box::new(deflate));
            kani::cover!(done && out.len() == ROOM, "compressed");
            kani::cover!(!done, "refused");
        }
        assert!(open() == 0, "ended once");
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    fn u06_reftable_inflate() {
        if let Ok(mut inflate) = Inflate::new() {
            used_before(&mut inflate.0);
            let (src, dst) = (any_memory(1 << 33), any_memory(1 << 33));
            let done = inflate.inflate(src, dst);
            if let Ok((read, written)) = done {
                assert!(read <= src.len() && written <= dst.len(), "within the buffers");
                kani::cover!(read > 1 << 30 && written > 1 << 30, "inflated");
            }
            used_before(&mut inflate.0);
            drop(Box::new(inflate));
            kani::cover!(done.is_err(), "refused");
        }
        assert!(open() == 0, "ended once");
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    fn u06_reftable_checksum() {
        let data = any_memory(1 << 33);
        // SAFETY: a harness has one thread.
        unsafe { SUMMED = data.as_ptr() };
        crc32(data);
        // SAFETY: as above.
        let end = unsafe { SUMMED };
        assert!(end == data.as_ptr().wrapping_add(data.len() % (1usize << 32)), "length modulo 2^32");
        kani::cover!(data.len() == 1 << 32 && end == data.as_ptr(), "zero at 2^32");
        kani::cover!(data.len() > u32::MAX as usize, "more than zlib takes at once");
        kani::cover!(true, "the end is reached");
    }
}

#[cfg(kani)]
mod mapping {
    use super::*;
    use crate::mmap::proofs::{mapped, request};

    static mut SIZE: Option<i64> = None;
    static mut CLOSED: bool = false;

    fn open(path: &[u8], flags: i32, mode: u32) -> i32 {
        assert!(path == b"t" && flags == libc::O_RDONLY && mode == 0);
        7
    }

    fn stat(fd: i32) -> Option<wrapper::Stat> {
        assert!(fd == 7);
        // SAFETY: one thread; a zeroed stat contains valid integer fields.
        unsafe {
            assert!(!CLOSED);
            let mut st: wrapper::Stat = std::mem::zeroed();
            st.st_size = SIZE?;
            Some(st)
        }
    }

    fn close(fd: i32) -> i32 {
        // SAFETY: one thread.
        unsafe {
            assert!(fd == 7 && !CLOSED);
            assert!(request() == SIZE.filter(|s| *s > 0).map(|s| (7, 0, s as usize)), "map entire file before close");
            CLOSED = true;
        }
        0
    }

    #[kani::proof]
    #[kani::unwind(4)]
    #[kani::stub(crate::wrapper::open, open)]
    #[kani::stub(crate::wrapper::fstat, stat)]
    #[kani::stub(crate::wrapper::close, close)]
    #[kani::stub(crate::mmap::mmap_limit_check, crate::mmap::proofs::limit_check)]
    fn u04_file() {
        let size: Option<i64> = kani::any();
        kani::assume(size <= Some(1 << 47));
        // SAFETY: one thread.
        unsafe {
            SIZE = size;
            crate::mmap::proofs::libc::USED = true;
        }
        let result = mmap_file(b"t");
        // SAFETY: one thread.
        assert!(unsafe { CLOSED }, "fd dropped before use");
        let len = size.and_then(|s| usize::try_from(s).ok());
        assert!(result.is_ok() == (len == Some(0) || mapped().is_some()));
        match result {
            Ok(map) => {
                assert!(Some(map.len()) == len);
                if !map.is_empty() {
                    let (base, count) = mapped().unwrap();
                    assert!(count == map.len() && map.as_ptr() == base.cast::<u8>());
                    let i: usize = kani::any();
                    if i < count {
                        // SAFETY: i is in the still-live mapping.
                        assert!(map[i] == unsafe { *base.cast::<u8>().add(i) });
                        kani::cover!(i > 1 << 40, "read after close");
                    }
                }
                kani::cover!(map.is_empty(), "empty file");
                drop(map);
            }
            Err(e) => {
                assert!(e == Error::Io);
                kani::cover!(size.is_none(), "stat failed");
                kani::cover!(size == Some(-1), "negative size");
                kani::cover!(size > Some(0), "mapping failed");
            }
        }
        assert!(mapped().is_none());
        kani::cover!(true, "the end is reached");
    }
}
