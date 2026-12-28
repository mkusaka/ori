//! Reading packs. Ported from packfile.c.
//!
//! Everything here must run under the object read lock when several threads
//! read objects; the lock is released while data is inflated. A [`PackCursor`]
//! keeps its window mapped, so that this is safe.

use crate::bswap::{get_be32, get_be64};
use crate::commit::list_iter;
use crate::git_zlib::{GitZstream, Z_BUF_ERROR, Z_FINISH, Z_OK, Z_STREAM_END};
use crate::hash::{HashAlgo, MAX_RAWSZ, ObjectId};
use crate::hash_lookup::{bsearch_hash, objects_of_fanout};
use crate::mmap::Mmap;
use crate::object::{ObjectType, PARSE_OBJECT_SKIP_HASH_CHECK};
use crate::object_file::git_open;
use crate::odb::source_packed::OdbSourcePacked;
use crate::odb::streaming::{OdbStream, StreamReader};
use crate::odb::{
    ODB_FOR_EACH_OBJECT_PACK_ORDER, ODB_FOR_EACH_OBJECT_PROMISOR_ONLY, ObjectInfo, PackedObjectType, SourceInfo,
    WANT_CONTENT, WANT_DELTA_BASE, WANT_DISK_SIZE, WANT_MTIME, WANT_SIZE, WANT_SOURCE, WANT_TYPE, obj_read_lock,
    obj_read_unlock,
};
use crate::oidset::OidSet;
use crate::pack_revindex::RevindexEntry;
use crate::patch_delta::{get_delta_hdr_size, patch_delta};
use crate::repository::Repository;
use crate::trace::TraceKey;
use crate::tree_walk::TreeDesc;
use crate::usage::{b, errno};
use crate::wrapper::{access, close, fstat, pread_in_full, read_in_full, s_isreg, stat, unlink, xmallocz_gently};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError};

pub const PACK_SIGNATURE: u32 = 0x5041_434b; // "PACK"
pub const PACK_VERSION: u32 = 2;
pub const PACK_HEADER_SIZE: usize = 12;

/// The first four bytes of index formats later than version 1 should start with
/// this signature, as all older git binaries would find this value illegal and
/// abort reading the file.
pub const PACK_IDX_SIGNATURE: u32 = 0xff74_4f63; // "\377tOc"

/// `pack_version_ok_native()`
pub fn pack_version_ok(v: u32) -> bool {
    v == 2 || v == 3
}

// Entry types as they are stored in packs, which may be invalid.
pub const OBJ_BAD: i32 = -1;
pub const OBJ_NONE: i32 = ObjectType::None as i32;
pub const OBJ_BLOB: i32 = ObjectType::Blob as i32;
pub const OBJ_OFS_DELTA: i32 = ObjectType::OfsDelta as i32;
pub const OBJ_REF_DELTA: i32 = ObjectType::RefDelta as i32;

pub fn is_delta(ty: i32) -> bool {
    ty == OBJ_OFS_DELTA || ty == OBJ_REF_DELTA
}

/// The type if it is one of the four kinds of objects.
pub fn full_object_type(ty: i32) -> Option<ObjectType> {
    u8::try_from(ty).ok().and_then(ObjectType::from_pack_type).filter(|t| t.is_object())
}

/// `struct packed_git`. Packs that are part of a repository live until exit.
pub struct PackedGit {
    pub repo: &'static Repository,
    /// Something like ".git/objects/pack/xxxxx.pack".
    pub pack_name: Vec<u8>,
    /// The most recently mapped window is last.
    windows: RefCell<Vec<Arc<PackWindow>>>,
    pub pack_size: Cell<i64>,
    index_map: RefCell<Option<Mmap>>,
    pub num_objects: Cell<u32>,
    crc_offset: Cell<usize>,
    bad_objects: RefCell<OidSet>,
    index_version: Cell<i32>,
    pub mtime: Cell<i64>,
    pub pack_fd: Cell<i32>,
    /// For builtin/pack-objects.c.
    pub index: Cell<i32>,
    pub pack_local: Cell<bool>,
    pub pack_keep: Cell<bool>,
    pub pack_keep_in_core: Cell<bool>,
    pub pack_keep_in_core_open: Cell<bool>,
    pub freshened: Cell<bool>,
    pub do_not_close: Cell<bool>,
    pub pack_promisor: Cell<bool>,
    pub multi_pack_index: Cell<bool>,
    pub is_cruft: Cell<bool>,
    pub hash: Cell<ObjectId>,
    pub(crate) revindex: RefCell<Option<Vec<RevindexEntry>>>,
    pub(crate) revindex_map: RefCell<Option<Mmap>>,
    pub(crate) mtimes_map: RefCell<Option<Mmap>>,
}

/// `struct pack_window`. It is in use while a cursor refers to it.
struct PackWindow {
    map: Mmap,
    offset: i64,
    last_used: AtomicU32,
}

impl PackWindow {
    /// `in_window()`: we must promise at least one full hash after the offset is
    /// available from this window, otherwise the offset is not actually in this
    /// window and a different window (which has that one hash excess) must be
    /// used. This is to support the object header and delta base parsing
    /// routines below.
    fn covers(&self, offset: i64, rawsz: i64) -> bool {
        self.offset <= offset && offset + rawsz <= self.offset + self.map.len() as i64
    }

    fn in_use(self: &Arc<Self>) -> bool {
        Arc::strong_count(self) > 1
    }
}

/// `struct pack_window **w_curs`: keeps the current window in use until it is
/// dropped, which is `unuse_pack()`.
#[derive(Default)]
pub struct PackCursor(Option<Arc<PackWindow>>);

impl PackCursor {
    /// `unuse_pack()`
    pub fn unuse(&mut self) {
        self.0 = None;
    }
}

/// `struct pack_entry`
#[derive(Clone, Copy)]
pub struct PackEntry {
    pub offset: i64,
    pub p: &'static PackedGit,
}

/// `odb_pack_name()`: for example ".git/objects/pack/pack-1234..idx".
pub fn odb_pack_name(r: &Repository, hash: &ObjectId, ext: &str) -> Vec<u8> {
    xstrfmt!("{}/pack/pack-{}.{}", b(r.objects().source_path()), hash, ext)
}

static PACK_USED_CTR: AtomicU32 = AtomicU32::new(0);
static PACK_MMAP_CALLS: AtomicU32 = AtomicU32::new(0);
static PEAK_PACK_OPEN_WINDOWS: AtomicU32 = AtomicU32::new(0);
static PACK_OPEN_WINDOWS: AtomicU32 = AtomicU32::new(0);
static PACK_OPEN_FDS: AtomicU32 = AtomicU32::new(0);
static PACK_MAX_FDS: AtomicU32 = AtomicU32::new(0);
static PEAK_PACK_MAPPED: AtomicUsize = AtomicUsize::new(0);
static PACK_MAPPED: AtomicUsize = AtomicUsize::new(0);

/// `pack_report()`
pub fn pack_report(repo: &'static Repository) {
    // Upstream does not prepare the settings for the report.
    let (window_size, limit) = if repo.settings_prepared() {
        let s = repo.settings();
        (s.packed_git_window_size, s.packed_git_limit)
    } else {
        (0, 0)
    };
    // SAFETY: plain query.
    let pagesize = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    eprintf!(
        "pack_report: getpagesize()            = {:10}\n\
         pack_report: core.packedGitWindowSize = {:10}\n\
         pack_report: core.packedGitLimit      = {:10}\n",
        pagesize,
        window_size,
        limit
    );
    eprintf!(
        "pack_report: pack_used_ctr            = {:10}\n\
         pack_report: pack_mmap_calls          = {:10}\n\
         pack_report: pack_open_windows        = {:10} / {:10}\n\
         pack_report: pack_mapped              = {:10} / {:10}\n",
        PACK_USED_CTR.load(Relaxed),
        PACK_MMAP_CALLS.load(Relaxed),
        PACK_OPEN_WINDOWS.load(Relaxed),
        PEAK_PACK_OPEN_WINDOWS.load(Relaxed),
        PACK_MAPPED.load(Relaxed),
        PEAK_PACK_MAPPED.load(Relaxed)
    );
}

/// What [`load_idx`] found out about an index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IdxInfo {
    pub version: i32,
    pub num_objects: u32,
    pub crc_offset: usize,
}

