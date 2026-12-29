//! Index entries and the pool that holds them. Ported from the entry part of
//! read-cache-ll.h and from mem-pool.c.
//!
//! C shares `struct cache_entry *` between the index, its name hash, the base
//! of a split index and the result of `unpack_trees()`, allocates entries from
//! memory pools and moves whole pools between indexes. Here [`CeRef`] is a
//! counted handle that is as small as a pointer, and is compared by address.
//! The count is kept per chunk of entries: a chunk is freed once its pool has
//! moved on and no handle to any of its entries is left. There is thus one
//! allocation for some hundred entries, dropping a handle does not touch the
//! entry, and `mem_pool_combine()` and `discard_cache_entry()` are not needed.
//!
//! Handles are not `Send`; see [`SendEntries`] and [`EntryNames`] for threads.

use crate::hash::ObjectId;
use crate::object::{S_IFLNK, S_IFMT, S_IFREG, create_ce_mode, s_isdir, s_isgitlink, s_issparsedir};
use crate::statinfo::StatData;
use std::alloc::{Layout, alloc, dealloc, handle_alloc_error};
use std::cell::Cell;
use std::mem::{align_of, offset_of, size_of};
use std::ops::Deref;
use std::ptr::NonNull;

pub const CE_STAGEMASK: u32 = 0x3000;
pub const CE_EXTENDED: u32 = 0x4000;
pub const CE_VALID: u32 = 0x8000;
pub const CE_STAGESHIFT: u32 = 12;

// In-memory only flags
pub const CE_UPDATE: u32 = 1 << 16;
pub const CE_REMOVE: u32 = 1 << 17;
pub const CE_UPTODATE: u32 = 1 << 18;
pub const CE_ADDED: u32 = 1 << 19;
pub const CE_HASHED: u32 = 1 << 20;
pub const CE_FSMONITOR_VALID: u32 = 1 << 21;
/// Remove in the work directory.
pub const CE_WT_REMOVE: u32 = 1 << 22;
pub const CE_CONFLICTED: u32 = 1 << 23;
pub const CE_UNPACKED: u32 = 1 << 24;
pub const CE_NEW_SKIP_WORKTREE: u32 = 1 << 25;
/// Used to temporarily mark paths matched by pathspecs.
pub const CE_MATCHED: u32 = 1 << 26;
pub const CE_UPDATE_IN_BASE: u32 = 1 << 27;
pub const CE_STRIP_NAME: u32 = 1 << 28;

// Extended on-disk flags
pub const CE_INTENT_TO_ADD: u32 = 1 << 29;
pub const CE_SKIP_WORKTREE: u32 = 1 << 30;
/// For future extension.
pub const CE_EXTENDED2: u32 = 1 << 31;
pub const CE_EXTENDED_FLAGS: u32 = CE_INTENT_TO_ADD | CE_SKIP_WORKTREE;

/// `create_ce_flags()`
pub fn create_ce_flags(stage: u32) -> u32 {
    stage << CE_STAGESHIFT
}

pub fn ce_to_dtype(ce: &CacheEntry) -> u8 {
    match ce.mode() & S_IFMT {
        S_IFREG => libc::DT_REG,
        S_IFLNK => libc::DT_LNK,
        mode if s_isdir(mode) || s_isgitlink(mode) => libc::DT_DIR,
        _ => libc::DT_UNKNOWN,
    }
}

/// `struct cache_entry`. The name never changes.
#[repr(C)]
pub struct CacheEntry {
    pub stat_data: Cell<StatData>,
    mode: Cell<u32>,
    flags: Cell<u32>,
    namelen: u32,
    /// One more than the position in the base of a split index, or zero.
    pub index: Cell<u32>,
    oid: Cell<ObjectId>,
    /// Without the terminating NUL of C.
    name: [u8],
}

/// The sized part of [`CacheEntry`].
#[repr(C)]
struct EntryHead {
    stat_data: Cell<StatData>,
    mode: Cell<u32>,
    flags: Cell<u32>,
    namelen: u32,
    index: Cell<u32>,
    oid: Cell<ObjectId>,
}

