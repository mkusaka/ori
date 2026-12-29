//! Descriptor-only locks. One transition starting with a successful hold,
//! optionally closed. T3: close consumes the descriptor even on error;
//! failed unlink leaves the name, and failed rename changes neither name.
#![allow(dead_code, reason = "stubs named by attributes")]
use super::*;
use crate::lockfile::{LOCK_NO_DEREF, LockFile};
use crate::proofs::reporting;

const NAME: &[u8] = b"/x.lock";
static LIVE: AtomicI32 = AtomicI32::new(-1);
static PRESENT: AtomicBool = AtomicBool::new(false);
static MOVED: AtomicBool = AtomicBool::new(false);
static TRIED: AtomicBool = AtomicBool::new(false);
static REMOVED: AtomicBool = AtomicBool::new(false);
static BAD_CLOSE: AtomicBool = AtomicBool::new(false);
static ERR: AtomicI32 = AtomicI32::new(0);
static CALLS: AtomicI32 = AtomicI32::new(0);
static CREATED: AtomicBool = AtomicBool::new(false);
static PERM: AtomicBool = AtomicBool::new(false);

fn get_error() -> i32 {
    ERR.load(SeqCst)
}
fn put_error(e: i32) {
    ERR.store(e, SeqCst);
}
fn absolute(p: &[u8]) -> Vec<u8> {
    assert!(p == NAME, "constructed lock name");
    p.to_vec()
}
fn permissions(_: &'static Repository, p: &[u8]) -> i32 {
    assert!(p == NAME && PRESENT.load(SeqCst));
    let ok = kani::any();
    PERM.store(ok, SeqCst);
    if ok { 0 } else { -1 }
}
// Abstract the signal registry, not descriptor management.
fn register(filename: Vec<u8>, directory: Option<Vec<u8>>, fd: i32) -> Tempfile {
    assert!(filename == NAME && directory.is_none() && fd >= 0 && fd == LIVE.load(SeqCst));
    let node = Box::leak(Box::new(Node {
        next: AtomicPtr::new(null_mut()),
        filename: AtomicPtr::new(null_mut()),
        directory: AtomicPtr::new(null_mut()),
        fd: AtomicI32::new(fd),
        owner: AtomicI32::new(1),
    }));
    Tempfile { node: Some(node), fp: None, filename, directory }
}
fn unregister(t: &mut Tempfile) {
    assert!(t.fd() == -1);
    t.node = None;
}
fn acquire(path: &[u8], flags: i32, mode: u32) -> i32 {
    assert!(path == NAME && LIVE.load(SeqCst) == -1);
    let creating = mode != 0;
    if creating {
        let n = CALLS.fetch_add(1, SeqCst);
        let extra = if n == 0 {
            libc::O_CLOEXEC
        } else {
            assert!(n == 1 && get_error() == libc::EINVAL);
            0
        };
        assert!(mode == 0o666 && flags == (libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | extra), "exclusive creation");
        // M01: Fs::can_create(Name::Lock, file) requires an absent
        // name. An unsupported CLOEXEC may fail even before lookup.
        if PRESENT.load(SeqCst) {
            put_error(kani::any());
            return -1;
        }
    } else {
        assert!(PRESENT.load(SeqCst) && flags == (libc::O_WRONLY | libc::O_TRUNC), "reopen flags");
    }
    if kani::any() {
        put_error(kani::any());
        return -1;
    }
    if creating {
        PRESENT.store(true, SeqCst);
        CREATED.store(true, SeqCst);
    }
    let fd: i32 = kani::any_where(|x| *x >= 0);
    LIVE.store(fd, SeqCst);
    fd
}
fn consume(fd: i32) -> i32 {
    assert!(fd >= 0 && LIVE.swap(-1, SeqCst) == fd, "close once");
    let bad = kani::any();
    BAD_CLOSE.store(bad, SeqCst);
    if bad { -1 } else { 0 }
}
fn publish(from: &[u8], to: &[u8]) -> i32 {
    assert!(from == NAME && to == b"/x" && !TRIED.swap(true, SeqCst), "single rename to target");
    assert!(LIVE.load(SeqCst) == -1 && PRESENT.load(SeqCst));
    if kani::any() {
        return -1;
    }
    PRESENT.store(false, SeqCst);
    MOVED.store(true, SeqCst);
    0
}
fn remove(p: &[u8]) -> i32 {
    assert!(p == NAME && LIVE.load(SeqCst) == -1 && PRESENT.load(SeqCst) && !REMOVED.swap(true, SeqCst), "unlink once");
    if kani::any() {
        return -1;
    }
    PRESENT.store(false, SeqCst);
    0
}