/// `load_idx()`: checks the header and the size of a pack index.
pub fn load_idx(path: &[u8], hashsz: usize, idx: &[u8]) -> Option<IdxInfo> {
    if idx.len() < 4 * 256 + hashsz + hashsz {
        error!("index file {} is too small", b(path));
        return None;
    }
    let mut version = 1;
    if get_be32(idx, 0) == PACK_IDX_SIGNATURE {
        version = get_be32(idx, 4);
        if version != 2 {
            error!(
                "index file {} is version {} and is not supported by this binary (try upgrading GIT to a newer version)",
                b(path),
                version
            );
            return None;
        }
    }

    let fanout = if version > 1 { 8 } else { 0 }; // skip index header
    let Ok(nr) = objects_of_fanout(&idx[fanout..]) else {
        error!("non-monotonic index {}", b(path));
        return None;
    };

    // The products fit, since size_t has 64 bits.
    let n = nr as usize;
    let mut crc_offset = 0;
    if version == 1 {
        // Total size:
        //  - 256 index entries 4 bytes each
        //  - 24-byte entries * nr (object ID + 4-byte offset)
        //  - hash of the packfile
        //  - file checksum
        if idx.len() != 4 * 256 + hashsz + hashsz + n * (hashsz + 4) {
            error!("wrong index v1 file size in {}", b(path));
            return None;
        }
    } else {
        // Minimum size:
        //  - 8 bytes of header
        //  - 256 index entries 4 bytes each
        //  - object ID entry * nr
        //  - 4-byte crc entry * nr
        //  - 4-byte offset entry * nr
        //  - hash of the packfile
        //  - file checksum
        // And after the 4-byte offset table might be a
        // variable sized table containing 8-byte entries
        // for offsets larger than 2^31.
        let min_size = 8 + 4 * 256 + hashsz + hashsz + n * (hashsz + 4 + 4);
        let max_size = min_size + n.saturating_sub(1) * 8;
        if idx.len() < min_size || idx.len() > max_size {
            error!("wrong index v2 file size in {}", b(path));
            return None;
        }
        crc_offset = 8 + 4 * 256 + n * hashsz;
    }
    Some(IdxInfo { version: version as i32, num_objects: nr, crc_offset })
}

/// Where the name of an object is in an index that passed [`load_idx`]. The object has to be one of its `num_objects`.
fn object_name_at(version: i32, hashsz: usize, n: usize) -> usize {
    if version == 1 { 4 * 256 + (hashsz + 4) * n + 4 } else { 8 + 4 * 256 + hashsz * n }
}

/// The offset of an object in the pack, by an index with `nr` objects that passed [`load_idx`]. `None` if that index ends before.
fn object_offset(idx: &[u8], version: i32, hashsz: usize, nr: usize, n: usize) -> Option<i64> {
    // Unlike in C, a bad position from a corrupt reverse index is noticed.
    if n >= nr {
        return None;
    }
    if version == 1 {
        return Some(i64::from(get_be32(idx, 4 * 256 + (hashsz + 4) * n)));
    }
    let table = 4 * 256 + 8 + nr * (hashsz + 4);
    let off = get_be32(idx, table + 4 * n);
    if off & 0x8000_0000 == 0 {
        return Some(i64::from(off));
    }
    let at = table + nr * 4 + (off & 0x7fff_ffff) as usize * 8;
    index_has_offset_at(at, idx.len()).then(|| get_be64(idx, at) as i64)
}

/// Whether at least 8 bytes can be read at a position in the variable-length segment of the index (the 64-bit extended offset table).
fn index_has_offset_at(pos: usize, index_size: usize) -> bool {
    pos < index_size - 8
}

/// `unlink_pack_path()`: removes the .pack and associated extension files,
/// unless the pack is marked with ".keep" and `force_delete` is false.
pub fn unlink_pack_path(pack_name: &[u8], force_delete: bool) {
    let base = pack_name.strip_suffix(b".pack").unwrap_or(pack_name);
    if !force_delete && access(&[base, b".keep"].concat(), libc::F_OK) == 0 {
        return;
    }
    for ext in [".idx", ".pack", ".rev", ".keep", ".bitmap", ".promisor", ".mtimes"] {
        unlink(&[base, ext.as_bytes()].concat());
    }
}

fn get_max_fd_limit() -> u32 {
    let mut lim = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: fills the struct.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) } == 0 {
        return lim.rlim_cur as u32;
    }
    // SAFETY: plain query.
    let open_max = unsafe { libc::sysconf(libc::_SC_OPEN_MAX) };
    if open_max > 0 { open_max as u32 } else { 1 }
}

/// The packs of all sources, whether or not they have been prepared.
fn loaded_packs(r: &Repository) -> Vec<&'static PackedGit> {
    r.objects().source().files().dirs().iter().flat_map(|dir| dir.packed.loaded_packs()).collect()
}

/// `unuse_one_window()`
fn unuse_one_window(r: &Repository) -> bool {
    let mut lru: Option<(&'static PackedGit, usize, u32)> = None;
    for p in loaded_packs(r) {
        // From the most recently mapped one, as the list of C.
        for (i, w) in p.windows.borrow().iter().enumerate().rev() {
            let last_used = w.last_used.load(Relaxed);
            if !w.in_use() && lru.is_none_or(|(_, _, used)| last_used < used) {
                lru = Some((p, i, last_used));
            }
        }
    }
    let Some((p, i, _)) = lru else { return false };
    let w = p.windows.borrow_mut().remove(i);
    PACK_MAPPED.fetch_sub(w.map.len(), Relaxed);
    PACK_OPEN_WINDOWS.fetch_sub(1, Relaxed);
    true
}

/// `find_lru_pack()`: the LRU pack is the one with the oldest MRU window,
/// preferring packs with no used windows, or the oldest mtime if it has no
/// windows allocated.
#[derive(Default)]
struct LruPack {
    pack: Option<&'static PackedGit>,
    /// When its most recently used window was used, if it has windows.
    mru: Option<u32>,
    accept_windows_inuse: bool,
}

impl LruPack {
    fn consider(&mut self, p: &'static PackedGit) {
        let windows = p.windows.borrow();
        // Reject this pack if it has windows and the previously selected
        // one does not.  If this pack does not have windows, reject
        // it if the pack file is newer than the previously selected one.
        if let Some(lru) = self.pack
            && self.mru.is_none()
            && (!windows.is_empty() || p.mtime.get() > lru.mtime.get())
        {
            return;
        }
        let mut has_windows_inuse = false;
        let mut this_mru = windows.last().map(|w| w.last_used.load(Relaxed));
        for w in windows.iter().rev() {
            // Reject this pack if any of its windows are in use,
            // but the previously selected pack did not have any
            // inuse windows.  Otherwise, record that this pack
            // has windows in use.
            if w.in_use() {
                if !self.accept_windows_inuse {
                    return;
                }
                has_windows_inuse = true;
            }
            this_mru = this_mru.max(Some(w.last_used.load(Relaxed)));

            // Reject this pack if it has windows that have been
            // used more recently than the previously selected pack.
            // If the previously selected pack had windows inuse and
            // we have not encountered a window in this pack that is
            // inuse, skip this check since we prefer a pack with no
            // inuse windows to one that has inuse windows.
            if self.mru.is_some() && self.accept_windows_inuse == has_windows_inuse && this_mru > self.mru {
                return;
            }
        }
        self.mru = this_mru;
        self.pack = Some(p);
        self.accept_windows_inuse = has_windows_inuse;
    }
}

fn close_one_pack(r: &Repository) -> bool {
    let mut lru = LruPack { accept_windows_inuse: true, ..LruPack::default() };
    for p in loaded_packs(r) {
        if p.pack_fd.get() != -1 {
            lru.consider(p);
        }
    }
    lru.pack.is_some_and(PackedGit::close_pack_fd)
}

pub(crate) fn count_open_pack_fd() {
    PACK_OPEN_FDS.fetch_add(1, Relaxed);
}

fn pack_path_from_idx(idx_path: &[u8]) -> Vec<u8> {
    let Some(base) = idx_path.strip_suffix(b".idx") else {
        BUG!("idx path does not end in .idx: {}", b(idx_path));
    };
    [base, b".pack"].concat()
}

/// `unpack_object_header_buffer()`: the type, the size and the length of the
/// header, which is 0 if it is invalid.
pub fn unpack_object_header_buffer(buf: &[u8]) -> (i32, usize, usize) {
    let mut c = buf[0];
    let mut used = 1;
    let ty = i32::from((c >> 4) & 7);
    let mut size = usize::from(c & 15);
    let mut shift = 4;
    while c & 0x80 != 0 {
        // Each continuation byte adds 7 bits. Ensure shift won't
        // overflow size_t.
        if buf.len() <= used || usize::BITS - 7 < shift {
            error!("bad object header");
            return (ty, 0, 0);
        }
        c = buf[used];
        used += 1;
        size += usize::from(c & 0x7f) << shift;
        shift += 7;
    }
    (ty, size, used)
}

/// Why `parse_ofs_delta()` refuses an offset.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BadOfsDelta {
    Overflow,
    OutOfBound,
}