/// Bytes need no alignment, so that the name follows the last field directly.
const NAME_OFFSET: usize = offset_of!(EntryHead, oid) + size_of::<ObjectId>();
const ENTRY_ALIGN: usize = align_of::<EntryHead>();

impl CacheEntry {
    pub fn name(&self) -> &[u8] {
        &self.name
    }

    pub fn namelen(&self) -> usize {
        self.name.len()
    }

    pub fn oid(&self) -> ObjectId {
        self.oid.get()
    }

    pub fn set_oid(&self, oid: &ObjectId) {
        #[cfg(kani)]
        proofs::writing();
        self.oid.set(*oid);
    }

    /// `ce->ce_mode`
    pub fn mode(&self) -> u32 {
        self.mode.get()
    }

    pub fn set_mode(&self, mode: u32) {
        #[cfg(kani)]
        proofs::writing();
        self.mode.set(mode);
    }

    /// `ce->ce_flags`
    pub fn flags(&self) -> u32 {
        self.flags.get()
    }

    /// Whether any of the flags is set.
    pub fn has(&self, flags: u32) -> bool {
        self.flags.get() & flags != 0
    }

    /// `ce->ce_flags |= flags`
    pub fn set_flags(&self, flags: u32) {
        #[cfg(kani)]
        proofs::writing();
        self.flags.set(self.flags.get() | flags);
    }

    /// `ce->ce_flags &= ~flags`
    pub fn clear_flags(&self, flags: u32) {
        #[cfg(kani)]
        proofs::writing();
        self.flags.set(self.flags.get() & !flags);
    }

    /// `ce->ce_flags = flags`
    pub fn replace_flags(&self, flags: u32) {
        #[cfg(kani)]
        proofs::writing();
        self.flags.set(flags);
    }

    pub fn stage(&self) -> u32 {
        (self.flags.get() & CE_STAGEMASK) >> CE_STAGESHIFT
    }

    pub fn uptodate(&self) -> bool {
        self.has(CE_UPTODATE)
    }

    pub fn mark_uptodate(&self) {
        self.set_flags(CE_UPTODATE);
    }

    pub fn skip_worktree(&self) -> bool {
        self.has(CE_SKIP_WORKTREE)
    }

    pub fn intent_to_add(&self) -> bool {
        self.has(CE_INTENT_TO_ADD)
    }

    pub fn is_gitlink(&self) -> bool {
        s_isgitlink(self.mode.get())
    }

    pub fn is_sparse_dir(&self) -> bool {
        s_issparsedir(self.mode.get())
    }

    pub fn is_reg(&self) -> bool {
        self.mode.get() & S_IFMT == S_IFREG
    }

    pub fn set_size(&self, size: u32) {
        #[cfg(kani)]
        proofs::writing();
        self.stat_data.set(StatData { size, ..self.stat_data.get() });
    }

    /// `ce_same_name()`
    pub fn same_name(&self, other: &CacheEntry) -> bool {
        self.name == other.name
    }

    /// `copy_cache_entry()`: copies the object name and stat state from `src`,
    /// but not the name or whether the entry is hashed.
    pub fn copy_from(&self, src: &CacheEntry) {
        #[cfg(kani)]
        proofs::writing();
        self.stat_data.set(src.stat_data.get());
        self.mode.set(src.mode.get());
        self.flags.set((src.flags.get() & !CE_HASHED) | (self.flags.get() & CE_HASHED));
        self.index.set(src.index.get());
        self.oid.set(src.oid.get());
    }
}

/// Every chunk starts at a multiple of this, and every entry in the first
/// `CHUNK` bytes of its chunk, so that an entry leads to its chunk.
///
/// The solver of Kani follows each byte of memory, so that the proofs use smaller ones.
const CHUNK: usize = if cfg!(kani) { 1 << 9 } else { FULL_CHUNK };
const FULL_CHUNK: usize = 1 << 16;

// Concrete Kani allocation harnesses substitute a smaller power of two.
fn chunk_bytes() -> usize {
    CHUNK
}

