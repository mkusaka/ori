//! Count allocations while replay rechecks the existing draft, not while it builds the draft.
use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
};

thread_local!(static COUNT: Cell<usize> = const { Cell::new(0) });
struct Counting;
// SAFETY: pass every allocation and deallocation to System with its original arguments.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = COUNT.try_with(|n| n.set(n.get() + 1));
        unsafe { System.alloc(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let _ = COUNT.try_with(|n| n.set(n.get() + 1));
        unsafe { System.realloc(ptr, layout, size) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}
#[global_allocator]
static ALLOCATOR: Counting = Counting;

#[test]
fn replay_receipts_compare_without_copying() -> std::io::Result<()> {
    let start = COUNT.get();
    drop(std::hint::black_box(vec![0u8]));
    assert_eq!(COUNT.get() - start, 1, "the counter itself");

    let draft = std::hint::black_box([b'a'; 8193]);
    let start = COUNT.get();
    assert!(fori_core::matches_bytes(&draft[..], &draft)?);
    assert!(!fori_core::matches_bytes(&draft[..8192], &draft)?);
    assert!(!fori_core::matches_bytes(&draft[..], &draft[..8192])?);
    assert!(!fori_core::matches_bytes(&b"bad"[..], b"new")?);
    assert_eq!(COUNT.get() - start, 0);
    Ok(())
}