/// Decodes the reference of an `OBJ_OFS_DELTA` at `delta_obj_offset`, which is not
/// negative, to its base. `byte` returns the bytes that follow the header of the
/// object. C repeats this loop wherever it reads packs.
///
/// The distance can have any 64 bits; C relies on signed numbers wrapping.
pub fn parse_ofs_delta(delta_obj_offset: i64, mut byte: impl FnMut() -> u8) -> Result<i64, BadOfsDelta> {
    let mut c = byte();
    let mut distance = u64::from(c & 127);
    while c & 128 != 0 {
        distance = distance.checked_add(1).filter(|distance| distance >> 57 == 0).ok_or(BadOfsDelta::Overflow)?;
        c = byte();
        distance = (distance << 7) + u64::from(c & 127);
    }
    let distance = i64::try_from(distance).map_err(|_| BadOfsDelta::OutOfBound)?;
    Some(delta_obj_offset - distance).filter(|&base| 0 < base && base < delta_obj_offset).ok_or(BadOfsDelta::OutOfBound)
}

/// `struct delta_base_cache_entry`
struct DeltaBaseCacheEntry {
    data: Vec<u8>,
    ty: ObjectType,
    /// The position in `lru`.
    seq: u64,
}

/// A pack, which is identified by its address, and an offset.
type DeltaBaseCacheKey = (usize, i64);

#[derive(Default)]
struct DeltaBaseCache {
    map: HashMap<DeltaBaseCacheKey, DeltaBaseCacheEntry>,
    /// The oldest entry comes first.
    lru: BTreeMap<u64, DeltaBaseCacheKey>,
    next_seq: u64,
    /// `delta_base_cached`: the size of all entries.
    cached: usize,
}

static DELTA_BASE_CACHE: Mutex<Option<DeltaBaseCache>> = Mutex::new(None);

fn with_delta_base_cache<R>(f: impl FnOnce(&mut DeltaBaseCache) -> R) -> R {
    f(DELTA_BASE_CACHE.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_default())
}

impl DeltaBaseCache {
    fn detach(&mut self, key: &DeltaBaseCacheKey) -> Option<DeltaBaseCacheEntry> {
        let ent = self.map.remove(key)?;
        self.lru.remove(&ent.seq);
        self.cached -= ent.data.len();
        Some(ent)
    }

    fn add(&mut self, key: DeltaBaseCacheKey, data: Vec<u8>, limit: usize, ty: ObjectType) {
        // Check required to avoid redundant entries when more than one thread
        // is unpacking the same object, in unpack_entry() (since its phases I
        // and III might run concurrently across multiple threads).
        if self.map.contains_key(&key) {
            return;
        }
        self.cached += data.len();
        while self.cached > limit
            && let Some((_, oldest)) = self.lru.pop_first()
        {
            self.detach(&oldest);
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        self.lru.insert(seq, key);
        self.map.insert(key, DeltaBaseCacheEntry { data, ty, seq });
    }
}

pub fn clear_delta_base_cache() {
    with_delta_base_cache(|c| {
        c.map.clear();
        c.lru.clear();
        c.cached = 0;
    });
}

/// Enables extra checks when accessing packed objects.
pub static DO_CHECK_PACKED_OBJECT_CRC: AtomicBool = AtomicBool::new(false);

static PACK_ACCESS: TraceKey = TraceKey::new("GIT_TRACE_PACK_ACCESS");

/// Buffers up to this size are allocated at once. The size of an object may be
/// wrong, so larger ones only grow as data arrives.
const EAGER_ALLOC: usize = 1 << 20;

impl PackedGit {
    /// `alloc_packed_git()`: a pack without any information about it.
    pub fn alloc(repo: &'static Repository, pack_name: Vec<u8>) -> PackedGit {
        PackedGit {
            repo,
            pack_name,
            windows: RefCell::default(),
            pack_size: Cell::new(0),
            index_map: RefCell::default(),
            num_objects: Cell::new(0),
            crc_offset: Cell::new(0),
            bad_objects: RefCell::default(),
            index_version: Cell::new(0),
            mtime: Cell::new(0),
            pack_fd: Cell::new(-1),
            index: Cell::new(0),
            pack_local: Cell::new(false),
            pack_keep: Cell::new(false),
            pack_keep_in_core: Cell::new(false),
            pack_keep_in_core_open: Cell::new(false),
            freshened: Cell::new(false),
            do_not_close: Cell::new(false),
            pack_promisor: Cell::new(false),
            multi_pack_index: Cell::new(false),
            is_cruft: Cell::new(false),
            hash: Cell::new(repo.hash_algo().null_oid()),
            revindex: RefCell::default(),
            revindex_map: RefCell::default(),
            mtimes_map: RefCell::default(),
        }
    }

