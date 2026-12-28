//! Temporary files that are removed at exit or on a fatal signal.
//! Ported from tempfile.c.

use crate::abspath::absolute_path;
use crate::path::adjust_shared_perm;
use crate::repository::Repository;
use crate::stdio::{self, Stream};
use crate::usage::{b, errno, set_errno};
use crate::wrapper::*;
use crate::{sigchain, strbuf};
use std::ffi::{CString, c_char};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, Ordering::SeqCst};
use std::sync::{Mutex, Once};

/// List entry visible to the signal handler. Nodes are never freed, so the
/// handler can walk the list at any time; inactive nodes are reused. A node is
/// active while `filename` is set.
struct Node {
    next: AtomicPtr<Node>,
    filename: AtomicPtr<c_char>,
    directory: AtomicPtr<c_char>,
    fd: AtomicI32,
    owner: AtomicI32,
}

static LIST: AtomicPtr<Node> = AtomicPtr::new(null_mut());
static FREE: Mutex<Vec<&'static Node>> = Mutex::new(Vec::new());
/// Set for good once a handler starts; names are leaked from then on so that
/// the handler never reads freed memory.
static IN_SIGNAL: AtomicBool = AtomicBool::new(false);
static INIT: Once = Once::new();

pub struct Tempfile {
    node: Option<&'static Node>,
    fp: Option<Stream>,
    filename: Vec<u8>,
    directory: Option<Vec<u8>>,
}

fn getpid() -> i32 {
    // SAFETY: always succeeds.
    unsafe { libc::getpid() }
}

fn nodes() -> impl Iterator<Item = &'static Node> {
    let mut cur = LIST.load(SeqCst);
    std::iter::from_fn(move || {
        // SAFETY: list nodes are leaked boxes and therefore always valid.
        let node: &'static Node = unsafe { cur.as_ref()? };
        cur = node.next.load(SeqCst);
        Some(node)
    })
}

/// Async-signal-safe.
fn remove_tempfiles_in_signal() {
    #[cfg(kani)]
    use signal_proofs as libc;
    IN_SIGNAL.store(true, SeqCst);
    let me = getpid();
    for p in nodes() {
        let name = p.filename.load(SeqCst);
        if name.is_null() || p.owner.load(SeqCst) != me {
            continue;
        }
        let fd = p.fd.load(SeqCst);
        // SAFETY: only async-signal-safe calls; IN_SIGNAL keeps names alive.
        unsafe {
            if fd >= 0 {
                libc::close(fd);
            }
            libc::unlink(name);
            let dir = p.directory.load(SeqCst);
            if !dir.is_null() {
                libc::rmdir(dir);
            }
        }
    }
}

fn remove_tempfiles_on_exit() {
    let me = getpid();
    for p in nodes() {
        let name = p.filename.load(SeqCst);
        if name.is_null() || p.owner.load(SeqCst) != me {
            continue;
        }
        let fd = p.fd.load(SeqCst);
        if fd >= 0 {
            stdio::abandon(fd);
            close(fd);
        }
        // SAFETY: names stay valid while the node is active, and only this
        // thread is still running exit handlers.
        let text = |p: *mut c_char| unsafe { std::ffi::CStr::from_ptr(p) }.to_bytes().to_vec();
        unlink_or_warn(&text(name));
        let dir = p.directory.load(SeqCst);
        if !dir.is_null() {
            rmdir_or_warn(&text(dir));
        }
    }
}

extern "C" fn remove_tempfiles_on_signal(signo: i32) {
    crate::gettext::in_signal();
    remove_tempfiles_in_signal();
    sigchain::pop_and_raise(signo);
}

#[cfg(kani)]
mod signal_proofs;

macro_rules! interrupt {
    () => {
        #[cfg(kani)]
        signal_proofs::point();
    };
}

fn release_name(slot: &AtomicPtr<c_char>) {
    let old = slot.swap(null_mut(), SeqCst);
    #[cfg(kani)]
    signal_proofs::withdraw(old);
    interrupt!();
    // A handler sets IN_SIGNAL before loading the slot, so if the flag is
    // still clear here, any later handler sees the null stored above.
    if !old.is_null() && !IN_SIGNAL.load(SeqCst) {
        interrupt!();
        // SAFETY: created by CString::into_raw in activate().
        drop(unsafe { CString::from_raw(old) });
        interrupt!();
    }
}

