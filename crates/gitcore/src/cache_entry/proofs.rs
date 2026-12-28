use super::*;
use crate::hash::HashAlgo;
use std::sync::atomic::{AtomicUsize, Ordering};

static FREES: AtomicUsize = AtomicUsize::new(0);

// Two short entries fit but a third one forces a new chunk. The separate
// arithmetic harness uses the full production size and alignment.
#[allow(dead_code, reason = "only named by attributes")]
fn small_chunk() -> usize {
    256
}

#[kani::proof]
#[kani::stub(crate::usage::die_msg, crate::proofs::reports::die_msg)]
#[kani::stub(chunk_bytes, small_chunk)]
#[kani::unwind(5)]
fn u02_views() {
    let p = CePool::new();
    let id = HashAlgo::Sha1.null_oid();
    let a = p.alloc(id, b"", b"a");
    let b = if kani::any() { a.clone() } else { p.alloc(id, b"", b"b") };
    let entries = [a, b];
    let names = EntryNames::new(&entries);
    let i = usize::from(kani::any::<bool>());
    let flags = kani::any();
    let mode = kani::any();
    entries[i].replace_flags(flags);
    entries[i].set_mode(mode);
    // Private representation: single thread, no writes until the last read.
    let view = UnchangedEntries(&entries);
    let ce = view.get(i);
    assert!(std::ptr::eq(ce, &*entries[i]), "selected entry");
    assert!(names.get(i) == ce.name(), "selected name");
    let _ = crate::preload_index::preload_skip(ce);
    assert!(entries[i].flags() == flags && entries[i].mode() == mode, "read only");
    kani::cover!(true, "the end is reached");
}

pub(super) fn freed() {
    FREES.fetch_add(1, Ordering::Relaxed);
}

fn count() -> usize {
    FREES.load(Ordering::Relaxed)
}

#[kani::proof]
#[kani::stub(crate::usage::die_msg, crate::proofs::reports::die_msg)]
#[kani::stub(chunk_bytes, small_chunk)]
#[kani::unwind(5)]
fn u01_rollover() {
    let id = HashAlgo::Sha1.null_oid();
    let p = CePool::new();
    let first = p.alloc(id, b"", b"x");
    let second = p.alloc(id, b"", b"");
    let next = p.alloc(id, first.name(), b"y");
    assert!(count() == 0 && first.name() == b"x" && second.name().is_empty());
    drop((first, second));
    assert!(count() == 1, "retired chunk");
    drop(p);
    assert!(next.name() == b"xy");
    drop(next);
    assert!(count() == 2);
    kani::cover!(true, "the end is reached");
}

#[kani::proof]
fn u01_layout() {
    let n: usize = kani::any_where(|&n| n <= i32::MAX as usize);
    let size = entry_size(n);
    assert!(size >= size_of::<EntryHead>() && size >= NAME_OFFSET + n, "name fits");
    assert!(size % ENTRY_ALIGN == 0, "stride");
    let used: usize = kani::any_where(|&u| {
        u >= FIRST_ENTRY && u <= FIRST_ENTRY + entry_size(i32::MAX as usize) && u % ENTRY_ALIGN == 0
    });
    let reuse = kani::any::<bool>() && fits(used, size);
    let start = if reuse { used } else { FIRST_ENTRY };
    let layout = chunk_layout(if reuse { CHUNK } else { chunk_size(size) });
    assert!(start < CHUNK && start >= size_of::<ChunkHead>() && start % ENTRY_ALIGN == 0);
    assert!(layout.align() == CHUNK && start + size <= layout.size(), "inside chunk");
    kani::cover!(true, "the end is reached");
}

#[kani::proof]
#[kani::stub(crate::usage::die_msg, crate::proofs::reports::die_msg)]
#[kani::stub(chunk_bytes, small_chunk)]
#[kani::unwind(6)]
fn u01_lifetime() {
    let id = HashAlgo::Sha1.null_oid();
    let p = CePool::new();
    let a = p.alloc(id, b"", b"a");
    let b = p.alloc(id, a.name(), b"b");
    assert!(b.name() == b"ab" && !a.is(&b), "append name");
    let c = if kani::any() { a.clone() } else { b.clone() };
    let mut owners = [Some(a), Some(b), Some(c)];
    let mut pool = Some(p);
    for step in 0..4 {
        let i: usize = kani::any_where(|&i| i <= 3);
        if i == 3 {
            kani::assume(pool.is_some());
            drop(pool.take());
        } else {
            kani::assume(owners[i].is_some());
            drop(owners[i].take());
        }
        assert!(count() == usize::from(step == 3), "last owner frees");
        // An arbitrary surviving handle must still be readable.
        let j: usize = kani::any_where(|&j| j < owners.len());
        if let Some(h) = &owners[j] {
            assert!(h.name()[0] == b'a');
        }
    }
    kani::cover!(true, "the end is reached");
}

#[kani::proof]
#[kani::stub(crate::usage::die_msg, crate::proofs::reports::die_msg)]
#[kani::stub(chunk_bytes, small_chunk)]
#[kani::unwind(10)]
fn u01_transfer() {
    let id = HashAlgo::Sha1.null_oid();
    let mut batch = SendEntries::with_capacity(2);
    batch.alloc_after(id, 0, b"a");
    batch.alloc_after(id, 1, b"b");
    assert!(batch.last().unwrap().name() == b"ab", "prefix retained");
    let mut entries = batch.into_entries();
    let a = CePool::new();
    let b = CePool::new();
    let x = a.alloc(id, b"", b"x");
    let y = b.alloc(id, b"", b"yyyyyyyy");
    a.swap(&b);
    let z = a.alloc(id, b"", b"z");
    drop((a, b));
    entries.push(x);
    assert!(entries[1].name() == b"ab" && entries[2].name() == b"x");
    assert!(y.name() == b"yyyyyyyy" && z.name() == b"z", "swap cursors");
    drop(entries);
    assert!(count() == 2, "merged owners");
    drop((y, z));
    assert!(count() == 3);
    kani::cover!(true, "the end is reached");
}