    /// `parse_pack_index()`: reads the index at `idx_path`, skipping most of the
    /// normal sanity checks (including whether we even have the matching .pack
    /// file). You probably want [`PackedGit::add`] instead.
    pub fn parse_pack_index(r: &'static Repository, hash: &ObjectId, idx_path: &[u8]) -> Option<&'static PackedGit> {
        let p = PackedGit::alloc(r, pack_path_from_idx(idx_path));
        p.hash.set(*hash);
        p.check_packed_git_idx(idx_path).then(|| &*Box::leak(Box::new(p)))
    }

    /// `add_packed_git()`: the pack with the given index, if it looks sane.
    pub fn add(r: &'static Repository, idx_path: &[u8], local: bool) -> Option<&'static PackedGit> {
        let base = idx_path.strip_suffix(b".idx")?;
        let exists = |ext: &[u8]| access(&[base, ext].concat(), libc::F_OK) == 0;
        let p = PackedGit::alloc(r, [base, b".pack"].concat());

        // Note that we have to check auxiliary data structures before we check
        // for the ".pack" file to exist to avoid races with a packfile that is
        // in the process of being deleted. The ".pack" file is unlinked before
        // its auxiliary data structures, so we know that we either get a
        // consistent snapshot of all data structures or that we'll fail to
        // stat(3p) the packfile itself and thus return `None`.
        p.pack_keep.set(exists(b".keep"));
        p.pack_promisor.set(exists(b".promisor"));
        p.is_cruft.set(exists(b".mtimes"));
        let st = stat(&p.pack_name).filter(|st| s_isreg(st.st_mode))?;

        // ok, it looks sane as far as we can check without
        // actually mapping the pack file.
        p.pack_size.set(st.st_size);
        p.pack_local.set(local);
        p.mtime.set(st.st_mtime);
        let algo = r.hash_algo();
        if let Some(start) = base.len().checked_sub(algo.hexsz())
            && let Some(oid) = crate::hex::get_oid_hex(&base[start..], algo)
        {
            p.hash.set(oid);
        }
        Some(Box::leak(Box::new(p)))
    }

    fn algo(&self) -> HashAlgo {
        self.repo.hash_algo()
    }

    fn rawsz(&self) -> usize {
        self.algo().rawsz()
    }

    /// `pack_basename()`: the name without any directory.
    pub fn basename(&self) -> &[u8] {
        self.pack_name.rsplit(|&c| c == b'/').next().unwrap_or_default()
    }

    /// The name of the pack with another extension than ".pack".
    pub(crate) fn sibling_path(&self, ext: &str) -> Vec<u8> {
        let Some(base) = self.pack_name.strip_suffix(b".pack") else {
            BUG!("pack_name does not end in .pack");
        };
        [base, ext.as_bytes()].concat()
    }

    /// Opens the index file at path, performs a couple of consistency checks, then
    /// records its information.
    fn check_packed_git_idx(&self, path: &[u8]) -> bool {
        let fd = git_open(path);
        if fd < 0 {
            return false;
        }
        let Some(st) = fstat(fd) else {
            close(fd);
            return false;
        };
        let idx_size = st.st_size as usize;
        if idx_size < 4 * 256 + 2 * self.rawsz() {
            close(fd);
            error!("index file {} is too small", b(path));
            return false;
        }
        let map = Mmap::map_or_die(fd, 0, idx_size);
        close(fd);
        let Some(info) = load_idx(path, self.rawsz(), &map) else { return false };
        self.crc_offset.set(info.crc_offset);
        self.index_version.set(info.version);
        self.num_objects.set(info.num_objects);
        *self.index_map.borrow_mut() = Some(map);
        true
    }

    /// `open_pack_index()`: maps the index unless that has been done already;
    /// false on failure.
    pub fn open_pack_index(&self) -> bool {
        self.index_map.borrow().is_some() || self.check_packed_git_idx(&self.sibling_path(".idx"))
    }

    /// `p->index_data`: access to the index if it is open.
    pub fn with_index<R>(&self, f: impl FnOnce(&[u8]) -> R) -> Option<R> {
        self.index_map.borrow().as_deref().map(f)
    }

    /// The version of the opened index.
    pub fn index_version(&self) -> i32 {
        self.index_version.get()
    }

    /// Where the checksums start in an index of version 2.
    pub fn crc_offset(&self) -> usize {
        self.crc_offset.get()
    }

    /// `get_pack_fanout()`: 0 if the index cannot be opened.
    pub fn get_pack_fanout(&self, value: u8) -> u32 {
        if !self.open_pack_index() {
            return 0;
        }
        let header = if self.index_version.get() > 1 { 8 } else { 0 };
        self.with_index(|idx| get_be32(idx, header + 4 * usize::from(value))).unwrap_or(0)
    }

    /// `close_pack_windows()`
    pub fn close_pack_windows(&self) {
        let mut windows = self.windows.borrow_mut();
        while let Some(w) = windows.pop() {
            if w.in_use() {
                die!("pack '{}' still has open windows to it", b(&self.pack_name));
            }
            PACK_MAPPED.fetch_sub(w.map.len(), Relaxed);
            PACK_OPEN_WINDOWS.fetch_sub(1, Relaxed);
        }
    }

    /// `close_pack_fd()`: whether it was open.
    pub fn close_pack_fd(&self) -> bool {
        if self.pack_fd.get() < 0 {
            return false;
        }
        close(self.pack_fd.replace(-1));
        PACK_OPEN_FDS.fetch_sub(1, Relaxed);
        true
    }

    /// `close_pack_index()`
    pub fn close_pack_index(&self) {
        *self.index_map.borrow_mut() = None;
    }

    /// `close_pack()`
    pub fn close(&self) {
        self.close_pack_windows();
        self.close_pack_fd();
        self.close_pack_index();
        *self.revindex.borrow_mut() = None;
        *self.revindex_map.borrow_mut() = None;
        *self.mtimes_map.borrow_mut() = None;
        self.bad_objects.borrow_mut().clear();
        // delta_base_cache_evict_entry()
        with_delta_base_cache(|c| {
            let keys: Vec<_> = c.map.keys().filter(|(p, _)| *p == self.address()).copied().collect();
            for key in keys {
                c.detach(&key);
            }
        });
    }

    fn address(&self) -> usize {
        std::ptr::from_ref(self).addr()
    }

    /// Do not call this directly as this leaks the descriptor on error;
    /// call `open_packed_git()` instead.
    fn open_packed_git_1(&self) -> bool {
        let name = b(&self.pack_name);
        if !self.open_pack_index() {
            error!("packfile {} index unavailable", name);
            return false;
        }

        if PACK_MAX_FDS.load(Relaxed) == 0 {
            // Save 3 for stdin/stdout/stderr, 22 for work
            PACK_MAX_FDS.store(get_max_fd_limit().saturating_sub(25).max(1), Relaxed);
        }
        while PACK_MAX_FDS.load(Relaxed) <= PACK_OPEN_FDS.load(Relaxed) {
            if !close_one_pack(self.repo) {
                break;
            }
        }

        let fd = git_open(&self.pack_name);
        if fd < 0 {
            return false;
        }
        self.pack_fd.set(fd);
        count_open_pack_fd();
        let Some(st) = fstat(fd) else { return false };

        // If we created the struct before we had the pack we lack size.
        if self.pack_size.get() == 0 {
            if !s_isreg(st.st_mode) {
                error!("packfile {} not a regular file", name);
                return false;
            }
            self.pack_size.set(st.st_size);
        } else if self.pack_size.get() != st.st_size {
            error!("packfile {} size changed", name);
            return false;
        }

        // Verify we recognize this pack file format.
        let mut hdr = [0; PACK_HEADER_SIZE];
        let read_result = read_in_full(fd, &mut hdr);
        if read_result < 0 {
            error_errno!("error reading from {}", name);
            return false;
        }
        if read_result != PACK_HEADER_SIZE as isize {
            error!("file {} is far too short to be a packfile", name);
            return false;
        }
        if get_be32(&hdr, 0) != PACK_SIGNATURE {
            error!("file {} is not a GIT packfile", name);
            return false;
        }
        if !pack_version_ok(get_be32(&hdr, 4)) {
            error!(
                "packfile {} is version {} and not supported (try upgrading GIT to a newer version)",
                name,
                get_be32(&hdr, 4)
            );
            return false;
        }

        // Verify the pack matches its index.
        if self.num_objects.get() != get_be32(&hdr, 8) {
            error!(
                "packfile {} claims to have {} objects while index indicates {} objects",
                name,
                get_be32(&hdr, 8),
                self.num_objects.get()
            );
            return false;
        }
        let rawsz = self.rawsz();
        let mut hash = [0; MAX_RAWSZ];
        let read_result = pread_in_full(fd, &mut hash[..rawsz], self.pack_size.get() - rawsz as i64);
        if read_result < 0 {
            error_errno!("error reading from {}", name);
            return false;
        }
        if read_result != rawsz as isize {
            error!("packfile {} signature is unavailable", name);
            return false;
        }
        if self.with_index(|idx| idx[idx.len() - 2 * rawsz..][..rawsz] == hash[..rawsz]) != Some(true) {
            error!("packfile {} does not match index", name);
            return false;
        }
        true
    }

    fn open_packed_git(&self) -> bool {
        if self.open_packed_git_1() {
            return true;
        }
        self.close_pack_fd();
        false
    }

    /// `is_pack_valid()`
    pub fn is_valid(&self) -> bool {
        // An already open pack is known to be valid.
        if self.pack_fd.get() != -1 {
            return true;
        }
        // If the pack has one window completely covering the
        // file size, the pack is known to be valid even if
        // the descriptor is not currently open.
        if self.windows.borrow().last().is_some_and(|w| w.offset == 0 && w.map.len() as i64 == self.pack_size.get()) {
            return true;
        }
        // Force the pack to open to prove its valid.
        self.open_packed_git()
    }

    /// `use_pack()`: the mapped data from `offset`, which has at least the size of
    /// a hash. Dies if it cannot be accessed.
    pub fn use_pack<'c>(&self, cursor: &'c mut PackCursor, offset: i64) -> &'c [u8] {
        let rawsz = self.rawsz() as i64;
        // Since packfiles end in a hash of their content and it's
        // pointless to ask for an offset into the middle of that
        // hash, and the covers function above wouldn't match
        // don't allow an offset too close to the end of the file.
        if self.pack_size.get() == 0 && self.pack_fd.get() == -1 && !self.open_packed_git() {
            die!(raw "packfile {} cannot be accessed", b(&self.pack_name));
        }
        if offset as u64 > (self.pack_size.get() - rawsz) as u64 {
            die!("offset beyond end of packfile (truncated pack?)");
        }
        if offset < 0 {
            die!("offset before end of packfile (broken .idx?)");
        }

        if !cursor.0.as_ref().is_some_and(|w| w.covers(offset, rawsz)) {
            cursor.0 = None;
            let found = self.windows.borrow().iter().rev().find(|w| w.covers(offset, rawsz)).cloned();
            let win = found.unwrap_or_else(|| self.map_window(offset));
            win.last_used.store(PACK_USED_CTR.fetch_add(1, Relaxed), Relaxed);
            cursor.0 = Some(win);
        }
        let win = cursor.0.as_ref().expect("just set");
        &win.map[(offset - win.offset) as usize..]
    }