fn take_unused() -> Option<&'static Node> {
    INIT.call_once(|| {
        sigchain::push_common(remove_tempfiles_on_signal);
        stdio::atexit(remove_tempfiles_on_exit);
    });
    interrupt!();
    FREE.lock().unwrap_or_else(|e| e.into_inner()).pop()
}

fn recycle(node: &'static Node) {
    FREE.lock().unwrap_or_else(|e| e.into_inner()).push(node);
}

fn activate(filename: Vec<u8>, directory: Option<Vec<u8>>, fd: i32) -> Tempfile {
    interrupt!();
    let recycled = take_unused();
    interrupt!();
    let node = recycled.unwrap_or_else(|| {
        let node: &'static mut Node = Box::leak(Box::new(Node {
            next: AtomicPtr::new(null_mut()),
            filename: AtomicPtr::new(null_mut()),
            directory: AtomicPtr::new(null_mut()),
            fd: AtomicI32::new(-1),
            owner: AtomicI32::new(0),
        }));
        let node: &'static Node = node;
        let raw = std::ptr::from_ref(node).cast_mut();
        interrupt!();
        let mut head = LIST.load(SeqCst);
        loop {
            interrupt!();
            node.next.store(head, SeqCst);
            interrupt!();
            match LIST.compare_exchange(head, raw, SeqCst, SeqCst) {
                Ok(_) => break,
                Err(h) => head = h,
            }
        }
        node
    });
    interrupt!();
    node.fd.store(fd, SeqCst);
    interrupt!();
    let owner = getpid();
    interrupt!();
    node.owner.store(owner, SeqCst);
    interrupt!();
    if let Some(dir) = &directory {
        let name = cstr(dir).into_raw();
        interrupt!();
        node.directory.store(name, SeqCst);
        interrupt!();
    }
    // Publishing the name activates the node, so it must come last.
    let name = cstr(&filename).into_raw();
    interrupt!();
    node.filename.store(name, SeqCst);
    #[cfg(kani)]
    signal_proofs::publish(name);
    interrupt!();
    Tempfile { node: Some(node), fp: None, filename, directory }
}

fn tmpdir() -> Vec<u8> {
    getenv("TMPDIR").unwrap_or_else(|| b"/tmp".to_vec())
}

/// Creates `path`, which must not exist. `errno` is meaningful on failure.
pub fn create_tempfile_mode(r: &'static Repository, path: &[u8], mode: u32) -> Option<Tempfile> {
    let filename = absolute_path(path);
    let flags = libc::O_RDWR | libc::O_CREAT | libc::O_EXCL;
    let mut fd = open(&filename, flags | libc::O_CLOEXEC, mode);
    if fd < 0 && errno() == libc::EINVAL {
        fd = open(&filename, flags, mode);
    }
    if fd < 0 {
        return None;
    }
    let mut t = activate(filename, None, fd);
    if adjust_shared_perm(r, &t.filename) != 0 {
        let saved = errno();
        error!("cannot fix permission bits on {}", b(&t.filename));
        t.delete();
        set_errno(saved);
        return None;
    }
    Some(t)
}

pub fn create_tempfile(r: &'static Repository, path: &[u8]) -> Option<Tempfile> {
    create_tempfile_mode(r, path, 0o666)
}

/// Registers an existing file for removal at exit; it counts as closed.
pub fn register_tempfile(path: &[u8]) -> Tempfile {
    activate(absolute_path(path), None, -1)
}

pub fn mks_tempfile_sm(template: &[u8], suffix_len: usize, mode: u32) -> Option<Tempfile> {
    let mut filename = absolute_path(template);
    let fd = git_mkstemps_mode(&mut filename, suffix_len, mode);
    (fd >= 0).then(|| activate(filename, None, fd))
}

pub fn mks_tempfile(template: &[u8]) -> Option<Tempfile> {
    mks_tempfile_sm(template, 0, 0o600)
}

/// Like `mks_tempfile_sm`, below `$TMPDIR`.
pub fn mks_tempfile_tsm(template: &[u8], suffix_len: usize, mode: u32) -> Option<Tempfile> {
    let mut filename = xstrfmt!("{}/{}", b(&tmpdir()), b(template));
    let fd = git_mkstemps_mode(&mut filename, suffix_len, mode);
    (fd >= 0).then(|| activate(filename, None, fd))
}