// Repository::default constructs empty maps. Their seeds are never used by
// the lock; Kani cannot compile the thread-local initializer in std.
fn map_seeds() -> std::hash::RandomState {
    // SAFETY: RandomState in the pinned Kani toolchain is two u64s.
    unsafe { std::mem::transmute([0_u64; 2]) }
}

fn no_message(_: &[u8], _: i32) -> Vec<u8> {
    unreachable!("no error reporting flags")
}
fn no_pid(_: &[u8], _: u32) -> Option<Tempfile> {
    assert!(!crate::lockfile::LOCKFILE_PID_ENABLED.load(SeqCst));
    None
}
fn no_directory(_: &[u8]) -> i32 {
    unreachable!("lock file has no temporary directory")
}
fn no_link(_: &mut Vec<u8>) {
    unreachable!("LOCK_NO_DEREF")
}
fn no_delay() -> u32 {
    unreachable!("zero timeout")
}
pub(super) fn no_buffer(_: &Stream) -> bool {
    unreachable!("descriptor only")
}
pub(super) fn no_stream(_: &mut Stream) -> bool {
    unreachable!("descriptor only")
}

macro_rules! lock_proof {
    ($name:ident, $step:ident) => {
        reporting! {
            #[kani::stub(std::hash::RandomState::new, map_seeds)]
            #[kani::stub(crate::lockfile::unable_to_lock_message, no_message)]
            #[kani::stub(crate::lockfile::create_lock_pid_file, no_pid)]
            #[kani::stub(Stream::close_shared, no_stream)]
            #[kani::stub(Stream::error, no_buffer)]
            #[kani::stub(rmdir_or_warn, no_directory)]
            #[kani::stub(crate::lockfile::resolve_symlink, no_link)]
            #[kani::stub(crate::lockfile::jitter, no_delay)]
            #[kani::unwind(12)]
            #[kani::stub(absolute_path, absolute)]
            #[kani::stub(adjust_shared_perm, permissions)]
            #[kani::stub(activate, register)]
            #[kani::stub(Tempfile::deactivate, unregister)]
            #[kani::stub(open, acquire)]
            #[kani::stub(close, consume)]
            #[kani::stub(rename, publish)]
            #[kani::stub(unlink_or_warn, remove)]
            #[kani::stub(errno, get_error)]
            #[kani::stub(set_errno, put_error)]
            fn $name() {
                $step();
                kani::cover!(true, "the end is reached");
            }
        }
    };
}

lock_proof!(s01_lock_step, lock_step);
lock_proof!(s02_exclusive_hold, exclusive_hold);

fn link_target(path: &[u8]) -> Option<Vec<u8>> {
    if path == b"/a" {
        Some(vec![b'x'])
    } else {
        assert!(path == b"/x");
        None
    }
}

fn grant(_: &'static Repository, path: &[u8]) -> i32 {
    assert!(path == NAME);
    0
}

// The two holders never have live descriptors together. A single fd slot
// suffices, with a different number for each successful acquisition.
fn compete(path: &[u8], flags: i32, mode: u32) -> i32 {
    assert!(path == NAME && flags & libc::O_EXCL != 0 && mode == 0o666);
    let attempt = CALLS.fetch_add(1, SeqCst);
    if PRESENT.swap(true, SeqCst) {
        put_error(libc::EEXIST);
        return -1;
    }
    let fd = 3 + attempt;
    assert!(LIVE.swap(fd, SeqCst) == -1);
    fd
}

fn release_name(path: &[u8]) -> i32 {
    assert!(path == NAME && LIVE.load(SeqCst) == -1 && PRESENT.swap(false, SeqCst));
    0
}