    fn map_window(&self, offset: i64) -> Arc<PackWindow> {
        let (window_size, limit) = {
            let s = self.repo.settings();
            (s.packed_git_window_size, s.packed_git_limit)
        };
        let window_align = (window_size / 2) as i64;
        if self.pack_fd.get() == -1 && !self.open_packed_git() {
            die!(raw "packfile {} cannot be accessed", b(&self.pack_name));
        }
        let win_offset = (offset / window_align) * window_align;
        let len = (self.pack_size.get() - win_offset).min(window_size as i64) as usize;
        PACK_MAPPED.fetch_add(len, Relaxed);
        while limit < PACK_MAPPED.load(Relaxed) {
            if !unuse_one_window(self.repo) {
                break;
            }
        }
        let Some(map) = Mmap::map(self.pack_fd.get(), win_offset, len) else {
            let hint = if errno() == libc::ENOMEM && cfg!(target_os = "linux") {
                ", check sys.vm.max_map_count and/or RLIMIT_DATA"
            } else {
                ""
            };
            die_errno!("packfile {} cannot be mapped{}", b(&self.pack_name), hint);
        };
        if win_offset == 0 && len as i64 == self.pack_size.get() && !self.do_not_close.get() {
            self.close_pack_fd();
        }
        PACK_MMAP_CALLS.fetch_add(1, Relaxed);
        PACK_OPEN_WINDOWS.fetch_add(1, Relaxed);
        PEAK_PACK_MAPPED.fetch_max(PACK_MAPPED.load(Relaxed), Relaxed);
        PEAK_PACK_OPEN_WINDOWS.fetch_max(PACK_OPEN_WINDOWS.load(Relaxed), Relaxed);
        let win = Arc::new(PackWindow { map, offset: win_offset, last_used: AtomicU32::new(0) });
        self.windows.borrow_mut().push(Arc::clone(&win));
        win
    }

    /// `get_size_from_delta()`: reads a delta object's header at curpos (already
    /// inflated as needed) and returns the size of the result object (the
    /// post-application target).
    pub fn get_size_from_delta(&self, cursor: &mut PackCursor, mut curpos: i64) -> Option<usize> {
        let mut delta_head = [0; 20];
        let mut filled = 0;
        let mut stream = GitZstream::inflate_init();
        let mut status = Z_OK;
        while (status == Z_OK || status == Z_BUF_ERROR) && filled < delta_head.len() {
            let input = self.use_pack(cursor, curpos);
            // The cursor keeps the window available throughout the unlocked
            // execution, since windows in use are not disposed of.
            //
            // Other worrying sections could be the call to close_pack_fd(),
            // which can close packs even with in-use windows, and to
            // Odb::reprepare(). Regarding the former, mmap doc says:
            // "closing the file descriptor does not unmap the region". And
            // for the latter, it won't re-open already available packs.
            obj_read_unlock();
            let io = stream.inflate(input, &mut delta_head[filled..], Z_FINISH);
            obj_read_lock();
            curpos += io.consumed as i64;
            filled += io.produced;
            status = io.status;
        }
        stream.inflate_end();
        if status != Z_STREAM_END && filled != delta_head.len() {
            error!("delta data unpack-initial failed");
            return None;
        }

        // Examine the initial part of the delta to figure out
        // the result size.
        let mut pos = 0;
        get_delta_hdr_size(&delta_head, &mut pos); // ignore base size
        let size = get_delta_hdr_size(&delta_head, &mut pos);
        if pos > filled {
            // C takes the rest of the header from uninitialised memory.
            error!("delta data unpack-initial failed");
            return None;
        }
        Some(size).filter(|&size| size != 0)
    }

    /// `unpack_object_header()`: the type, which may be invalid, and the size.
    /// Advances curpos past the header.
    pub fn unpack_object_header(&self, cursor: &mut PackCursor, curpos: &mut i64) -> (i32, usize) {
        // use_pack() assures us we have the hash size available as a range
        // that we can look at.  With our object header encoding
        // the maximum deflated object size is 2^137, which is just
        // insane, so we know won't exceed what we have been given.
        let (ty, size, used) = unpack_object_header_buffer(self.use_pack(cursor, *curpos));
        if used == 0 {
            return (OBJ_BAD, size);
        }
        *curpos += used as i64;
        (ty, size)
    }

    /// `mark_bad_packed_object()`
    pub fn mark_bad_object(&self, oid: &ObjectId) {
        self.bad_objects.borrow_mut().insert(*oid);
    }

    /// Whether [`PackedGit::mark_bad_object`] was called for the object.
    pub fn is_bad_object(&self, oid: &ObjectId) -> bool {
        self.bad_objects.borrow().contains(oid)
    }

    /// `get_delta_base()`: the offset of the base, if it is valid. Advances curpos
    /// past the reference to it.
    pub fn get_delta_base(
        &self,
        cursor: &mut PackCursor,
        curpos: &mut i64,
        ty: i32,
        delta_obj_offset: i64,
    ) -> Option<i64> {
        let base_info = self.use_pack(cursor, *curpos);
        // use_pack() assured us we have the hash size
        // as a range that we can look at without walking off the
        // end of the mapped window. An OFS_DELTA longer than the hash size
        // is stupid, as then a REF_DELTA would be smaller to store.
        if ty == OBJ_OFS_DELTA {
            let mut used = 0;
            let base_offset = parse_ofs_delta(delta_obj_offset, || {
                used += 1;
                base_info[used - 1]
            })
            .ok()?;
            *curpos += used as i64;
            Some(base_offset)
        } else if ty == OBJ_REF_DELTA {
            // The base entry _must_ be in the same pack
            let oid = ObjectId::from_raw(base_info, self.algo());
            *curpos += self.rawsz() as i64;
            self.find_pack_entry_one(&oid)
        } else {
            die!("I am totally screwed");
        }
    }

    /// Like `get_delta_base()`, but we return the name instead of the pack
    /// offset. This means it is cheaper for REF deltas (we do not have to do
    /// the final object lookup), but more expensive for OFS deltas (we
    /// have to load the revidx to convert the offset back into a name).
    fn get_delta_base_oid(
        &self,
        cursor: &mut PackCursor,
        mut curpos: i64,
        ty: i32,
        delta_obj_offset: i64,
    ) -> Option<ObjectId> {
        if ty == OBJ_REF_DELTA {
            return Some(ObjectId::from_raw(self.use_pack(cursor, curpos), self.algo()));
        }
        let base_offset = self.get_delta_base(cursor, &mut curpos, ty, delta_obj_offset)?;
        let base_pos = self.offset_to_pack_pos(base_offset)?;
        self.nth_packed_object_id(self.pack_pos_to_index(base_pos))
    }

    fn retry_bad_packed_offset(&self, obj_offset: i64) -> i32 {
        let Some(pos) = self.offset_to_pack_pos(obj_offset) else { return OBJ_BAD };
        let Some(oid) = self.nth_packed_object_id(self.pack_pos_to_index(pos)) else { return OBJ_BAD };
        self.mark_bad_object(&oid);
        self.repo.objects().object_type(&oid).map_or(OBJ_BAD, |ty| ty as i32)
    }

    /// `packed_to_object_type()`: follows the deltas to the type of the object, or
    /// `OBJ_BAD`.
    fn packed_to_object_type(&self, mut obj_offset: i64, mut ty: i32, cursor: &mut PackCursor, mut curpos: i64) -> i32 {
        let mut poi_stack = Vec::new();
        while is_delta(ty) {
            // Push the object we're going to leave behind
            poi_stack.push(obj_offset);
            // If parsing the base offset fails, just unwind
            let base_offset = self.get_delta_base(cursor, &mut curpos, ty, obj_offset);
            if let Some(base_offset) = base_offset {
                curpos = base_offset;
                obj_offset = base_offset;
                ty = self.unpack_object_header(cursor, &mut curpos).0;
                if ty > OBJ_NONE {
                    continue;
                }
                // If getting the base itself fails, we first
                // retry the base, otherwise unwind
                ty = self.retry_bad_packed_offset(base_offset);
                if ty > OBJ_NONE {
                    return ty;
                }
            }
            while let Some(obj_offset) = poi_stack.pop() {
                ty = self.retry_bad_packed_offset(obj_offset);
                if ty > OBJ_NONE {
                    return ty;
                }
            }
            return OBJ_BAD;
        }
        if ty != OBJ_BAD && full_object_type(ty).is_none() {
            error!("unknown object type {} at offset {} in {}", ty, obj_offset, b(&self.pack_name));
            return OBJ_BAD;
        }
        ty
    }

    fn cache_or_unpack_entry(&self, base_offset: i64) -> Option<(ObjectType, Vec<u8>)> {
        let cached =
            with_delta_base_cache(|c| c.map.get(&(self.address(), base_offset)).map(|ent| (ent.ty, ent.data.clone())));
        cached.or_else(|| self.unpack_entry(base_offset))
    }