/// Creates `filename` in a new directory below `$TMPDIR`; both are removed.
pub fn mks_tempfile_dt(directory_template: &[u8], filename: &[u8]) -> Option<Tempfile> {
    if !directory_template.ends_with(b"XXXXXX") {
        set_errno(libc::EINVAL);
        return None;
    }
    let mut dir = xstrfmt!("{}/{}", b(&tmpdir()), b(directory_template));
    if !git_mkdtemp(&mut dir) {
        return None;
    }
    let mut path = dir.clone();
    strbuf::addf(&mut path, format_args!("/{}", b(filename)));
    let fd = open(&path, libc::O_CREAT | libc::O_EXCL | libc::O_RDWR, 0o600);
    if fd < 0 {
        let saved = errno();
        rmdir(&dir);
        set_errno(saved);
        return None;
    }
    Some(activate(path, Some(dir), fd))
}

pub fn xmks_tempfile_m(template: &[u8], mode: u32) -> Tempfile {
    let full = absolute_path(template);
    mks_tempfile_sm(&full, 0, mode).unwrap_or_else(|| die_errno!("Unable to create temporary file '{}'", b(&full)))
}

pub fn xmks_tempfile(template: &[u8]) -> Tempfile {
    xmks_tempfile_m(template, 0o600)
}

/// For `daemonize()`: hands active files of process `from` over to `to`.
pub fn reassign_tempfile_ownership(from: i32, to: i32) {
    for p in nodes() {
        if !p.filename.load(SeqCst).is_null() {
            let _ = p.owner.compare_exchange(from, to, SeqCst, SeqCst);
        }
    }
}

impl Tempfile {
    fn active(&self, what: &str) -> &'static Node {
        self.node.unwrap_or_else(|| BUG!("{} called for inactive object", what))
    }

    pub fn is_active(&self) -> bool {
        self.node.is_some()
    }

    pub fn path(&self) -> &[u8] {
        self.active("get_tempfile_path()");
        &self.filename
    }

    /// The descriptor, or -1 if the file is closed.
    pub fn fd(&self) -> i32 {
        self.active("get_tempfile_fd()").fd.load(SeqCst)
    }

    /// Associates a buffered writer with the descriptor.
    pub fn fdopen(&mut self) -> &mut Stream {
        let node = self.active("fdopen_tempfile()");
        if self.fp.is_some() {
            BUG!("fdopen_tempfile() called for open object");
        }
        self.fp.insert(Stream::from_fd(node.fd.load(SeqCst)))
    }

    pub fn fp(&mut self) -> Option<&mut Stream> {
        self.active("get_tempfile_fp()");
        self.fp.as_mut()
    }

    /// Returns false, with `errno` set, if writing or closing failed.
    pub fn close(&mut self) -> bool {
        let Some(node) = self.node else { return true };
        interrupt!();
        let fd = node.fd.swap(-1, SeqCst);
        interrupt!();
        if fd < 0 {
            return true;
        }
        match self.fp.take() {
            Some(fp) => {
                let failed = fp.error();
                let closed = fp.close();
                if failed && closed {
                    set_errno(libc::EIO);
                }
                !failed && closed
            }
            None => {
                let result = close(fd);
                interrupt!();
                result == 0
            }
        }
    }

    /// Reopens a closed file for writing, truncating it.
    pub fn reopen(&mut self) -> i32 {
        let node = self.active("reopen_tempfile");
        if node.fd.load(SeqCst) >= 0 {
            BUG!("reopen_tempfile called for an open object");
        }
        let fd = open(&self.filename, libc::O_WRONLY | libc::O_TRUNC, 0);
        node.fd.store(fd, SeqCst);
        fd
    }

    /// Closes the file and moves it to `path`; on failure it is deleted and
    /// `errno` is kept.
    pub fn rename(&mut self, path: &[u8]) -> bool {
        self.active("rename_tempfile");
        if !self.close() {
            let saved = errno();
            self.delete();
            set_errno(saved);
            return false;
        }
        if rename(&self.filename, path) != 0 {
            let saved = errno();
            self.delete();
            set_errno(saved);
            return false;
        }
        self.deactivate();
        true
    }

    /// Closes and removes the file. No-op if it is no longer active.
    pub fn delete(&mut self) -> bool {
        if self.node.is_none() {
            return true;
        }
        let mut ok = self.close();
        ok &= unlink_or_warn(&self.filename) == 0;
        interrupt!();
        if let Some(dir) = &self.directory {
            ok &= rmdir_or_warn(dir) == 0;
            interrupt!();
        }
        self.deactivate();
        ok
    }

    fn deactivate(&mut self) {
        if let Some(node) = self.node.take() {
            release_name(&node.filename);
            release_name(&node.directory);
            interrupt!();
            node.owner.store(0, SeqCst);
            interrupt!();
            recycle(node);
            interrupt!();
        }
    }
}