struct ChunkHead {
    /// The number of handles, plus one while the pool allocates from the chunk.
    refs: Cell<usize>,
    size: usize,
}

const FIRST_ENTRY: usize = size_of::<ChunkHead>().next_multiple_of(ENTRY_ALIGN);

#[cfg(kani)]
mod proofs;

fn entry_size(namelen: usize) -> usize {
    (NAME_OFFSET + namelen).next_multiple_of(ENTRY_ALIGN)
}

fn chunk_size(size: usize) -> usize {
    chunk_bytes().max(FIRST_ENTRY + size)
}

fn fits(used: usize, size: usize) -> bool {
    used + size <= chunk_bytes()
}

fn chunk_layout(size: usize) -> Layout {
    Layout::from_size_align(size, chunk_bytes()).expect("the size of a chunk is limited")
}

/// Forgets one reference to the chunk that holds the address `ptr`.
///
/// # Safety
/// `ptr` must be derived from the allocation of a live chunk, point to its first
/// `CHUNK` bytes, and stand for a counted reference, which is given up.
unsafe fn release_chunk(ptr: *mut u8) {
    let chunk = ptr.map_addr(|a| a & !(chunk_bytes() - 1));
    // SAFETY: the chunk starts at the rounded down address, is alive because the
    // reference is counted, and is freed with the layout it was allocated with.
    unsafe {
        let head = &*chunk.cast::<ChunkHead>();
        let refs = head.refs.get() - 1;
        head.refs.set(refs);
        if refs == 0 {
            let layout = chunk_layout(head.size);
            dealloc(chunk, layout);
            #[cfg(kani)]
            proofs::freed(chunk);
        }
    }
}

/// `struct mem_pool` for entries.
pub struct CePool {
    chunk: Cell<Option<NonNull<u8>>>,
    used: Cell<usize>,
}

impl Default for CePool {
    fn default() -> CePool {
        CePool::new()
    }
}

impl CePool {
    pub const fn new() -> CePool {
        CePool { chunk: Cell::new(None), used: Cell::new(0) }
    }

    pub(crate) fn swap(&self, other: &CePool) {
        self.chunk.swap(&other.chunk);
        self.used.swap(&other.used);
    }

    /// `mem_pool__ce_calloc()`: an entry whose fields are zero except for the
    /// name, which is made of `base` and `name`.
    pub fn alloc(&self, null_oid: ObjectId, base: &[u8], name: &[u8]) -> CeRef {
        let namelen = base.len() + name.len();
        // verify_ce_namelen()
        let Ok(len) = i32::try_from(namelen) else {
            die!("index entry path is too long ({} bytes)", namelen);
        };
        let size = entry_size(namelen);
        let chunk = match self.chunk.get() {
            Some(chunk) if fits(self.used.get(), size) => chunk,
            _ => self.new_chunk(size),
        };
        let start = self.used.get();
        self.used.set(start + size);
        // SAFETY: the chunk has `size` unused bytes at `start`, a multiple of
        // the alignment. The head is valid until the last handle is dropped.
        unsafe {
            let entry = chunk.add(start);
            entry.cast::<EntryHead>().write(EntryHead {
                stat_data: Cell::default(),
                mode: Cell::new(0),
                flags: Cell::new(0),
                namelen: len as u32,
                index: Cell::new(0),
                oid: Cell::new(null_oid),
            });
            let dst = entry.add(NAME_OFFSET);
            dst.copy_from_nonoverlapping(NonNull::from(base).cast(), base.len());
            dst.add(base.len()).copy_from_nonoverlapping(NonNull::from(name).cast(), name.len());
            let head = chunk.cast::<ChunkHead>().as_ref();
            head.refs.set(head.refs.get() + 1);
            CeRef(entry)
        }
    }

    fn new_chunk(&self, size: usize) -> NonNull<u8> {
        self.close();
        let size = chunk_size(size);
        let layout = chunk_layout(size);
        // SAFETY: the layout is not empty, and the head fits into the chunk.
        let chunk = unsafe {
            let Some(chunk) = NonNull::new(alloc(layout)) else { handle_alloc_error(layout) };
            chunk.cast::<ChunkHead>().write(ChunkHead { refs: Cell::new(1), size });
            chunk
        };
        self.chunk.set(Some(chunk));
        self.used.set(FIRST_ENTRY);
        chunk
    }