    /// `packed_object_info_with_index_pos()`: the position in the index is an
    /// optimization for callers that know it. False if the object is corrupt.
    pub fn packed_object_info(
        &'static self,
        source: Option<&'static OdbSourcePacked>,
        obj_offset: i64,
        maybe_index_pos: Option<u32>,
        oi: &mut ObjectInfo,
    ) -> bool {
        let mut cursor = PackCursor::default();
        let mut curpos = obj_offset;
        let mut ty = OBJ_NONE;
        let mut size = 0;

        // We always get the representation type, but only convert it to
        // a "real" type later if the caller is interested.
        if oi.wants(WANT_CONTENT) {
            match self.cache_or_unpack_entry(obj_offset) {
                Some((full, data)) => {
                    ty = full as i32;
                    oi.size = data.len();
                    oi.content = Some(data);
                }
                // C only notices this if the type is wanted, and otherwise
                // returns no content without an error.
                None => {
                    oi.content = None;
                    return false;
                }
            }
        } else if oi.wants(WANT_SIZE | WANT_TYPE | WANT_DELTA_BASE) {
            (ty, size) = self.unpack_object_header(&mut cursor, &mut curpos);
        }

        if !oi.wants(WANT_CONTENT) && oi.wants(WANT_SIZE) {
            if is_delta(ty) {
                let mut tmp_pos = curpos;
                if self.get_delta_base(&mut cursor, &mut tmp_pos, ty, obj_offset).is_none() {
                    return false;
                }
                let Some(target) = self.get_size_from_delta(&mut cursor, tmp_pos) else { return false };
                size = target;
            }
            oi.size = size;
        }

        let mut pack_pos = 0;
        if oi.wants(WANT_DISK_SIZE) || (oi.wants(WANT_MTIME) && self.is_cruft.get()) {
            let Some(pos) = self.offset_to_pack_pos(obj_offset) else {
                error!("could not find object at offset {} in pack {}", obj_offset, b(&self.pack_name));
                return false;
            };
            pack_pos = pos;
        }
        if oi.wants(WANT_DISK_SIZE) {
            oi.disk_size = self.pack_pos_to_offset(pack_pos + 1) - obj_offset;
        }
        if oi.wants(WANT_MTIME) {
            oi.mtime = if self.is_cruft.get() {
                if !self.load_pack_mtimes() {
                    die!("could not load .mtimes for cruft pack '{}'", b(self.basename()));
                }
                let index_pos = maybe_index_pos.unwrap_or_else(|| self.pack_pos_to_index(pack_pos));
                i64::from(self.nth_packed_mtime(index_pos))
            } else {
                self.mtime.get()
            };
        }

        if oi.wants(WANT_TYPE) {
            let ptot = self.packed_to_object_type(obj_offset, ty, &mut cursor, curpos);
            let Some(full) = full_object_type(ptot) else { return false };
            oi.type_ = full;
        }

        if oi.wants(WANT_DELTA_BASE) {
            oi.delta_base_oid = Some(if is_delta(ty) {
                match self.get_delta_base_oid(&mut cursor, curpos, ty, obj_offset) {
                    Some(oid) => oid,
                    None => return false,
                }
            } else {
                self.algo().null_oid()
            });
        }

        if oi.wants(WANT_SOURCE) {
            let Some(source) = source else { BUG!("cannot request source without an owning source") };
            let kind = match ty {
                OBJ_NONE => PackedObjectType::Unknown,
                OBJ_REF_DELTA => PackedObjectType::RefDelta,
                OBJ_OFS_DELTA => PackedObjectType::OfsDelta,
                _ => PackedObjectType::Full,
            };
            oi.source = Some(SourceInfo { source, packed: Some((self, obj_offset, kind)) });
        }
        true
    }

    /// `unpack_compressed_entry()`: inflates exactly `size` bytes.
    pub fn unpack_compressed_entry(&self, cursor: &mut PackCursor, mut curpos: i64, size: usize) -> Option<Vec<u8>> {
        // One more byte, to notice when the payload is larger than it should be.
        let mut buffer = xmallocz_gently(size)?;
        let total = size + 1;
        buffer.resize(total.min(EAGER_ALLOC), 0);
        let mut stream = GitZstream::inflate_init();
        let mut filled = 0;
        let status = loop {
            if filled == buffer.len() {
                buffer.resize(total.min(buffer.len() * 2), 0);
            }
            let input = self.use_pack(cursor, curpos);
            // The cursor keeps the window available throughout the unlocked
            // execution; see get_size_from_delta().
            obj_read_unlock();
            let io = stream.inflate(input, &mut buffer[filled..], Z_FINISH);
            obj_read_lock();
            filled += io.produced;
            if filled == total {
                break io.status; // the payload is larger than it should be
            }
            curpos += io.consumed as i64;
            if io.status != Z_OK && io.status != Z_BUF_ERROR {
                break io.status;
            }
        };
        stream.inflate_end();
        if status != Z_STREAM_END || filled != size {
            return None;
        }
        buffer.truncate(size);
        Some(buffer)
    }

    /// `unpack_entry()`: the type and contents of the object at the offset, or
    /// `None` after reporting what is wrong with it.
    pub fn unpack_entry(&self, obj_offset: i64) -> Option<(ObjectType, Vec<u8>)> {
        struct StackEntry {
            obj_offset: i64,
            curpos: i64,
            size: usize,
        }
        let mut obj_offset = obj_offset;
        let mut cursor = PackCursor::default();
        let mut curpos = obj_offset;
        let mut data = None;
        let mut size = 0;
        let mut ty;
        let mut delta_stack: Vec<StackEntry> = Vec::new();
        let mut base_from_cache = false;
        let delta_base_cache_limit = self.repo.settings().delta_base_cache_limit;

        trace_printf_key!(&PACK_ACCESS, "{} {}\n", b(&self.pack_name), obj_offset);

        // PHASE 1: drill down to the innermost base object
        loop {
            if let Some(ent) = with_delta_base_cache(|c| c.detach(&(self.address(), curpos))) {
                ty = ent.ty as i32;
                data = Some(ent.data);
                base_from_cache = true;
                break;
            }

            if DO_CHECK_PACKED_OBJECT_CRC.load(Relaxed) && self.index_version.get() > 1 {
                let Some(pack_pos) = self.offset_to_pack_pos(obj_offset) else {
                    error!("could not find object at offset {} in pack {}", obj_offset, b(&self.pack_name));
                    return None;
                };
                let len = self.pack_pos_to_offset(pack_pos + 1) - obj_offset;
                let index_pos = self.pack_pos_to_index(pack_pos);
                if !self.check_pack_crc(&mut cursor, obj_offset, len, index_pos) {
                    let oid = self.nth_packed_object_id(index_pos)?;
                    error!(raw "bad packed object CRC for {}", oid);
                    self.mark_bad_object(&oid);
                    return None;
                }
            }

            (ty, size) = self.unpack_object_header(&mut cursor, &mut curpos);
            if !is_delta(ty) {
                break;
            }

            let Some(base_offset) = self.get_delta_base(&mut cursor, &mut curpos, ty, obj_offset) else {
                error!("failed to validate delta base reference at offset {} from {}", curpos, b(&self.pack_name));
                // bail to phase 2, in hopes of recovery
                break;
            };

            // push object, proceed to base
            delta_stack.push(StackEntry { obj_offset, curpos, size });
            obj_offset = base_offset;
            curpos = base_offset;
        }

        // PHASE 2: handle the base
        let mut full = full_object_type(ty);
        if full.is_some() {
            if !base_from_cache {
                data = self.unpack_compressed_entry(&mut cursor, curpos, size);
            }
        } else if !is_delta(ty) {
            error!("unknown object type {} at offset {} in {}", ty, obj_offset, b(&self.pack_name));
        }

        // PHASE 3: apply deltas in order

        // invariants:
        //   'data' holds the base data, or None if there was corruption
        while let Some(delta) = delta_stack.pop() {
            let mut base = data.take();
            let base_obj_offset = std::mem::replace(&mut obj_offset, delta.obj_offset);
            let mut external_base = false;

            // We're probably in deep shit, but let's try to fetch
            // the required base anyway from another pack or loose.
            // This is costly but should happen only in the presence
            // of a corrupted pack, and is better than failing outright.
            if base.is_none()
                && let Some(pos) = self.offset_to_pack_pos(base_obj_offset)
                && let Some(base_oid) = self.nth_packed_object_id(self.pack_pos_to_index(pos))
            {
                error!(
                    "failed to read delta base object {} at offset {} from {}",
                    base_oid,
                    base_obj_offset,
                    b(&self.pack_name)
                );
                self.mark_bad_object(&base_oid);
                let mut oi = ObjectInfo::new(WANT_TYPE | WANT_SIZE | WANT_CONTENT);
                if self.repo.objects().read_object_info(&base_oid, Some(&mut oi), 0).is_ok() {
                    full = Some(oi.type_);
                    base = oi.content;
                }
                external_base = true;
            }

            let (Some(base), Some(base_type)) = (base, full) else { continue };
            match self.unpack_compressed_entry(&mut cursor, delta.curpos, delta.size) {
                None => {
                    error!("failed to unpack compressed delta at offset {} from {}", delta.curpos, b(&self.pack_name));
                }
                Some(delta_data) => {
                    // If we could not apply the delta; warn the user, but
                    // keep going. Our failure will be noticed either in
                    // the next iteration of the loop, or if this is the
                    // final delta, in the caller when we return None.
                    // Those code paths will take care of making a more
                    // explicit warning and retrying with another copy of
                    // the object.
                    data = patch_delta(&base, &delta_data);
                    if data.is_none() {
                        error!(raw "failed to apply delta");
                    }
                }
            }

            // The base stays ours until here, because
            // unpack_compressed_entry() momentarily releases the lock, giving
            // another thread the chance to change the cache.
            if !external_base {
                let key = (self.address(), base_obj_offset);
                with_delta_base_cache(|c| c.add(key, base, delta_base_cache_limit, base_type));
            }
        }
        Some((full?, data?))
    }