/// Dropping an active handle keeps the file until exit, like losing the
/// pointer does upstream, but the descriptor must not outlive its owner.
impl Drop for Tempfile {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(kani)]
mod proofs;

#[cfg(kani)]
#[allow(dead_code, reason = "effects named by Kani stubs")]
pub(crate) mod publication {
    use super::*;
    use std::sync::atomic::AtomicU8;

    // One held, unbuffered file. Signal-list bookkeeping is outside the trace.
    const FD: i32 = 7;
    static NODE: Node = Node {
        next: AtomicPtr::new(null_mut()),
        filename: AtomicPtr::new(null_mut()),
        directory: AtomicPtr::new(null_mut()),
        fd: AtomicI32::new(FD),
        owner: AtomicI32::new(1),
    };
    static PHASE: AtomicU8 = AtomicU8::new(0);
    static SHARED: AtomicBool = AtomicBool::new(false);
    static FAIL: AtomicBool = AtomicBool::new(false);

    static SEALED: AtomicBool = AtomicBool::new(false);
    static CLOSE_OK: AtomicBool = AtomicBool::new(false);

    pub fn start(shared: bool, close_ok: bool, fail: bool) -> Tempfile {
        CLOSE_OK.store(close_ok, SeqCst);
        SHARED.store(shared, SeqCst);
        FAIL.store(fail, SeqCst);
        Tempfile { node: Some(&NODE), fp: None, filename: source().to_vec(), directory: None }
    }

    fn source() -> &'static [u8] {
        if SHARED.load(SeqCst) { b"sharedindex_123456" } else { b"index.lock" }
    }

    pub fn sealed() {
        assert!(NODE.fd.load(SeqCst) == FD && !SEALED.swap(true, SeqCst), "finalize open temporary once");
    }
    pub fn close(fd: i32) -> i32 {
        assert!(fd == FD && NODE.fd.load(SeqCst) == -1 && phase() == 0, "close held descriptor");
        if !CLOSE_OK.load(SeqCst) {
            return -1;
        }
        // A rollback may also close an unfinished file. It must not become publishable.
        if SEALED.load(SeqCst) {
            PHASE.store(1, SeqCst);
        }
        0
    }
    pub fn phase() -> u8 {
        PHASE.load(SeqCst)
    }
    pub fn deactivate(t: &mut Tempfile) {
        t.node = None;
    }
    pub fn errno() -> i32 {
        libc::EIO
    }
    pub fn set_errno(_: i32) {}
    pub fn rename(from: &[u8], to: &[u8]) -> i32 {
        assert!(phase() == 1 && from == source(), "rename complete source only");
        let target: &[u8] = if SHARED.load(SeqCst) { b"sharedindex.a" } else { b"index" };
        assert!(to == target, "rename to protected target");
        if FAIL.load(SeqCst) {
            PHASE.store(2, SeqCst);
            -1
        } else {
            PHASE.store(3, SeqCst);
            0
        }
    }
    pub fn no_directory(_: &[u8]) -> i32 {
        panic!("unexpected directory removal")
    }
    pub fn unlink(path: &[u8]) -> i32 {
        assert!(NODE.fd.load(SeqCst) == -1 && path == source() && phase() < 3, "unlink temporary only");
        PHASE.store(4, SeqCst);
        if kani::any() { -1 } else { 0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_write_rename_delete() {
        let mut t = mks_tempfile_dt(b"ori-tempfile-XXXXXX", b"name").unwrap();
        let path = t.path().to_vec();
        t.fdopen().write(b"hello");
        assert!(t.close());
        assert_eq!(std::fs::read(std::str::from_utf8(&path).unwrap()).unwrap(), b"hello");
        assert!(t.reopen() >= 0);
        assert!(t.delete());
        assert!(!t.is_active());
        assert!(lstat(&path).is_none());
        assert!(lstat(&path[..path.len() - 5]).is_none());

        let mut a = mks_tempfile_tsm(b"ori-XXXXXX.txt", 4, 0o600).unwrap();
        let dest = [a.path(), b".renamed"].concat();
        assert!(a.path().ends_with(b".txt"));
        assert!(a.rename(&dest));
        assert_eq!(unlink(&dest), 0);
    }
}
