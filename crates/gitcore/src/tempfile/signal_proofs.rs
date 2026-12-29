//! Single interrupted mutator. The once-only installation and the mutex are
//! opaque; the free stack needs only one slot in this trace.
#![allow(dead_code, reason = "Kani stubs")]
use super::*;
use crate::proofs::reporting;

static UNUSED: AtomicPtr<Node> = AtomicPtr::new(null_mut());
static PID: AtomicI32 = AtomicI32::new(2);
static ENABLED: AtomicBool = AtomicBool::new(false);
static ACTIVE: AtomicI32 = AtomicI32::new(0);
static SEEN: AtomicI32 = AtomicI32::new(0);
static DIR: AtomicBool = AtomicBool::new(false);
static MOVED: AtomicBool = AtomicBool::new(false);

// CString::from_raw calls an unsupported foreign strlen. Recover the actual
// allocation with the checked length instead; production still drops it.
unsafe fn recover(p: *mut c_char) -> CString {
    assert_ne!(id(p), 0);
    let bytes = std::ptr::slice_from_raw_parts_mut(p.cast::<u8>(), 2);
    // SAFETY: CString::into_raw gave us the two-byte boxed C string.
    CString::from(unsafe { Box::from_raw(bytes as *mut std::ffi::CStr) })
}

fn take() -> Option<&'static Node> {
    point();
    // SAFETY: only receives leaked nodes from put.
    unsafe { UNUSED.swap(null_mut(), SeqCst).as_ref() }
}
fn put(node: &'static Node) {
    assert!(UNUSED.swap(std::ptr::from_ref(node).cast_mut(), SeqCst).is_null());
}
fn pid() -> i32 {
    PID.load(SeqCst)
}

// Different one-byte C strings for each generation, directory and target.
fn id(p: *const c_char) -> i32 {
    // SAFETY obligation checked by Kani: both bytes must still be live.
    unsafe {
        assert_eq!(*p.add(1), 0);
        i32::from(*p)
    }
}
// Only S14 substitutes the hooks. Other Kani proofs (notably S01) must
// not acquire this harness's cover obligations through Tempfile::close.
pub(super) fn point() {}
pub(super) fn publish(_: *const c_char) {}
pub(super) fn withdraw(_: *const c_char) {}

fn published(p: *const c_char) {
    if ENABLED.load(SeqCst) {
        ACTIVE.fetch_or(id(p), SeqCst);
    }
}
fn withdrawn(p: *const c_char) {
    if ENABLED.load(SeqCst) && !p.is_null() {
        ACTIVE.fetch_and(!id(p), SeqCst);
    }
}
/// Any other harness that gets here fails, as with a foreign function.
fn traced() {
    assert!(ENABLED.load(SeqCst), "system call that the harness does not replace");
}
pub(super) unsafe fn close(fd: i32) -> i32 {
    traced();
    assert!(fd == 11 || fd == 12 || fd == 14);
    0
}
pub(super) unsafe fn unlink(p: *const c_char) -> i32 {
    traced();
    let file = id(p);
    assert!(matches!(file, 1 | 2 | 4), "only own temporary names");
    assert_eq!(SEEN.fetch_or(file, SeqCst) & file, 0);
    0
}
pub(super) unsafe fn rmdir(p: *const c_char) -> i32 {
    traced();
    assert_eq!(id(p), 16);
    assert!(!DIR.swap(true, SeqCst));
    0
}
fn check() {
    remove_tempfiles_in_signal();
    let active = ACTIVE.load(SeqCst);
    assert!(SEEN.load(SeqCst) == active, "all registered names exactly once");
    assert_eq!(DIR.load(SeqCst), active & 4 != 0);
    kani::cover!(MOVED.load(SeqCst) && active == 1, "after rename and retirement");
    kani::cover!(active == 5, "two local files and a directory");
}
fn interrupt() {
    if ENABLED.load(SeqCst) && kani::any() {
        check();
        kani::assume(false); // fatal signal: no further mutator steps
    }
}
fn finish(_: i32) -> i32 {
    point();
    if kani::any() { 0 } else { -1 }
}
fn remove(_: &[u8]) -> i32 {
    point();
    0
}
fn move_file(from: &[u8], to: &[u8]) -> i32 {
    point();
    assert!(from == [4] && to == [32]);
    if kani::any() {
        return -1;
    }
    MOVED.store(true, SeqCst);
    point(); // old spelling remains reserved until withdrawal
    0
}
fn error() -> i32 {
    point();
    1
}
fn restore(_: i32) {
    point();
}

reporting! {
    #[kani::unwind(6)]
    #[kani::stub(point, interrupt)]
    #[kani::stub(publish, published)]
    #[kani::stub(withdraw, withdrawn)]
    #[kani::stub(CString::from_raw, recover)]
    #[kani::stub(take_unused, take)]
    #[kani::stub(recycle, put)]
    #[kani::stub(getpid, pid)]
    #[kani::stub(crate::wrapper::close, finish)]
    #[kani::stub(rename, move_file)]
    #[kani::stub(unlink_or_warn, remove)]
    #[kani::stub(rmdir_or_warn, remove)]
    #[kani::stub(errno, error)]
    #[kani::stub(set_errno, restore)]
    #[kani::stub(Stream::close_shared, super::proofs::no_stream)]
    #[kani::stub(Stream::error, super::proofs::no_buffer)]
    fn s14_interrupt() {
        let _foreign = activate(vec![8], None, 18);
        PID.store(1, SeqCst);
        ENABLED.store(true, SeqCst);
        let _first = activate(vec![1], None, 11);
        // Fixed topology: exercise both insertion and reuse without merging
        // distinct allocation histories into a symbolic linked list.
        let mut old = activate(vec![2], None, 12);
        assert_eq!(ACTIVE.load(SeqCst), 3);
        old.delete();
        assert_eq!(ACTIVE.load(SeqCst), 1);
        let mut t = activate(vec![4], Some(vec![16]), 14);
        assert_eq!(ACTIVE.load(SeqCst), 5);
        if kani::any() { t.rename(&[32]); } else { t.delete(); }
        assert_eq!(ACTIVE.load(SeqCst), 1);
        check();
        std::mem::forget(_first);
        std::mem::forget(_foreign);
        kani::cover!(true, "the end is reached");
    }
}
