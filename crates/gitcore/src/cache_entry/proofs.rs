use super::*;
use crate::hash::HashAlgo;
use std::sync::atomic::{AtomicUsize, Ordering};

static FREES: AtomicUsize = AtomicUsize::new(0);
static READING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(super) fn writing() {
    assert!(!READING.load(Ordering::Relaxed), "no setter during worker");
}

#[allow(dead_code, reason = "only named by attributes")]
fn no_link(_: &mut crate::symlinks::CacheDef, _: &[u8]) -> bool {
    false
}

#[allow(dead_code, reason = "only named by attributes")]
fn present(_: &[u8]) -> Option<crate::wrapper::Stat> {
    Some(crate::read_cache::proofs::empty_stat())
}

#[allow(dead_code, reason = "only named by attributes")]
fn no_comparison(_: crate::read_cache::MatchConfig, _: &CacheEntry, _: &crate::wrapper::Stat) -> u32 {
    panic!("CE_VALID must bypass stat comparison")
}

#[kani::proof]
#[kani::stub(crate::usage::die_msg, crate::proofs::reports::die_msg)]
#[kani::stub(chunk_bytes, small_chunk)]
#[kani::stub(crate::read_cache::MatchConfig::match_stat, no_comparison)]
#[kani::stub(crate::symlinks::CacheDef::has_symlink_leading_path, no_link)]
#[kani::stub(crate::wrapper::lstat, present)]
#[kani::unwind(8)]
fn u02_worker() {
    let pool = CePool::new();
    let id = HashAlgo::Sha1.null_oid();
    let a = pool.alloc(id, b"", b"a");
    let alias: bool = kani::any();
    let b = if alias { a.clone() } else { pool.alloc(id, b"", b"b") };
    let entries = [a, b];
    for ce in &entries {
        ce.set_flags(CE_VALID);
        ce.set_mode(0o100644);
    }
    let matched = [true, alias];
    READING.store(true, Ordering::Relaxed);
    let (valid, calls) = crate::preload_index::worker_for_proof(UnchangedEntries(&entries), &matched);
    READING.store(false, Ordering::Relaxed);
    assert!(calls == 1 + i64::from(alias) && valid.len() == calls as usize);
    assert!(valid[0] == 0 && (!alias || valid[1] == 1));
    assert!(!entries[0].uptodate() && !entries[1].uptodate());
    crate::preload_index::apply_for_proof(&entries, valid);
    assert!(entries[0].uptodate() && entries[1].uptodate() == alias, "apply after return");
    kani::cover!(alias, "same handle");
    kani::cover!(!alias, "distinct handles");
    kani::cover!(true, "the end is reached");
}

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

static LAST: std::sync::atomic::AtomicPtr<u8> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

pub(super) fn freed(chunk: *mut u8) {
    LAST.store(chunk, Ordering::Relaxed);
    FREES.fetch_add(1, Ordering::Relaxed);
}

fn live(h: &CeRef, base: *mut u8, name: &[u8]) {
    let pos = h.0.as_ptr().addr() - base.addr();
    assert!(pos >= FIRST_ENTRY && pos + entry_size(name.len()) <= 256, "inside live allocation");
    assert!(h.0.as_ptr().addr() % ENTRY_ALIGN == 0 && h.name() == name, "aligned live entry");
}

#[kani::proof]
#[kani::stub(crate::usage::die_msg, crate::proofs::reports::die_msg)]
#[kani::stub(chunk_bytes, small_chunk)]
#[kani::unwind(8)]
fn u01_retained() {
    let id = HashAlgo::Sha1.null_oid();
    let mut batch = SendEntries::with_capacity(3);
    batch.alloc_after(id, 0, b"a");
    let first = batch.pool.chunk.get().unwrap().as_ptr();
    batch.alloc_after(id, 1, b"b");
    batch.alloc_after(id, 2, b"c");
    let second = batch.pool.chunk.get().unwrap().as_ptr();
    assert!(first != second);
    let pool = CePool::new();
    batch.pool.swap(&pool);
    let mut entries = batch.into_entries();
    let c = entries.pop().unwrap();
    let b = entries.pop().unwrap();
    let a = entries.pop().unwrap();
    let retained = a.clone();
    drop((a, b));
    assert!(count() == 0, "no live chunk freed");
    live(&retained, first, b"a");
    live(&c, second, b"abc");
    let early: bool = kani::any();
    let handle_last: bool = kani::any();
    kani::cover!(early & handle_last, "handle last");
    kani::cover!(!early & !handle_last, "clone last");
    let mut retained = Some(retained);
    if early {
        drop(retained.take());
        assert!(count() == 1 && LAST.load(Ordering::Relaxed) == first, "first released");
        live(&c, second, b"abc");
    }
    if handle_last {
        drop(pool);
        assert!(count() == usize::from(early), "handle still owns second");
        live(&c, second, b"abc");
        drop(c);
    } else {
        drop(c);
        assert!(count() == usize::from(early), "pool still owns second");
        drop(pool);
    }
    assert!(count() == 1 + usize::from(early) && LAST.load(Ordering::Relaxed) == second, "second released");
    if !early {
        let retained = retained.unwrap();
        live(&retained, first, b"a");
        drop(retained);
        assert!(count() == 2 && LAST.load(Ordering::Relaxed) == first, "first released last");
    }
    kani::cover!(true, "the end is reached");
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

/// The real size: the layout is only arithmetic.
fn full_chunk() -> usize {
    FULL_CHUNK
}

#[kani::proof]
#[kani::stub(chunk_bytes, full_chunk)]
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
    let layout = chunk_layout(if reuse { FULL_CHUNK } else { chunk_size(size) });
    assert!(start < FULL_CHUNK && start >= size_of::<ChunkHead>() && start % ENTRY_ALIGN == 0);
    assert!(layout.align() == FULL_CHUNK && start + size <= layout.size(), "inside chunk");
    kani::cover!(reuse && start > 1 << 15, "far inside the chunk");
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