    /// `bsearch_pack()`: the position in the index, which must be open. `Err` is
    /// where the name would be.
    pub fn bsearch(&self, oid: &ObjectId) -> Result<u32, u32> {
        let hashsz = self.rawsz();
        self.with_index(|idx| {
            if self.index_version.get() == 1 {
                bsearch_hash(oid.raw(), self.algo(), idx, &idx[4 * 256 + 4..], hashsz + 4)
            } else {
                bsearch_hash(oid.raw(), self.algo(), &idx[8..], &idx[4 * 256 + 8..], hashsz)
            }
        })
        .unwrap_or_else(|| BUG!("bsearch_pack called without a valid pack-index"))
    }

    /// `nth_packed_object_id()`: opens the index if necessary.
    pub fn nth_packed_object_id(&self, n: u32) -> Option<ObjectId> {
        if !self.open_pack_index() || n >= self.num_objects.get() {
            return None;
        }
        let (n, hashsz) = (n as usize, self.rawsz());
        let at = object_name_at(self.index_version.get(), hashsz, n);
        self.with_index(|idx| ObjectId::from_raw(&idx[at..], self.algo()))
    }

    /// `check_pack_index_ptr()`: makes sure that at least 8 bytes can be read at a
    /// position in the variable-length segment of the index (the 64-bit
    /// extended offset table).
    pub fn check_pack_index_pos(&self, pos: usize, index_size: usize) {
        if !index_has_offset_at(pos, index_size) {
            die!("offset beyond end of pack index for {} (truncated index?)", b(&self.pack_name));
        }
    }

    /// `nth_packed_object_offset()`: the index must already be open.
    pub fn nth_packed_object_offset(&self, n: u32) -> i64 {
        let (n, hashsz, nr) = (n as usize, self.rawsz(), self.num_objects.get() as usize);
        self.with_index(|idx| {
            object_offset(idx, self.index_version.get(), hashsz, nr, n).unwrap_or_else(|| {
                die!("offset beyond end of pack index for {} (truncated index?)", b(&self.pack_name))
            })
        })
        .unwrap_or_else(|| BUG!("nth_packed_object_offset called without a valid pack-index"))
    }

    /// `find_pack_entry_one()`: the offset of the object if it is in this pack.
    pub fn find_pack_entry_one(&self, oid: &ObjectId) -> Option<i64> {
        if !self.open_pack_index() {
            return None;
        }
        let pos = self.bsearch(oid).ok()?;
        Some(self.nth_packed_object_offset(pos)).filter(|&offset| offset != 0)
    }

    /// `packfile_fill_entry()`: `bad_pack` is set, if it is not yet, when the
    /// object is known to be corrupt.
    pub fn fill_entry(
        &'static self,
        oid: &ObjectId,
        bad_pack: Option<&mut Option<&'static PackedGit>>,
    ) -> Option<PackEntry> {
        if self.is_bad_object(oid) {
            if let Some(bad_pack) = bad_pack {
                bad_pack.get_or_insert(self);
            }
            return None;
        }
        let offset = self.find_pack_entry_one(oid)?;
        // We are about to tell the caller where they can locate the
        // requested object.  We better make sure the packfile is
        // still here and can be accessed before supplying that
        // answer, as it may have been deleted since the index was
        // loaded!
        self.is_valid().then_some(PackEntry { offset, p: self })
    }