reporting! {
    #[kani::stub(std::hash::RandomState::new, map_seeds)]
    #[kani::stub(crate::lockfile::unable_to_lock_message, no_message)]
    #[kani::stub(crate::lockfile::create_lock_pid_file, no_pid)]
    #[kani::stub(Stream::close_shared, no_stream)]
    #[kani::stub(Stream::error, no_buffer)]
    #[kani::stub(rmdir_or_warn, no_directory)]
    #[kani::stub(crate::strbuf::readlink, link_target)]
    #[kani::stub(crate::lockfile::jitter, no_delay)]
    #[kani::unwind(12)]
    #[kani::stub(absolute_path, absolute)]
    #[kani::stub(adjust_shared_perm, grant)]
    #[kani::stub(activate, register)]
    #[kani::stub(Tempfile::deactivate, unregister)]
    #[kani::stub(open, compete)]
    #[kani::stub(close, consume)]
    #[kani::stub(unlink_or_warn, release_name)]
    #[kani::stub(errno, get_error)]
    #[kani::stub(set_errno, put_error)]
    fn s02_handover() {
        let repo = Box::leak(Box::default());
        let mut first = LockFile::new();
        let mut second = LockFile::new();
        assert!(first.hold(repo, b"/a", 0) == 3);
        let closed = first.close();
        assert!(second.hold(repo, b"/x", 0) == -1, "closed lock excludes competitor");
        assert!(first.is_locked() && !second.is_locked());
        assert!(first.rollback() && !first.is_locked());
        assert!(second.hold(repo, b"/x", 0) == 5 && second.is_locked());
        second.rollback();
        assert!(!PRESENT.load(SeqCst) && LIVE.load(SeqCst) == -1);
        kani::cover!(closed);
        kani::cover!(!closed);
        kani::cover!(true, "the end is reached");
    }
}

fn exclusive_hold() {
    // M01 abstracts the existing holder by the directory entry, regardless
    // of its descriptor state. T3 denies creation even on the EINVAL retry.
    PRESENT.store(true, SeqCst);
    let mut other = LockFile::new();
    let fd = other.hold(Box::leak(Box::default()), b"/x", LOCK_NO_DEREF);
    assert!(CALLS.load(SeqCst) >= 1 && fd == -1 && !other.is_locked(), "existing holder excluded");
    drop(other);
    assert!(PRESENT.load(SeqCst) && !CREATED.load(SeqCst) && !REMOVED.load(SeqCst) && !TRIED.load(SeqCst));
    kani::cover!(CALLS.load(SeqCst) == 2, "exclusive retry");
}

fn lock_step() {
    let mut l = LockFile::new();
    let fd = l.hold(Box::leak(Box::default()), b"/x", LOCK_NO_DEREF);
    assert!(CALLS.load(SeqCst) > 0);
    assert!(l.is_locked() == PERM.load(SeqCst) && (fd >= 0) == l.is_locked(), "hold result");
    assert!(LIVE.load(SeqCst) == fd);
    if l.is_locked() {
        assert!(l.fd() == fd && l.path() == NAME);
        let closed: bool = kani::any();
        if closed {
            assert!(l.close() != BAD_CLOSE.load(SeqCst));
            assert!(l.fd() == -1 && LIVE.load(SeqCst) == -1, "closed state");
            BAD_CLOSE.store(false, SeqCst);
        }
        match kani::any::<u8>() {
            0 => {
                let ok = l.commit();
                assert!(!l.is_locked() && ok == MOVED.load(SeqCst), "commit result");
                assert!(TRIED.load(SeqCst) != BAD_CLOSE.load(SeqCst), "rename after close");
                assert!(REMOVED.load(SeqCst) != ok, "commit cleanup");
            }
            1 => {
                let ok = l.rollback();
                assert!(
                    !l.is_locked() && REMOVED.load(SeqCst) && ok == (!PRESENT.load(SeqCst) && !BAD_CLOSE.load(SeqCst)),
                    "rollback cleanup"
                );
                assert!(!TRIED.load(SeqCst));
            }
            _ => {
                if closed && kani::any() {
                    let new = l.reopen();
                    assert!(new == l.fd() && new == LIVE.load(SeqCst), "reopen result");
                    kani::cover!(new >= 0, "reopened");
                    kani::cover!(new == -1, "reopen failed");
                } else if kani::any() {
                    assert!(l.close() != BAD_CLOSE.load(SeqCst));
                    assert!(l.fd() == -1 && LIVE.load(SeqCst) == -1, "closed state");
                }
                assert!(l.is_locked());
                drop(l);
                // Drop closes but leaves cleanup to the exit handler.
                assert!(PRESENT.load(SeqCst) && !TRIED.load(SeqCst) && !REMOVED.load(SeqCst), "drop retains name");
            }
        }
    } else {
        assert!(!TRIED.load(SeqCst) && REMOVED.load(SeqCst) == CREATED.load(SeqCst));
        assert!(l.close() && l.rollback());
    }
    assert!(LIVE.load(SeqCst) == -1, "no descriptor left");
    kani::cover!(CALLS.load(SeqCst) == 2 && fd >= 0, "fallback acquired");
    kani::cover!(MOVED.load(SeqCst), "published");
    kani::cover!(REMOVED.load(SeqCst) && PRESENT.load(SeqCst), "unlink failed");
}