    /// Stops allocating from the current chunk.
    fn close(&self) {
        if let Some(chunk) = self.chunk.take() {
            // SAFETY: the pool gives up its reference.
            unsafe { release_chunk(chunk.as_ptr()) };
        }
    }
}

impl Drop for CePool {
    fn drop(&mut self) {
        self.close();
    }
}

/// `struct cache_entry *`: a counted handle, compared by address.
pub struct CeRef(NonNull<u8>);

impl CeRef {
    /// Whether both are the same entry, not just equal ones.
    pub fn is(&self, other: &CeRef) -> bool {
        self.0 == other.0
    }
}

impl Deref for CeRef {
    type Target = CacheEntry;
    fn deref(&self) -> &CacheEntry {
        // SAFETY: the handle keeps the chunk alive. The entry was initialized
        // with a name of `namelen` bytes, which is not written to any more, and
        // everything that may change is in a `Cell`.
        unsafe {
            let namelen = (*self.0.cast::<EntryHead>().as_ptr()).namelen as usize;
            &*(std::ptr::slice_from_raw_parts(self.0.as_ptr(), namelen) as *const CacheEntry)
        }
    }
}

impl Clone for CeRef {
    fn clone(&self) -> CeRef {
        let chunk = self.0.as_ptr().map_addr(|a| a & !(chunk_bytes() - 1));
        // SAFETY: the chunk starts at the rounded down address and is alive.
        let head = unsafe { &*chunk.cast::<ChunkHead>() };
        head.refs.set(head.refs.get() + 1);
        CeRef(self.0)
    }
}

impl Drop for CeRef {
    fn drop(&mut self) {
        // SAFETY: the handle gives up its reference.
        unsafe { release_chunk(self.0.as_ptr()) };
    }
}

impl std::fmt::Debug for CeRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:o} {} {}\t{}", self.mode(), self.oid(), self.stage(), crate::usage::b(self.name()))
    }
}

/// A complete pool with all handles to its entries, which may therefore be
/// moved to another thread.
pub struct SendEntries {
    entries: Vec<CeRef>,
    pool: CePool,
}

// SAFETY: `with_capacity` creates the pool and `alloc_after` keeps every handle in `entries`, so
// that nobody else can use the counts or the cells at the same time.
unsafe impl Send for SendEntries {}

impl SendEntries {
    pub fn with_capacity(n: usize) -> SendEntries {
        SendEntries { entries: Vec::with_capacity(n), pool: CePool::new() }
    }

    /// Appends an entry whose name starts with the first `copy_len` bytes of the
    /// name of the last entry.
    pub fn alloc_after(&mut self, null_oid: ObjectId, copy_len: usize, name: &[u8]) -> &CacheEntry {
        let base = self.entries.last().map_or(&b""[..], |ce| &ce.name()[..copy_len]);
        let ce = self.pool.alloc(null_oid, base, name);
        self.entries.push(ce);
        &self.entries[self.entries.len() - 1]
    }

    pub fn last(&self) -> Option<&CacheEntry> {
        self.entries.last().map(|ce| &**ce)
    }

    pub fn into_entries(self) -> Vec<CeRef> {
        self.entries
    }
}

/// The names of entries, which other threads may read at any time because they
/// never change.
#[derive(Clone, Copy)]
pub struct EntryNames<'a>(&'a [CeRef]);

// SAFETY: only the immutable name can be reached, and no handle is copied.
unsafe impl Send for EntryNames<'_> {}
// SAFETY: as above.
unsafe impl Sync for EntryNames<'_> {}

impl<'a> EntryNames<'a> {
    pub fn new(entries: &'a [CeRef]) -> EntryNames<'a> {
        EntryNames(entries)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn get(&self, i: usize) -> &'a [u8] {
        self.0[i].name()
    }
}

/// Entries that other threads may look at.
#[derive(Clone, Copy)]
pub(crate) struct UnchangedEntries<'a>(&'a [CeRef]);