    /// `for_each_object_in_pack()`: `cb` gets the position in the index. By
    /// default, the objects are visited in that order.
    pub fn for_each_object(
        &'static self,
        flags: u32,
        cb: &mut dyn FnMut(&ObjectId, &'static PackedGit, u32) -> i32,
    ) -> i32 {
        let pack_order = flags & ODB_FOR_EACH_OBJECT_PACK_ORDER != 0;
        if pack_order && !self.load_pack_revindex() {
            return -1;
        }
        for i in 0..self.num_objects.get() {
            let index_pos = if pack_order { self.pack_pos_to_index(i) } else { i };
            let Some(oid) = self.nth_packed_object_id(index_pos) else {
                return error!("unable to get sha1 of object {} in {}", index_pos, b(&self.pack_name));
            };
            let r = cb(&oid, self, index_pos);
            if r != 0 {
                return r;
            }
        }
        0
    }

    /// `packfile_read_object_stream()`: only for large objects that are not stored
    /// as deltas.
    pub fn read_object_stream(&'static self, oid: &ObjectId, offset: i64) -> Option<OdbStream> {
        let mut pos = offset;
        let (ty, size) = self.unpack_object_header(&mut PackCursor::default(), &mut pos);
        if self.repo.big_file_threshold() >= size as u64 {
            return None;
        }
        if ty == OBJ_BAD {
            self.mark_bad_object(oid);
        }
        // we do not do deltas for now
        let ty = full_object_type(ty)?;
        let reader = PackedReadStream { pack: self, state: ReadState::Uninitialized, pos };
        Some(OdbStream::new(ty, size, Box::new(reader)))
    }
}

enum ReadState {
    Uninitialized,
    InUse(GitZstream),
    Done,
    Error,
}

/// `struct odb_packed_read_stream`
struct PackedReadStream {
    pack: &'static PackedGit,
    state: ReadState,
    pos: i64,
}

impl StreamReader for PackedReadStream {
    fn read(&mut self, buf: &mut [u8]) -> isize {
        if let ReadState::Uninitialized = self.state {
            self.state = ReadState::InUse(GitZstream::inflate_init());
        }
        let stream = match &mut self.state {
            ReadState::InUse(stream) => stream,
            ReadState::Done => return 0,
            _ => return -1,
        };
        let mut total_read = 0;
        while total_read < buf.len() {
            let mut cursor = PackCursor::default();
            let mapped = self.pack.use_pack(&mut cursor, self.pos);
            let io = stream.inflate(mapped, &mut buf[total_read..], Z_FINISH);
            self.pos += io.consumed as i64;
            total_read += io.produced;
            if io.status == Z_STREAM_END {
                self.state = ReadState::Done;
                break;
            }
            // Unlike the loose object case, we do not have to worry here
            // about running out of input bytes and spinning infinitely. If
            // we get Z_BUF_ERROR due to too few input bytes, then we'll
            // replenish them in the next use_pack() call when we loop. If
            // we truly hit the end of the pack (i.e., because it's corrupt
            // or truncated), then use_pack() catches that and will die().
            if io.status != Z_OK && io.status != Z_BUF_ERROR {
                self.state = ReadState::Error;
                return -1;
            }
        }
        total_read as isize
    }
}

/// `repo_for_each_pack()`: the packs from all object directories, including
/// those covered by multi-pack indices.
pub fn repo_packs(r: &Repository) -> Vec<&'static PackedGit> {
    r.objects().source().files().dirs().iter().flat_map(|dir| dir.packed.get_packs()).collect()
}

pub const PACKDIR_FILE_PACK: u32 = 1;
pub const PACKDIR_FILE_IDX: u32 = 2;
pub const PACKDIR_FILE_GARBAGE: u32 = 4;

/// `for_each_file_in_pack_subdir()`: `cb` gets the full path and the name.
pub fn for_each_file_in_pack_subdir(objdir: &[u8], subdir: Option<&str>, cb: &mut dyn FnMut(&[u8], &[u8])) {
    let mut path = [objdir, b"/pack"].concat();
    if let Some(subdir) = subdir {
        addf!(path, "/{}", subdir);
    }
    let Some(dir) = crate::dir::read_dir(&path) else {
        if errno() != libc::ENOENT {
            error_errno!("unable to open object pack directory: {}", b(&path));
        }
        return;
    };
    path.push(b'/');
    let dirnamelen = path.len();
    for entry in dir {
        path.truncate(dirnamelen);
        path.extend_from_slice(&entry.name);
        cb(&path, &entry.name);
    }
}

/// `for_each_file_in_pack_dir()`
pub fn for_each_file_in_pack_dir(objdir: &[u8], cb: &mut dyn FnMut(&[u8], &[u8])) {
    for_each_file_in_pack_subdir(objdir, None, cb);
}

/// `has_object_pack()`
pub fn has_object_pack(r: &Repository, oid: &ObjectId) -> bool {
    use crate::odb::source::OdbSource;
    r.objects().source().files().dirs().iter().any(|dir| dir.packed.read_object_info(oid, None, 0, None).is_ok())
}

/// `has_object_kept_pack()`: `flags` are the `KEPT_PACK_*` constants.
pub fn has_object_kept_pack(r: &Repository, oid: &ObjectId, flags: u32) -> bool {
    let dirs = r.objects().source().files().dirs();
    dirs.iter().any(|dir| dir.packed.kept_pack_cache(flags).iter().any(|p| p.fill_entry(oid, None).is_some()))
}

/// `is_promisor_object()`: whether an object in a promisor packfile is or refers
/// to the given object.
pub fn is_promisor_object(r: &'static Repository, oid: &ObjectId) -> bool {
    thread_local! {
        static PROMISOR_OBJECTS: RefCell<Option<OidSet>> = const { RefCell::new(None) };
    }
    if PROMISOR_OBJECTS.with_borrow(Option::is_none) {
        let mut set = OidSet::default();
        if crate::promisor_remote::repo_has_promisor_remote(r) {
            let opts = crate::odb::ForEachObjectOptions {
                flags: ODB_FOR_EACH_OBJECT_PROMISOR_ONLY | ODB_FOR_EACH_OBJECT_PACK_ORDER,
                ..Default::default()
            };
            r.objects().for_each_object(None, &opts, &mut |oid, _| add_promisor_object(r, oid, &mut set));
        }
        PROMISOR_OBJECTS.set(Some(set));
    }
    PROMISOR_OBJECTS.with_borrow(|set| set.as_ref().is_some_and(|set| set.contains(oid)))
}

fn add_promisor_object(r: &'static Repository, oid: &ObjectId, set: &mut OidSet) -> i32 {
    let parsed = r.lookup_object(oid).filter(|obj| obj.parsed());
    let we_parsed_object = parsed.is_none();
    let Some(obj) = parsed.or_else(|| r.parse_object_with_flags(oid, PARSE_OBJECT_SKIP_HASH_CHECK)) else { return 1 };
    set.insert(*oid);

    // If this is a tree, commit, or tag, the objects it refers
    // to are also promisor objects. (Blobs refer to no objects.)
    if let Some(tree) = obj.as_tree() {
        let buffer = tree.buffer().unwrap_or_default();
        // Error messages are given when packs are
        // verified, so do not print any here.
        let Some(mut desc) = TreeDesc::new_gently(oid.algo(), &buffer, 0) else { return 0 };
        while let Some(entry) = desc.next_entry_gently() {
            set.insert(entry.oid);
        }
        if we_parsed_object {
            tree.free_buffer();
        }
    } else if let Some(commit) = obj.as_commit() {
        if let Some(tree) = commit.tree_oid(r) {
            set.insert(tree);
        }
        for parent in list_iter(commit.parents()) {
            set.insert(parent.object.oid);
        }
    } else if let Some(tag) = obj.as_tag() {
        set.insert(tag.tagged_oid());
    }
    0
}

/// `parse_pack_header_option()`: turns the argument of `--pack_header` into the
/// matching bytes we'd find in a pack.
pub fn parse_pack_header_option(arg: &[u8]) -> Option<[u8; PACK_HEADER_SIZE]> {
    let (version, used) = crate::cstdlib::strtoumax(arg);
    let rest = arg[used..].strip_prefix(b",")?;
    let (entries, used) = crate::cstdlib::strtoumax(rest);
    if used != rest.len() {
        return None;
    }
    let mut hdr = [0; PACK_HEADER_SIZE];
    hdr[..4].copy_from_slice(&PACK_SIGNATURE.to_be_bytes());
    hdr[4..8].copy_from_slice(&(version as u32).to_be_bytes());
    hdr[8..].copy_from_slice(&(entries as u32).to_be_bytes());
    Some(hdr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn object_headers() {
        assert_eq!(unpack_object_header_buffer(&[0x35]), (3, 5, 1));
        assert_eq!(unpack_object_header_buffer(&[0xb5, 0x01]), (3, 5 + 16, 2));
        // Truncated, or too large for size_t
        assert_eq!(unpack_object_header_buffer(&[0xb5]).2, 0);
        assert_eq!(unpack_object_header_buffer(&[0xff; 20]).2, 0);
    }

    #[test]
    fn pack_header_option() {
        assert_eq!(parse_pack_header_option(b"2,258"), Some(*b"PACK\0\0\0\x02\0\0\x01\x02"));
        assert_eq!(parse_pack_header_option(b"2"), None);
        assert_eq!(parse_pack_header_option(b"2,3x"), None);
    }

    #[test]
    fn delta_base_cache_drops_the_oldest() {
        let mut c = DeltaBaseCache::default();
        for i in 0..4 {
            c.add((1, i), vec![0; 10], 25, ObjectType::Blob);
        }
        assert_eq!(c.cached, 20);
        assert!(c.detach(&(1, 1)).is_none());
        assert_eq!(c.detach(&(1, 2)).unwrap().data.len(), 10);
        assert_eq!((c.cached, c.lru.len(), c.map.len()), (10, 1, 1));
        // An entry above the limit replaces all others.
        c.add((2, 0), vec![0; 30], 25, ObjectType::Tree);
        assert_eq!((c.cached, c.lru.len()), (30, 1));
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;
    use crate::proofs::reporting;

    /// Any index of at most `SIZE` bytes that is accepted, and any object in it. The size of a hash is a parameter: short ones leave
    /// room for objects.
    fn index<const SIZE: usize>(hashsz: usize, version: u32) {
        let mut idx: [u8; SIZE] = kani::any();
        if version == 2 {
            idx[..8].copy_from_slice(&[0xff, b't', b'O', b'c', 0, 0, 0, 2]);
        } else {
            kani::assume(get_be32(&idx, 0) != PACK_IDX_SIGNATURE);
        }
        let end: usize = kani::any_where(|&end| end <= SIZE);
        let idx = &idx[..end];
        let got = load_idx(b"", hashsz, idx);
        if let Some(info) = got {
            assert!(info.version == version as i32, "version");
            let nr = info.num_objects as usize;
            let n: usize = kani::any();
            let offset = object_offset(idx, info.version, hashsz, nr, n);
            assert!(n < nr || offset.is_none(), "no such object");
            if n < nr {
                let at = object_name_at(info.version, hashsz, n);
                assert!(at + hashsz <= end - 2 * hashsz, "the name is in front of the hashes");
                assert!(version != 1 || offset.is_some(), "version 1 has all offsets");
                assert!(version != 2 || info.crc_offset + 4 * n + 4 <= end - 2 * hashsz, "the checksum of the object");
            }
            kani::cover!(
                nr == 2 && n < nr && offset.is_some_and(|offset| version == 1 || offset > 1 << 32),
                "an object"
            );
        }
        kani::cover!(got.is_none(), "refused");
    }

    /// Any number of objects: more than what `i02_fanout` shows.
    fn any_fanout(bytes: &[u8]) -> Result<u32, usize> {
        assert!(bytes.len() >= 4 * 256, "room for the fanout");
        kani::any::<Option<u32>>().ok_or(1)
    }

    reporting! {
        #[kani::unwind(10)]
        #[kani::stub(objects_of_fanout, any_fanout)]
        fn i02_index_version_1() {
            index::<1048>(4, 1);
            kani::cover!(true, "the end is reached");
        }

        #[kani::unwind(10)]
        #[kani::stub(objects_of_fanout, any_fanout)]
        fn i02_index_version_2() {
            index::<1072>(4, 2);
            kani::cover!(true, "the end is reached");
        }
    }
}
