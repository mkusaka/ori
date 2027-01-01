//! Limits on heap allocations in loops that run for every object, counted while they run.
use fori_core::{Id, ObjectKind, Sha1, hash_object};
use fori_diff::{Item, ReadTrees, TreeDiff, TreeEntry, TreeIter, append_entry};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
};

thread_local!(static COUNT: Cell<usize> = const { Cell::new(0) });
struct Counting;
// SAFETY: every call goes to the system allocator unchanged; only a counter is added.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = COUNT.try_with(|n| n.set(n.get() + 1));
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let _ = COUNT.try_with(|n| n.set(n.get() + 1));
        unsafe { System.realloc(ptr, layout, size) }
    }
}
#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn allocations(run: impl FnOnce()) -> usize {
    let before = COUNT.get();
    run();
    COUNT.get() - before
}

#[test]
fn tree_entries_and_object_names_allocate_nothing() {
    assert_eq!(allocations(|| drop(std::hint::black_box(vec![1u8]))), 1, "the counter itself");
    let id: Id<Sha1> = hash_object(ObjectKind::Blob, b"x").unwrap();
    let mut tree = Vec::new();
    for n in 0..1000 {
        let name = format!("file-{n:04}");
        append_entry(&mut tree, TreeEntry { name: name.as_bytes(), item: Item { mode: 0o100644, id } }).unwrap();
    }
    let mut seen = 0;
    let count = allocations(|| {
        seen = TreeIter::<Sha1>::new(&tree).filter(|e| e.as_ref().is_ok_and(|e| e.item.id == id)).count()
    });
    assert_eq!((seen, count), (1000, 0));
    let found = allocations(|| assert!(TreeIter::<Sha1>::new(&tree).member(b"file-0500", false).unwrap().is_some()));
    assert_eq!(found, 0);
    let hex = id.hex();
    assert_eq!(allocations(|| assert_eq!(Id::<Sha1>::from_hex(hex.as_bytes()), Some(id))), 0);
}

#[test]
fn warmed_tree_comparison_allocates_no_tree_buffers() -> fori_core::Result<()> {
    struct Trees(Vec<u8>);
    impl ReadTrees<Sha1> for Trees {
        fn read_tree(&self, _: Id<Sha1>, into: &mut Vec<u8>) -> fori_core::Result<()> {
            into.extend_from_slice(&self.0);
            Ok(())
        }
    }
    let id = hash_object(ObjectKind::Blob, b"file")?;
    let mut tree = Trees(Vec::new());
    append_entry(&mut tree.0, TreeEntry { name: b"file", item: Item { mode: 0o100644, id } })?;
    let mut walker = TreeDiff::default();
    let mut seen = 0;
    let mut compare = || {
        walker.compare(&tree, None, Some(id), |row| {
            assert_eq!(row.path, b"file");
            seen += 1;
            Ok(())
        })
    };
    compare()?;
    assert_eq!(allocations(|| compare().unwrap()), 0);
    assert_eq!(seen, 2);
    Ok(())
}