// SAFETY: `new` promises that nothing is written, and no handle is copied.
unsafe impl Send for UnchangedEntries<'_> {}
// SAFETY: as above.
unsafe impl Sync for UnchangedEntries<'_> {}

impl<'a> UnchangedEntries<'a> {
    /// # Safety
    /// No entry may be changed, by any thread, as long as another thread has the
    /// result or one of its copies.
    pub(crate) unsafe fn new(entries: &'a [CeRef]) -> UnchangedEntries<'a> {
        UnchangedEntries(entries)
    }

    pub(crate) fn get(&self, i: usize) -> &'a CacheEntry {
        &self.0[i]
    }
}

/// `create_ce_mode()` of the given mode and `create_ce_flags()` of the stage.
pub(crate) fn init_entry(ce: &CacheEntry, mode: u32, oid: &ObjectId, stage: u32) {
    ce.set_oid(oid);
    ce.replace_flags(create_ce_flags(stage));
    ce.set_mode(create_ce_mode(mode));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash::HashAlgo;

    #[test]
    fn pool() {
        let pool = CePool::new();
        let null = HashAlgo::Sha1.null_oid();
        let ce = pool.alloc(null, b"", b"name");
        assert_eq!(ce.name().as_ptr().addr() - ce.0.as_ptr().addr(), NAME_OFFSET);
        assert_eq!(size_of_val(&*ce), (NAME_OFFSET + 4).next_multiple_of(ENTRY_ALIGN));
        let long = vec![b'x'; 3 * CHUNK];
        let mut all = Vec::new();
        for i in 0..2000u32 {
            let name = i.to_string();
            all.push(pool.alloc(null, b"dir/", name.as_bytes()));
            if i % 500 == 0 {
                all.push(pool.alloc(null, b"", &long));
            }
        }
        let copy = all[3].clone();
        assert!(copy.is(&all[3]) && !copy.is(&all[4]));
        copy.set_flags(CE_REMOVE | create_ce_flags(2));
        assert_eq!((all[3].stage(), all[3].has(CE_REMOVE)), (2, true));
        assert_eq!(all[1].name(), long);
        drop(pool);
        all.truncate(10);
        assert_eq!(all[0].name(), b"dir/0");
        drop(all);
        assert_eq!(copy.name(), b"dir/2");
    }

    #[test]
    fn copies_all_but_the_name() {
        let pool = CePool::new();
        let null = HashAlgo::Sha1.null_oid();
        let (a, b) = (pool.alloc(null, b"", b"a"), pool.alloc(null, b"", b"b"));
        a.set_flags(CE_HASHED);
        init_entry(&b, 0o100755, HashAlgo::Sha1.empty_blob(), 1);
        b.index.set(7);
        a.copy_from(&b);
        assert_eq!(a.name(), b"a");
        assert_eq!((a.flags(), a.mode(), a.index.get()), (CE_HASHED | create_ce_flags(1), 0o100755, 7));
        assert!(a.oid().is_empty_blob());
    }

    #[test]
    fn threads() {
        let parts: Vec<SendEntries> = std::thread::scope(|s| {
            let name = |t: usize, i: usize| if i == 0 { format!("{t}/{i}") } else { i.to_string() };
            let load = move |t: usize| {
                let mut part = SendEntries::with_capacity(1000);
                for i in 0..1000 {
                    part.alloc_after(HashAlgo::Sha1.null_oid(), if i == 0 { 0 } else { 2 }, name(t, i).as_bytes());
                }
                part
            };
            let threads: Vec<_> = (0..3).map(|t| s.spawn(move || load(t))).collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        let all: Vec<CeRef> = parts.into_iter().flat_map(SendEntries::into_entries).collect();
        assert_eq!(all.len(), 3000);
        let names = EntryNames::new(&all);
        std::thread::scope(|s| s.spawn(move || assert_eq!(names.get(2001), b"2/1")).join().unwrap());
    }
}
