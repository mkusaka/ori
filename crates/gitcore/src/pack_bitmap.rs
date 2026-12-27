//! Reading reachability bitmaps and answering questions with them. Ported from
//! pack-bitmap.c.

use crate::alloc::{CommitRef, ObjectRef};
use crate::bswap::{get_be16, get_be32, get_be64};
use crate::commit::list_iter;
use crate::csum_file::hashfile_checksum_valid;
use crate::ewah::{BITS_IN_EWORD, Bitmap, EwahBitmap, EwahOrIterator, ewah_xor};
use crate::hash::{HashAlgo, ObjectId};
use crate::list_objects::{ShowObjects, traverse_commit_list};
use crate::list_objects_filter_options::{ListObjectsFilterChoice, ListObjectsFilterOptions};
use crate::midx::{BitmappedPack, MIDX_EXT_BITMAP, MultiPackIndex, get_midx_filename};
use crate::mmap::Mmap;
use crate::object::ObjectType;
use crate::object_file::git_open;
use crate::odb::source::OdbSource;
use crate::odb::source_packed::OdbSourcePacked;
use crate::odb::{ObjectInfo, WANT_DISK_SIZE, WANT_SIZE};
use crate::oidset::KhOidMap;
use crate::pack_objects::{PackingData, pack_name_hash};
use crate::packfile::{OBJ_OFS_DELTA, OBJ_REF_DELTA, PackCursor, PackedGit, has_object_pack};
use crate::parse::git_env_bool;
use crate::progress::{Progress, start_progress};
use crate::pseudo_merge::PseudoMergeMap;
use crate::qsort::qsort_by_key;
use crate::refs::{Reference, RefsForEachRefOptions, get_main_ref_store};
use crate::repository::Repository;
use crate::revision::{BOUNDARY, RevInfo, SEEN, UNINTERESTING, reset_revision_walk};
use crate::trace2;
use crate::usage::{b, errno};
use crate::wrapper::{close, fstat};
use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

pub(crate) const BITMAP_IDX_SIGNATURE: &[u8; 4] = b"BITM";
/// The size of `struct bitmap_disk_header` without the checksum.
pub(crate) const BITMAP_HEADER_SIZE: usize = 12;

pub const BITMAP_PSEUDO_MERGE: u32 = 1 << 21;
pub const NEEDS_BITMAP: u32 = 1 << 22;

/// The width in bytes of a single triplet in the lookup table
/// extension:
///     (commit_pos, offset, xor_row)
///
/// whose fields are 32-, 64-, 32- bits wide, respectively.
const BITMAP_LOOKUP_TABLE_TRIPLET_WIDTH: usize = 16;

// enum pack_bitmap_opts
pub const BITMAP_OPT_FULL_DAG: u16 = 0x1;
pub const BITMAP_OPT_HASH_CACHE: u16 = 0x4;
pub const BITMAP_OPT_LOOKUP_TABLE: u16 = 0x10;
pub const BITMAP_OPT_PSEUDO_MERGES: u16 = 0x20;

const GIT_TEST_PACK_USE_BITMAP_BOUNDARY_TRAVERSAL: &str = "GIT_TEST_PACK_USE_BITMAP_BOUNDARY_TRAVERSAL";

/// `show_reachable_fn`: the object, its type, the hash of its path, and the pack
/// and offset where it is, unless it is not in the bitmap.
pub type ShowReachableFn<'a> = dyn FnMut(&ObjectId, ObjectType, u32, Option<&'static PackedGit>, i64) -> i32 + 'a;

/// `struct stored_bitmap`: an entry on the bitmap index, representing the bitmap
/// for a given commit.
struct StoredBitmap {
    root: Rc<EwahBitmap>,
    /// The stored bitmap that `root` still has to be combined with.
    xor: Option<usize>,
    map_pos: usize,
}

/// `struct eindex`: extended index.
///
/// When trying to perform bitmap operations with objects that are not
/// packed in `pack`, these objects are added to this "fake index" and
/// are assumed to appear at the end of the packfile for all operations
#[derive(Default)]
struct Eindex {
    objects: Vec<ObjectRef>,
    hashes: Vec<u32>,
    positions: KhOidMap<usize>,
}

/// The pack or multi-pack index (MIDX) that a bitmap index belongs to; this
/// specifies the object order used to interpret the bitmap.
#[derive(Clone)]
enum BitmapOf {
    Pack(&'static PackedGit),
    Midx(Rc<MultiPackIndex>),
}

impl BitmapOf {
    fn repo(&self) -> &'static Repository {
        match self {
            BitmapOf::Pack(p) => p.repo,
            BitmapOf::Midx(m) => m.source.base().odb.repo,
        }
    }

    fn num_objects(&self) -> u32 {
        match self {
            BitmapOf::Pack(p) => p.num_objects.get(),
            BitmapOf::Midx(m) => m.num_objects,
        }
    }
}

/// `struct bitmap_index`: the active bitmap index for a repository. By design,
/// repositories only have a single bitmap index available (the index for the
/// biggest packfile in the repository), since bitmap indexes need full closure.
///
/// If there is more than one bitmap index available (e.g. because of alternates),
/// the active bitmap index is the largest one.
pub struct BitmapIndex {
    of: BitmapOf,
    /// If using a multi-pack index chain, the bitmap index corresponding to this
    /// bitmap's `midx.base_midx`.
    base: Option<Rc<BitmapIndex>>,
    map: Rc<Mmap>,
    /// current position when loading the index
    map_pos: Cell<usize>,
    /// Each bitmap marks which objects in the packfile are of the given
    /// type. This provides type information when yielding the objects from
    /// the packfile during a walk, which allows for better delta bases.
    types: OnceCell<[EwahBitmap; 4]>,
    stored: RefCell<Vec<StoredBitmap>>,
    /// Map from object ID -> position in `stored` for all the bitmapped commits
    bitmaps: RefCell<KhOidMap<usize>>,
    /// Number of bitmapped commits
    entry_count: u32,
    /// Where the name-hash cache is in the file.
    hashes: Option<usize>,
    checksum: ObjectId,
    /// Where the commit table extension is in the file.
    table_lookup: Option<usize>,
    pseudo_merges: PseudoMergeMap,
    ext_index: RefCell<Eindex>,
    /// Bitmap result of the last performed walk
    result: RefCell<Option<Rc<Bitmap>>>,
    /// "have" bitmap from the last performed walk
    haves: RefCell<Option<Rc<Bitmap>>>,
    version: u16,
}

impl Drop for BitmapIndex {
    /// `free_bitmap_index()`
    fn drop(&mut self) {
        // Multi-pack bitmaps need to have resources associated with
        // their on-disk reverse indexes unmapped so that stale .rev and
        // .bitmap files can be removed.
        //
        // Unlike pack-based bitmaps, multi-pack bitmaps can be read and
        // written in the same 'git multi-pack-index write --bitmap'
        // process.
        if let BitmapOf::Midx(m) = &self.of {
            m.close_midx_revindex();
        }
    }
}

static PSEUDO_MERGES_SATISFIED_NR: AtomicU32 = AtomicU32::new(0);
static PSEUDO_MERGES_CASCADES_NR: AtomicU32 = AtomicU32::new(0);
static EXISTING_BITMAPS_HITS_NR: AtomicU32 = AtomicU32::new(0);
static EXISTING_BITMAPS_MISSES_NR: AtomicU32 = AtomicU32::new(0);
static ROOTS_WITH_BITMAPS_NR: AtomicU32 = AtomicU32::new(0);
static ROOTS_WITHOUT_BITMAPS_NR: AtomicU32 = AtomicU32::new(0);

/// `read_bitmap()`: `None` after reporting an error.
pub fn read_bitmap(map: &[u8], map_pos: &mut usize) -> Option<EwahBitmap> {
    let mut bitmap = EwahBitmap::new();
    let size = bitmap.read_mmap(map.get(*map_pos..).unwrap_or_default());
    let max_len = (bitmap.bit_size() / BITS_IN_EWORD + 1) * BITS_IN_EWORD;
    let Some(size) = size.filter(|_| bitmap.checked_len().is_some_and(|len| len <= max_len)) else {
        error!("failed to load bitmap index (corrupted?)");
        return None;
    };
    *map_pos += size;
    Some(bitmap)
}

/// Calls `f` with the position of each bit of a word.
fn for_each_bit_in_word(mut word: u64, base: usize, f: &mut dyn FnMut(usize) -> bool) -> bool {
    while word != 0 {
        if !f(base + word.trailing_zeros() as usize) {
            return false;
        }
        word &= word - 1;
    }
    true
}

fn type_index(ty: ObjectType) -> usize {
    match ty {
        ObjectType::Commit => 0,
        ObjectType::Tree => 1,
        ObjectType::Blob => 2,
        ObjectType::Tag => 3,
        _ => BUG!("object type {} not stored by bitmap type index", ty as i32),
    }
}

/// `midx_bitmap_filename()`
pub fn midx_bitmap_filename(midx: &MultiPackIndex) -> Vec<u8> {
    midx.sibling_path(MIDX_EXT_BITMAP)
}

/// `pack_bitmap_filename()`
pub fn pack_bitmap_filename(p: &PackedGit) -> Vec<u8> {
    p.sibling_path(".bitmap")
}

/// Opens a bitmap file and returns its descriptor and size.
fn open_bitmap_file(name: &[u8]) -> Option<(i32, usize)> {
    let fd = git_open(name);
    if fd < 0 {
        if errno() != libc::ENOENT {
            warning_errno!(raw "cannot open '{}'", b(name));
        }
        return None;
    }
    let Some(st) = fstat(fd) else {
        error_errno!("cannot fstat bitmap file");
        close(fd);
        return None;
    };
    Some((fd, st.st_size as usize))
}

/// `load_bitmap_header()`: takes the file over and closes it.
fn load_bitmap_header(of: BitmapOf, fd: i32, map_size: usize) -> Option<BitmapIndex> {
    let map = Rc::new(Mmap::map_or_die(fd, 0, map_size));
    close(fd);
    let algo = of.repo().hash_algo();
    let rawsz = algo.rawsz();
    let header_size = BITMAP_HEADER_SIZE + rawsz;

    if map_size < header_size + rawsz {
        error!("corrupted bitmap index (too small)");
        return None;
    }
    if !map.starts_with(BITMAP_IDX_SIGNATURE) {
        error!("corrupted bitmap index file (wrong header)");
        return None;
    }
    let version = get_be16(&map, 4);
    if version != 1 {
        error!("unsupported version '{}' for bitmap index file", version);
        return None;
    }

    // Parse known bitmap format options
    let flags = get_be16(&map, 6);
    let entry_count = get_be32(&map, 8);
    let mut index_end = map_size - rawsz;
    if flags & BITMAP_OPT_FULL_DAG == 0 {
        BUG!("unsupported options for bitmap index file (Git requires BITMAP_OPT_FULL_DAG)");
    }
    let mut hashes = None;
    if flags & BITMAP_OPT_HASH_CACHE != 0 {
        let cache_size = of.num_objects() as usize * 4;
        if cache_size > index_end - header_size {
            error!("corrupted bitmap index file (too short to fit hash cache)");
            return None;
        }
        index_end -= cache_size;
        hashes = Some(index_end);
    }
    let mut table_lookup = None;
    if flags & BITMAP_OPT_LOOKUP_TABLE != 0 {
        let table_size = entry_count as usize * BITMAP_LOOKUP_TABLE_TRIPLET_WIDTH;
        if table_size > index_end - header_size {
            error!("corrupted bitmap index file (too short to fit lookup table)");
            return None;
        }
        index_end -= table_size;
        if git_env_bool("GIT_TEST_READ_COMMIT_TABLE", true) {
            table_lookup = Some(index_end);
        }
    }
    let mut pseudo_merges = PseudoMergeMap::default();
    if flags & BITMAP_OPT_PSEUDO_MERGES != 0 {
        if index_end - header_size < 8 {
            error!("corrupted bitmap index file (too short to fit pseudo-merge table header)");
            return None;
        }
        let table_size = get_be64(&map, index_end - 8);
        if table_size > (index_end - header_size) as u64 {
            error!("corrupted bitmap index file (too short to fit pseudo-merge table)");
            return None;
        }
        let table_size = table_size as usize;
        if git_env_bool("GIT_TEST_USE_PSEUDO_MERGES", true) {
            let commits = usize::try_from(get_be64(&map, index_end - 16)).ok();
            let commits = commits.and_then(|ofs| (index_end - table_size).checked_add(ofs));
            let commits_nr = get_be32(&map, index_end - 20) as usize;
            let nr = get_be32(&map, index_end - 24) as usize;
            let mut found = None;
            if nr * 8 + 24 <= table_size {
                let start = index_end - 24 - nr * 8;
                let at = (0..nr).map(|i| get_be64(&map, start + 8 * i));
                found = commits.and_then(|commits| PseudoMergeMap::new(&map, at, commits, commits_nr, index_end));
            }
            let Some(found) = found else {
                error!("corrupted bitmap index file, pseudo-merge table too short");
                return None;
            };
            pseudo_merges = found;
        }
    }

    let checksum = ObjectId::from_raw(&map[BITMAP_HEADER_SIZE..header_size], algo);
    Some(BitmapIndex {
        of,
        base: None,
        map,
        map_pos: Cell::new(header_size),
        types: OnceCell::new(),
        stored: RefCell::default(),
        bitmaps: RefCell::default(),
        entry_count,
        hashes,
        checksum,
        table_lookup,
        pseudo_merges,
        ext_index: RefCell::default(),
        result: RefCell::default(),
        haves: RefCell::default(),
        version,
    })
}

/// If a bitmap has been found already, an extra one is only reported.
fn open_midx_bitmap(midx: &Rc<MultiPackIndex>, found: Option<&BitmapIndex>) -> Option<BitmapIndex> {
    let (fd, size) = open_bitmap_file(&midx_bitmap_filename(midx))?;
    if let Some(found) = found {
        let name = get_midx_filename(midx.source);
        trace2::data_string("bitmap", Some(found.repo()), "ignoring extra midx bitmap file", name);
        close(fd);
        return None;
    }
    let mut bitmap_git = load_bitmap_header(BitmapOf::Midx(Rc::clone(midx)), fd, size)?;

    if midx.checksum() != bitmap_git.checksum {
        error!("checksum doesn't match in MIDX and bitmap");
        return None;
    }
    if !midx.load_midx_revindex() {
        warning!("multi-pack bitmap is missing required reverse index");
        return None;
    }
    for m in midx.layers() {
        for i in 0..m.num_packs {
            if !m.prepare_midx_pack(m.num_packs_in_base + i) {
                warning!("could not open pack {}", b(m.pack_name(i)));
                return None;
            }
        }
    }
    if let Some(base) = &midx.base_midx {
        bitmap_git.base = prepare_midx_bitmap_git(base);
        if bitmap_git.base.is_none() {
            warning!("could not open bitmap for base MIDX");
            return None;
        }
    }
    Some(bitmap_git)
}

fn open_pack_bitmap(packfile: &'static PackedGit, found: Option<&BitmapIndex>) -> Option<BitmapIndex> {
    let (fd, size) = open_bitmap_file(&pack_bitmap_filename(packfile))?;
    if let Some(found) = found {
        trace2::data_string("bitmap", Some(found.repo()), "ignoring extra bitmap file", &packfile.pack_name);
        close(fd);
        return None;
    }
    if !packfile.is_valid() {
        close(fd);
        return None;
    }
    let bitmap_git = load_bitmap_header(BitmapOf::Pack(packfile), fd, size)?;
    trace2::data_string("bitmap", Some(bitmap_git.repo()), "opened bitmap file", &packfile.pack_name);
    Some(bitmap_git)
}

fn open_bitmap_for_source(source: &'static OdbSourcePacked, mut found: Option<BitmapIndex>) -> Option<BitmapIndex> {
    if let Some(midx) = source.get_multi_pack_index() {
        found = open_midx_bitmap(&midx, found.as_ref()).or(found);
    }
    for p in source.get_packs() {
        // When tracing is enabled we want to keep looking to report
        // duplicates even if we have already found a bitmap.
        if found.is_some() && !trace2::is_enabled() {
            break;
        }
        found = open_pack_bitmap(p, found.as_ref()).or(found);
    }
    found
}

fn open_bitmap(r: &'static Repository) -> Option<BitmapIndex> {
    let mut found = None;
    for dir in r.objects().source().files().dirs() {
        found = open_bitmap_for_source(dir.packed, found);
        // The only reason to keep looking after having found a bitmap
        // is to report duplicates.
        if found.is_some() && !trace2::is_enabled() {
            break;
        }
    }
    found
}

/// `prepare_bitmap_git()`
pub fn prepare_bitmap_git(r: &'static Repository) -> Option<Rc<BitmapIndex>> {
    open_bitmap(r).filter(BitmapIndex::load_bitmap).map(Rc::new)
}

/// `prepare_midx_bitmap_git()`: only opens the bitmap.
pub fn prepare_midx_bitmap_git(midx: &Rc<MultiPackIndex>) -> Option<Rc<BitmapIndex>> {
    open_midx_bitmap(midx, None).map(Rc::new)
}

/// `prepare_bitmap_git_for_source()`
pub fn prepare_bitmap_git_for_source(source: &'static OdbSourcePacked) -> Option<Rc<BitmapIndex>> {
    open_bitmap_for_source(source, None).filter(BitmapIndex::load_bitmap).map(Rc::new)
}

const MAX_XOR_OFFSET: usize = 160;

/// `struct bitmap_lookup_table_triplet`
struct BitmapLookupTableTriplet {
    commit_pos: u32,
    offset: u64,
    xor_row: u32,
}

impl BitmapIndex {
    fn repo(&self) -> &'static Repository {
        self.of.repo()
    }

    /// `bitmap_is_midx()`
    pub fn is_midx(&self) -> bool {
        matches!(self.of, BitmapOf::Midx(_))
    }

    /// This bitmap index and those below.
    fn layers(&self) -> impl Iterator<Item = &BitmapIndex> {
        std::iter::successors(Some(self), |index| index.base.as_deref())
    }

    fn num_objects_total(&self) -> u32 {
        match &self.of {
            BitmapOf::Pack(p) => p.num_objects.get(),
            BitmapOf::Midx(m) => m.total_objects(),
        }
    }

    fn lookup_stored_bitmap(&self, at: usize) -> Rc<EwahBitmap> {
        let mut stored = self.stored.borrow_mut();
        let mut chain = vec![at];
        while let Some(xor) = stored[chain[chain.len() - 1]].xor {
            chain.push(xor);
        }
        while chain.len() > 1 {
            let parent = Rc::clone(&stored[chain.pop().expect("there is more than one")].root);
            let st = &mut stored[chain[chain.len() - 1]];
            let mut composed = EwahBitmap::new();
            ewah_xor(&st.root, &parent, &mut composed);
            st.root = Rc::new(composed);
            st.xor = None;
        }
        Rc::clone(&stored[at].root)
    }

    /// Read a bitmap from the current read position on the mmaped
    /// index, and increase the read position accordingly
    fn read_bitmap_1(&self) -> Option<EwahBitmap> {
        let mut map_pos = self.map_pos.get();
        let bitmap = read_bitmap(&self.map, &mut map_pos);
        self.map_pos.set(map_pos);
        bitmap
    }

    /// `bitmap_name_hash()`: `pos` is in the order of the index.
    fn name_hash(&self, mut pos: u32) -> u32 {
        let mut index = self;
        if self.is_midx() {
            let layer = self.layers().find_map(|index| match &index.of {
                BitmapOf::Midx(m) if pos >= m.num_objects_in_base => Some((index, m)),
                _ => None,
            });
            let Some((layer, m)) = layer else { BUG!("NULL base bitmap for object position: {}", pos) };
            index = layer;
            pos -= m.num_objects_in_base;
            if pos >= m.num_objects {
                BUG!("out-of-bounds midx bitmap object at {}", pos);
            }
        }
        index.hashes.map_or(0, |hashes| get_be32(&index.map, hashes + 4 * pos as usize))
    }

    /// Returns where the bitmap has been stored.
    fn store_bitmap(&self, root: EwahBitmap, oid: &ObjectId, xor: Option<usize>, map_pos: usize) -> Option<usize> {
        let mut bitmaps = self.bitmaps.borrow_mut();
        // There shouldn't be duplicated commits in the index. The first one
        // stays.
        if bitmaps.contains_key(oid) {
            error!("duplicate entry in bitmap index: '{}'", oid);
            return None;
        }
        let mut stored = self.stored.borrow_mut();
        let at = stored.len();
        stored.push(StoredBitmap { root: Rc::new(root), xor, map_pos });
        bitmaps.insert(*oid, at);
        Some(at)
    }

    fn nth_bitmap_object_oid(&self, n: u32) -> Option<ObjectId> {
        match &self.of {
            BitmapOf::Pack(p) => p.nth_packed_object_id(n),
            BitmapOf::Midx(m) => m.nth_midxed_object_oid(n),
        }
    }

    /// The position in the index of the object at a position in the bitmap.
    fn bit_pos_to_index(&self, pos: u32) -> u32 {
        match &self.of {
            BitmapOf::Pack(p) => p.pack_pos_to_index(pos),
            BitmapOf::Midx(m) => m.pack_pos_to_midx(pos),
        }
    }

    /// `bit_pos_to_object_id()`
    fn bit_pos_to_object_id(&self, pos: u32) -> ObjectId {
        self.nth_bitmap_object_oid(self.bit_pos_to_index(pos))
            .unwrap_or_else(|| die!("bitmap refers to an object that does not exist (position {})", pos))
    }

    /// Where the object at a position in the bitmap is.
    fn bit_pos_to_offset(&self, pos: u32) -> (&'static PackedGit, i64) {
        match &self.of {
            BitmapOf::Pack(p) => (p, p.pack_pos_to_offset(pos)),
            BitmapOf::Midx(m) => {
                let midx_pos = m.pack_pos_to_midx(pos);
                let pack_id = m.nth_midxed_pack_int_id(midx_pos);
                let pack = m.nth_midxed_pack(pack_id).unwrap_or_else(|| die!("could not load pack {}", pack_id));
                (pack, m.nth_midxed_offset(midx_pos))
            }
        }
    }

    fn load_bitmap_entries_v1(&self) -> bool {
        let mut recent_bitmaps = [None; MAX_XOR_OFFSET];
        for i in 0..self.entry_count as usize {
            let entry_map_pos = self.map_pos.get();
            let Some(header) = self.map.get(entry_map_pos..entry_map_pos + 6) else {
                error!("corrupt ewah bitmap: truncated header for entry {}", i);
                return false;
            };
            let commit_idx_pos = get_be32(header, 0);
            let xor_offset = usize::from(header[4]);
            self.map_pos.set(entry_map_pos + 6);

            let Some(oid) = self.nth_bitmap_object_oid(commit_idx_pos) else {
                error!("corrupt ewah bitmap: commit index {} out of range", commit_idx_pos);
                return false;
            };
            if xor_offset > MAX_XOR_OFFSET || xor_offset > i {
                error!("corrupted bitmap pack index");
                return false;
            }
            let mut xor_bitmap = None;
            if xor_offset > 0 {
                xor_bitmap = recent_bitmaps[(i - xor_offset) % MAX_XOR_OFFSET];
                if xor_bitmap.is_none() {
                    error!("invalid XOR offset in bitmap pack index");
                    return false;
                }
            }
            let Some(bitmap) = self.read_bitmap_1() else { return false };
            recent_bitmaps[i % MAX_XOR_OFFSET] = self.store_bitmap(bitmap, &oid, xor_bitmap, entry_map_pos);
        }
        true
    }

    fn load_reverse_index(&self) -> bool {
        match &self.of {
            BitmapOf::Pack(p) => p.load_pack_revindex(),
            // The multi-pack-index's .rev file is already loaded via
            // open_midx_bitmap().
            //
            // But we still need to open the individual pack .rev files,
            // since we will need to make use of them in pack-objects.
            BitmapOf::Midx(m) => {
                (0..m.total_packs()).filter_map(|i| m.nth_midxed_pack(i)).all(PackedGit::load_pack_revindex)
            }
        }
    }

    fn load_bitmap(&self) -> bool {
        if !self.load_reverse_index() {
            return false;
        }
        for bitmap_git in self.layers() {
            let read = || bitmap_git.read_bitmap_1();
            let Some(types) = (|| Some([read()?, read()?, read()?, read()?]))() else { return false };
            if bitmap_git.types.set(types).is_err() {
                BUG!("the bitmap has been loaded before");
            }
            if bitmap_git.table_lookup.is_none() && !bitmap_git.load_bitmap_entries_v1() {
                return false;
            }
        }
        true
    }

    /// The objects of the given type as whole words, for all layers.
    fn type_iterator(&self, ty: ObjectType) -> EwahOrIterator<'_> {
        let i = type_index(ty);
        let types = self
            .layers()
            .map(move |index| &index.types.get().unwrap_or_else(|| BUG!("the bitmap has not been loaded"))[i]);
        EwahOrIterator::new(types)
    }

    /// `bitmap_index_contains_pack()`: whether the bitmap contains the pack either
    /// directly or via the multi-pack-index.
    pub fn contains_pack(&self, pack: &'static PackedGit) -> bool {
        match &self.of {
            BitmapOf::Pack(p) => std::ptr::eq(*p, pack),
            BitmapOf::Midx(m) => {
                (0..m.total_packs()).filter_map(|i| m.nth_midxed_pack(i)).any(|p| std::ptr::eq(p, pack))
            }
        }
    }

    /// `bitmap_lookup_table_get_triplet_by_pointer()`: `pos` must be in the table.
    fn lookup_table_triplet_at(&self, table: usize, pos: u32) -> BitmapLookupTableTriplet {
        let at = table + pos as usize * BITMAP_LOOKUP_TABLE_TRIPLET_WIDTH;
        BitmapLookupTableTriplet {
            commit_pos: get_be32(&self.map, at),
            offset: get_be64(&self.map, at + 4),
            xor_row: get_be32(&self.map, at + 12),
        }
    }

    fn bsearch_triplet_by_pos(&self, table: usize, commit_pos: u32) -> Option<BitmapLookupTableTriplet> {
        let (mut lo, mut hi) = (0, self.entry_count);
        while lo < hi {
            let mi = lo + (hi - lo) / 2;
            let triplet = self.lookup_table_triplet_at(table, mi);
            match commit_pos.cmp(&triplet.commit_pos) {
                std::cmp::Ordering::Equal => return Some(triplet),
                std::cmp::Ordering::Less => hi = mi,
                std::cmp::Ordering::Greater => lo = mi + 1,
            }
        }
        None
    }

    /// Reads and stores the bitmap of a commit that is at the given place.
    ///
    /// Don't bother reading the commit's index position or its xor
    /// offset:
    ///
    ///   - The commit's index position is irrelevant to us, since
    ///     load_bitmap_entries_v1 only uses it to learn the object
    ///     id which is used to compute the hashmap's key. We already
    ///     have an object id, so no need to look it up again.
    ///
    ///   - The xor_offset is unusable for us, since it specifies how
    ///     many entries previous to ours we should look at. This
    ///     makes sense when reading the bitmaps sequentially (as in
    ///     load_bitmap_entries_v1()), since we can keep track of
    ///     each bitmap as we read them.
    ///
    ///     But it can't work for us, since the bitmap's don't have a
    ///     fixed size. So we learn the position of the xor'd bitmap
    ///     from the commit table (and resolve it to a bitmap in the
    ///     caller).
    ///
    /// Instead, we can skip ahead and immediately read the ewah bitmap.
    fn load_lazy_bitmap(&self, oid: &ObjectId, offset: u64) -> Option<EwahBitmap> {
        let at = usize::try_from(offset).ok().filter(|at| self.map.len().checked_sub(*at).is_some_and(|len| len >= 6));
        let Some(at) = at else {
            error!("corrupt ewah bitmap: truncated header for bitmap of commit \"{}\"", oid);
            return None;
        };
        self.map_pos.set(at + 6);
        self.read_bitmap_1()
    }

    /// `lazy_bitmap_for_commit()`: where the bitmap has been stored.
    fn lazy_bitmap_for_commit(&self, table: usize, oid: &ObjectId) -> Option<usize> {
        static IS_CORRUPT: AtomicBool = AtomicBool::new(false);
        if IS_CORRUPT.load(Relaxed) {
            return None;
        }
        let commit_pos = match &self.of {
            BitmapOf::Pack(p) => p.bsearch(oid).ok()?,
            BitmapOf::Midx(m) => m.bsearch(oid)?,
        };
        let triplet = self.bsearch_triplet_by_pos(table, commit_pos)?;
        let Some((bitmap, xor_bitmap)) = self.load_xor_chain(table, oid, &triplet) else {
            IS_CORRUPT.store(true, Relaxed);
            return None;
        };
        self.store_bitmap(bitmap, oid, xor_bitmap, triplet.offset as usize)
    }

    /// Stores all bitmaps that the one of the commit is combined with, and reads
    /// that one. `None` if the file is corrupt.
    fn load_xor_chain(
        &self,
        table: usize,
        oid: &ObjectId,
        triplet: &BitmapLookupTableTriplet,
    ) -> Option<(EwahBitmap, Option<usize>)> {
        let mut xor_items: Vec<(ObjectId, u64)> = Vec::new();
        let mut xor_bitmap = None;
        let mut xor_row = triplet.xor_row;
        while xor_row != u32::MAX {
            if xor_items.len() + 1 >= self.entry_count as usize {
                error!("corrupt bitmap lookup table: xor chain exceeds entry count");
                return None;
            }
            if xor_row >= self.entry_count {
                error!("corrupt bitmap lookup table: triplet position out of index");
                return None;
            }
            let xor = self.lookup_table_triplet_at(table, xor_row);
            let Some(xor_oid) = self.nth_bitmap_object_oid(xor.commit_pos) else {
                error!("corrupt bitmap lookup table: commit index {} out of range", xor.commit_pos);
                return None;
            };
            // If desired bitmap is already stored, we don't need
            // to iterate further. Because we know that bitmaps
            // that are needed to be parsed to parse this bitmap
            // has already been stored. So, assign this stored bitmap
            // to the xor_bitmap.
            xor_bitmap = self.bitmaps.borrow().get(&xor_oid).copied();
            if xor_bitmap.is_some() {
                break;
            }
            xor_items.push((xor_oid, xor.offset));
            xor_row = xor.xor_row;
        }
        for (xor_oid, offset) in xor_items.iter().rev() {
            let bitmap = self.load_lazy_bitmap(xor_oid, *offset)?;
            xor_bitmap = self.store_bitmap(bitmap, xor_oid, xor_bitmap, *offset as usize);
        }
        Some((self.load_lazy_bitmap(oid, triplet.offset)?, xor_bitmap))
    }

    /// `find_bitmap_for_commit()`: also returns the layer that has it.
    fn find_bitmap_for_commit(&self, commit: CommitRef) -> Option<(Rc<EwahBitmap>, &BitmapIndex)> {
        let oid = &commit.object.oid;
        self.layers().find_map(|index| {
            let stored = index.bitmaps.borrow().get(oid).copied();
            // this is a fairly hot codepath - no trace2_region please
            // NEEDSWORK: cache misses aren't recorded
            let stored = stored.or_else(|| index.lazy_bitmap_for_commit(index.table_lookup?, oid))?;
            Some((index.lookup_stored_bitmap(stored), index))
        })
    }

    /// `bitmap_for_commit()`
    pub fn bitmap_for_commit(&self, commit: CommitRef) -> Option<Rc<EwahBitmap>> {
        self.find_bitmap_for_commit(commit).map(|(bitmap, _)| bitmap)
    }

    /// `bitmap_position()`
    fn position(&self, oid: &ObjectId) -> Option<usize> {
        let pos = match &self.of {
            BitmapOf::Pack(p) => p.find_pack_entry_one(oid).and_then(|offset| p.offset_to_pack_pos(offset)),
            BitmapOf::Midx(m) => m.bsearch(oid).and_then(|at| m.midx_to_pack_pos(at)),
        };
        pos.map(|pos| pos as usize)
            .or_else(|| self.ext_index.borrow().positions.get(oid).map(|pos| pos + self.num_objects_total() as usize))
    }

    fn ext_index_add_object(&self, object: ObjectRef, name: &[u8]) -> usize {
        let mut eindex = self.ext_index.borrow_mut();
        let eindex = &mut *eindex;
        let pos = *eindex.positions.get_or_insert_with(object.oid, || {
            eindex.objects.push(object);
            eindex.hashes.push(pack_name_hash(name));
            eindex.objects.len() - 1
        });
        pos + self.num_objects_total() as usize
    }

    fn position_or_add(&self, object: ObjectRef, name: &[u8]) -> usize {
        self.position(&object.oid).unwrap_or_else(|| self.ext_index_add_object(object, name))
    }

    /// The objects that are not in the bitmap, with their bit positions.
    fn ext_objects(&self) -> Vec<(usize, ObjectRef, u32)> {
        let eindex = self.ext_index.borrow();
        let base = self.num_objects_total() as usize;
        (base..).zip(eindex.objects.iter().zip(&eindex.hashes)).map(|(pos, (obj, hash))| (pos, *obj, *hash)).collect()
    }

    fn apply_pseudo_merges_for_commit(&self, result: &mut Bitmap, oid: &ObjectId, commit_pos: usize) -> u32 {
        let pos = commit_pos as u32;
        let ret = self.layers().map(|index| index.pseudo_merges.apply_pseudo_merges_for_commit(result, oid, pos)).sum();
        PSEUDO_MERGES_SATISFIED_NR.fetch_add(ret, Relaxed);
        ret
    }

    fn add_to_include_set(&self, base: &mut Bitmap, seen: Option<&Bitmap>, commit: CommitRef, pos: usize) -> bool {
        if seen.is_some_and(|seen| seen.get(pos)) || base.get(pos) {
            return false;
        }
        if let Some(partial) = self.bitmap_for_commit(commit) {
            EXISTING_BITMAPS_HITS_NR.fetch_add(1, Relaxed);
            base.or_ewah(&partial);
            return false;
        }
        EXISTING_BITMAPS_MISSES_NR.fetch_add(1, Relaxed);
        base.set(pos);
        self.apply_pseudo_merges_for_commit(base, &commit.object.oid, pos) == 0
    }

    fn should_include(&self, base: &RefCell<Bitmap>, seen: Option<&Bitmap>, commit: CommitRef) -> bool {
        let pos = self.position_or_add(commit.obj(), b"");
        if self.add_to_include_set(&mut base.borrow_mut(), seen, commit, pos) {
            return true;
        }
        for parent in list_iter(commit.parents()) {
            parent.object.set_flags(SEEN);
        }
        false
    }

    fn should_include_obj(&self, base: &RefCell<Bitmap>, seen: Option<&Bitmap>, obj: ObjectRef) -> bool {
        let Some(pos) = self.position(&obj.oid) else { return true };
        if seen.is_some_and(|seen| seen.get(pos)) || base.borrow().get(pos) {
            obj.set_flags(SEEN);
            return false;
        }
        true
    }

    fn add_commit_to_bitmap(&self, base: &mut Option<Bitmap>, commit: CommitRef) -> bool {
        let Some(or_with) = self.bitmap_for_commit(commit) else {
            EXISTING_BITMAPS_MISSES_NR.fetch_add(1, Relaxed);
            return false;
        };
        EXISTING_BITMAPS_HITS_NR.fetch_add(1, Relaxed);
        match base {
            Some(base) => base.or_ewah(&or_with),
            None => *base = Some(Bitmap::from_ewah(&or_with)),
        }
        true
    }

    fn fill_in_bitmap(self: &Rc<Self>, revs: &mut RevInfo, base: Option<Bitmap>, seen: Option<&Rc<Bitmap>>) -> Bitmap {
        let base = Rc::new(RefCell::new(base.unwrap_or_default()));
        let state = || (Rc::clone(self), Rc::clone(&base), seen.cloned());
        let (index, set, seen_) = state();
        revs.include_check = Some(Rc::new(move |commit| index.should_include(&set, seen_.as_deref(), commit)));
        let (index, set, seen_) = state();
        revs.include_check_obj = Some(Rc::new(move |obj| index.should_include_obj(&set, seen_.as_deref(), obj)));

        if !revs.prepare_walk() {
            die!("revision walk setup failed");
        }
        traverse_commit_list(revs, &mut FillIn { index: self, base: &base });

        revs.include_check = None;
        revs.include_check_obj = None;
        Rc::into_inner(base).unwrap_or_else(|| BUG!("the walk is not over")).into_inner()
    }

    fn cascade_pseudo_merges(&self, result: &mut Bitmap, roots: Option<&mut Bitmap>) {
        let ret = self.pseudo_merges.cascade_pseudo_merges(result, roots);
        if ret > 0 {
            PSEUDO_MERGES_CASCADES_NR.fetch_add(1, Relaxed);
            PSEUDO_MERGES_SATISFIED_NR.fetch_add(ret, Relaxed);
        }
    }

    /// The objects of the pseudo-merges that are covered by the roots; `None` if
    /// there are no pseudo-merges.
    fn cascade_from_roots(&self, roots: &[ObjectRef]) -> Option<Bitmap> {
        if self.pseudo_merges.v.is_empty() {
            return None;
        }
        let mut roots_bitmap = Bitmap::new();
        for pos in roots.iter().filter_map(|object| self.position(&object.oid)) {
            roots_bitmap.set(pos);
        }
        let mut base = Bitmap::new();
        self.cascade_pseudo_merges(&mut base, Some(&mut roots_bitmap));
        Some(base)
    }

    fn find_boundary_objects(self: &Rc<Self>, revs: &mut RevInfo, roots: &[ObjectRef]) -> Bitmap {
        let repo = self.repo();
        let mut any_missing = false;
        let mut existing_bitmaps = false;

        revs.ignore_missing_links = true;
        let mut base = Some(self.cascade_from_roots(roots).unwrap_or_default());

        // OR in any existing reachability bitmaps among `roots` into
        // `base`.
        for object in roots.iter().rev() {
            let Some(commit) = object.as_commit() else { continue };
            if self.walk_contains(base.as_ref(), &object.oid) {
                continue;
            }
            if self.add_commit_to_bitmap(&mut base, commit) {
                existing_bitmaps = true;
            } else {
                any_missing = true;
            }
        }
        let mut base = base.expect("there is a bitmap");

        if any_missing {
            if existing_bitmaps {
                self.cascade_pseudo_merges(&mut base, None);
            }
            let tmp_objects = (revs.blob_objects, revs.tree_objects, revs.tag_objects);
            (revs.blob_objects, revs.tree_objects, revs.tag_objects) = (false, false, false);

            // We didn't have complete coverage of the roots. First setup a
            // revision walk to (a) OR in any bitmaps that are UNINTERESTING
            // between the tips and boundary, and (b) record the boundary.
            trace2::region_enter("pack-bitmap", "boundary-prepare", Some(repo));
            if !revs.prepare_walk() {
                die!(raw "revision walk setup failed");
            }
            trace2::region_leave("pack-bitmap", "boundary-prepare", Some(repo));

            trace2::region_enter("pack-bitmap", "boundary-traverse", Some(repo));
            revs.boundary = 1;
            let mut walk = BoundaryWalk { index: self, base: Some(base), boundary: Vec::new() };
            traverse_commit_list(revs, &mut walk);
            let BoundaryWalk { base: mut set, boundary, .. } = walk;
            revs.boundary = 0;
            trace2::region_leave("pack-bitmap", "boundary-traverse", Some(repo));

            (revs.blob_objects, revs.tree_objects, revs.tag_objects) = tmp_objects;

            reset_revision_walk();
            repo.parsed_objects.clear_flags(UNINTERESTING);

            // Then add the boundary commit(s) as fill-in traversal tips.
            trace2::region_enter("pack-bitmap", "boundary-fill-in", Some(repo));
            for commit in &boundary {
                if self.walk_contains(set.as_ref(), &commit.object.oid) {
                    commit.object.set_flags(SEEN);
                } else {
                    revs.add_pending_object(Some(commit.obj()), b"");
                }
            }
            if !revs.pending.is_empty() {
                set = Some(self.fill_in_bitmap(revs, set, None));
            }
            trace2::region_leave("pack-bitmap", "boundary-fill-in", Some(repo));
            base = set.expect("there is a bitmap");
        }
        revs.ignore_missing_links = false;
        base
    }

    /// `pseudo_merge_bitmap_for_commit()`
    pub fn pseudo_merge_bitmap_for_commit(&self, commit: CommitRef) -> Option<Rc<EwahBitmap>> {
        if self.pseudo_merges.v.is_empty() {
            return None;
        }
        let mut parents = Bitmap::new();
        for p in list_iter(commit.parents()) {
            // Use bitmap-relative positions instead of offsetting
            // by num_objects_in_base because we use
            // this to find a match in pseudo_merge_for_parents(),
            // and pseudo-merge groups cannot span multiple bitmap
            // layers.
            parents.set(self.position(&p.object.oid).filter(|&pos| pos < self.of.num_objects() as usize)?);
        }
        self.pseudo_merges.bitmap(self.pseudo_merges.pseudo_merge_for_parents(&parents)?)
    }

    /// The last of the roots is looked at first, as in the list that C builds.
    fn find_objects(
        self: &Rc<Self>,
        revs: &mut RevInfo,
        roots: &[ObjectRef],
        seen: Option<&Rc<Bitmap>>,
    ) -> Option<Bitmap> {
        for merge in &self.pseudo_merges.v {
            merge.satisfied.set(false);
        }
        let mut base = self.cascade_from_roots(roots);
        let mut existing_bitmaps = false;

        // Go through all the roots for the walk. The ones that have bitmaps
        // on the bitmap index will be `or`ed together to form an initial
        // global reachability analysis.
        //
        // The ones without bitmaps in the index will be stored in
        // `not_mapped` for further processing.
        let mut not_mapped = Vec::new();
        for object in roots.iter().rev() {
            if self.walk_contains(base.as_ref(), &object.oid) {
                object.set_flags(SEEN);
                continue;
            }
            if object.as_commit().is_some_and(|commit| self.add_commit_to_bitmap(&mut base, commit)) {
                object.set_flags(SEEN);
                existing_bitmaps = true;
                continue;
            }
            not_mapped.push(*object);
        }

        // Best case scenario: We found bitmaps for all the roots,
        // so the resulting `or` bitmap has the full reachability analysis
        if not_mapped.is_empty() {
            return base;
        }

        if let Some(base) = base.as_mut().filter(|_| existing_bitmaps) {
            self.cascade_pseudo_merges(base, None);
        }

        // Let's iterate through all the roots that don't have bitmaps to
        // check if we can determine them to be reachable from the existing
        // global bitmap.
        //
        // If we cannot find them in the existing global bitmap, we'll need
        // to push them to an actual walk and run it until we can confirm
        // they are reachable
        let mut needs_walk = false;
        for object in not_mapped.iter().rev() {
            if self.walk_contains(base.as_ref(), &object.oid) {
                object.set_flags(SEEN);
                ROOTS_WITH_BITMAPS_NR.fetch_add(1, Relaxed);
            } else {
                object.clear_flags(UNINTERESTING);
                revs.add_pending_object(Some(*object), b"");
                needs_walk = true;
                ROOTS_WITHOUT_BITMAPS_NR.fetch_add(1, Relaxed);
            }
        }

        if needs_walk {
            // This fill-in traversal may walk over some objects
            // again, since we have already traversed in order to
            // find the boundary.
            //
            // But this extra walk should be extremely cheap, since
            // all commit objects are loaded into memory, and
            // because we skip walking to parents that are
            // UNINTERESTING, since it will be marked in the haves
            // bitmap already (or it has an on-disk bitmap, since
            // OR-ing it in covers all of its ancestors).
            base = Some(self.fill_in_bitmap(revs, base, seen));
        }
        base
    }

    /// The bitmap of the last walk.
    fn walk_result(&self) -> Rc<Bitmap> {
        self.result.borrow().clone().unwrap_or_else(|| BUG!("no walk has been performed"))
    }

    fn show_extended_objects(&self, revs: &RevInfo, show_reach: &mut ShowReachableFn<'_>) {
        let objects = self.walk_result();
        for (pos, obj, hash) in self.ext_objects() {
            let ty = obj.type_();
            if !objects.get(pos)
                || ty == ObjectType::Blob && !revs.blob_objects
                || ty == ObjectType::Tree && !revs.tree_objects
                || ty == ObjectType::Tag && !revs.tag_objects
            {
                continue;
            }
            show_reach(&obj.oid, ty, hash, None, 0);
        }
    }

    fn show_objects_for_type(&self, objects: &Bitmap, ty: ObjectType, show_reach: &mut ShowReachableFn<'_>) -> i32 {
        let mut ret = 0;
        for (i, (word, filter)) in objects.words.iter().zip(self.type_iterator(ty)).enumerate() {
            let go_on = for_each_bit_in_word(word & filter, i * BITS_IN_EWORD, &mut |pos| {
                let pos = pos as u32;
                let index_pos = self.bit_pos_to_index(pos);
                let (pack, ofs) = self.bit_pos_to_offset(pos);
                ret = show_reach(&self.bit_pos_to_object_id(pos), ty, self.name_hash(index_pos), Some(pack), ofs);
                ret == 0
            });
            if !go_on {
                break;
            }
        }
        ret
    }

    fn in_bitmapped_pack(&self, roots: &[ObjectRef]) -> bool {
        roots.iter().any(|object| match &self.of {
            BitmapOf::Pack(p) => p.find_pack_entry_one(&object.oid).is_some(),
            BitmapOf::Midx(m) => m.has_oid(&object.oid),
        })
    }

    fn find_tip_objects(&self, tip_objects: &[ObjectRef], ty: ObjectType) -> Bitmap {
        let mut result = Bitmap::new();
        for object in tip_objects.iter().filter(|object| object.type_() == ty) {
            if let Some(pos) = self.position(&object.oid) {
                result.set(pos);
            }
        }
        result
    }

    fn filter_bitmap_exclude_type(&self, tip_objects: &[ObjectRef], to_filter: &mut Bitmap, ty: ObjectType) {
        // The non-bitmap version of this filter never removes
        // objects which the other side specifically asked for,
        // so we must match that behavior.
        let tips = self.find_tip_objects(tip_objects, ty);

        // We can use the type-level bitmap for 'type' to work in whole
        // words for the objects that are actually in the bitmapped
        // packfile.
        for (i, (word, mask)) in to_filter.words.iter_mut().zip(self.type_iterator(ty)).enumerate() {
            *word &= !(mask & !tips.words.get(i).copied().unwrap_or(0));
        }

        // Clear any objects that weren't in the packfile (and so would
        // not have been caught by the loop above. We'll have to check
        // them individually.
        for (pos, obj, _) in self.ext_objects() {
            if obj.type_() == ty && !tips.get(pos) {
                to_filter.unset(pos);
            }
        }
    }

    fn get_size_by_pos(&self, pos: usize) -> u64 {
        let mut oi = ObjectInfo::new(WANT_SIZE);
        let total = self.num_objects_total() as usize;
        let (found, oid) = if pos < total {
            let (pack, ofs) = self.bit_pos_to_offset(pos as u32);
            (pack.packed_object_info(None, ofs, None, &mut oi), self.bit_pos_to_object_id(pos as u32))
        } else {
            let oid = self.ext_index.borrow().objects[pos - total].oid;
            (self.repo().objects().read_object_info(&oid, Some(&mut oi), 0).is_ok(), oid)
        };
        if !found {
            die!("unable to get size of {}", oid);
        }
        oi.size as u64
    }

    fn filter_bitmap_blob_limit(&self, tip_objects: &[ObjectRef], to_filter: &mut Bitmap, limit: u64) {
        let tips = self.find_tip_objects(tip_objects, ObjectType::Blob);
        let mut excluded = Vec::new();
        for (i, (word, mask)) in to_filter.words.iter().zip(self.type_iterator(ObjectType::Blob)).enumerate() {
            for_each_bit_in_word(word & mask, i * BITS_IN_EWORD, &mut |pos| {
                if !tips.get(pos) && self.get_size_by_pos(pos) >= limit {
                    excluded.push(pos);
                }
                true
            });
        }
        for pos in excluded {
            to_filter.unset(pos);
        }
        // As in C, these positions are not above those of all layers.
        let in_base = (self.num_objects_total() - self.of.num_objects()) as usize;
        for (pos, obj, _) in self.ext_objects() {
            let pos = pos - in_base;
            if obj.type_() == ObjectType::Blob
                && to_filter.get(pos)
                && !tips.get(pos)
                && self.get_size_by_pos(pos) >= limit
            {
                to_filter.unset(pos);
            }
        }
    }

    /// `filter_bitmap()`: false if the filter is not supported.
    fn filter_bitmap(&self, tips: &[ObjectRef], to_filter: &mut Bitmap, filter: &ListObjectsFilterOptions) -> bool {
        if !can_filter_bitmap(filter) {
            return false;
        }
        let mut exclude = |ty| self.filter_bitmap_exclude_type(tips, to_filter, ty);
        match &filter.choice {
            ListObjectsFilterChoice::BlobNone => exclude(ObjectType::Blob),
            ListObjectsFilterChoice::BlobLimit(limit) => self.filter_bitmap_blob_limit(tips, to_filter, *limit),
            ListObjectsFilterChoice::TreeDepth(_) => {
                exclude(ObjectType::Tree);
                exclude(ObjectType::Blob);
            }
            ListObjectsFilterChoice::ObjectType(object_type) => {
                for ty in [ObjectType::Tag, ObjectType::Commit, ObjectType::Tree, ObjectType::Blob] {
                    if ty != *object_type {
                        exclude(ty);
                    }
                }
            }
            ListObjectsFilterChoice::Combine(sub) => {
                for filter in sub {
                    self.filter_bitmap(tips, to_filter, filter);
                }
            }
            ListObjectsFilterChoice::Disabled
            | ListObjectsFilterChoice::SparseOid(_)
            | ListObjectsFilterChoice::Auto => {}
        }
        true
    }

    fn filter_packed_objects_from_bitmap(&self, result: &mut Bitmap) {
        let objects_nr = self.num_objects_total() as usize;
        let pos = (objects_nr / BITS_IN_EWORD).min(result.words.len());
        result.words[..pos].fill(0);
        for i in pos * BITS_IN_EWORD..objects_nr {
            result.unset(i);
        }
        for (pos, obj, _) in self.ext_objects() {
            if has_object_pack(self.repo(), &obj.oid) {
                result.unset(pos);
            }
        }
    }

    /// `for_each_bitmapped_object()`: filter bitmapped objects and iterate through
    /// all resulting objects, executing `show_reach` for each of them. Returns
    /// `-1` in case the filter is not supported, `0` otherwise. Aborts iteration
    /// and bubbles up the return value in case `show_reach()` returns non-zero.
    pub fn for_each_bitmapped_object(
        &self,
        filter: &ListObjectsFilterOptions,
        show_reach: &mut ShowReachableFn<'_>,
    ) -> i32 {
        if !can_filter_bitmap(filter) {
            return -1;
        }
        // We start from the all-1 bitmap and then filter down from there.
        let objects_nr = self.of.num_objects() as usize;
        let mut filtered_bitmap = Bitmap::with_words(objects_nr.div_ceil(BITS_IN_EWORD));
        filtered_bitmap.words[..objects_nr / BITS_IN_EWORD].fill(u64::MAX);
        for i in objects_nr / BITS_IN_EWORD * BITS_IN_EWORD..objects_nr {
            filtered_bitmap.set(i);
        }
        self.filter_bitmap(&[], &mut filtered_bitmap, filter);
        [ObjectType::Commit, ObjectType::Tree, ObjectType::Blob, ObjectType::Tag]
            .into_iter()
            .map(|ty| self.show_objects_for_type(&filtered_bitmap, ty, show_reach))
            .find(|&ret| ret != 0)
            .unwrap_or(0)
    }

    /// False means "stop trying further objects"; true means we may or may not have
    /// reused, but you can keep feeding bits.
    fn try_partial_reuse(
        &self,
        pack: &BitmappedPack,
        bitmap_pos: usize,
        pack_pos: u32,
        mut offset: i64,
        reuse: &mut Bitmap,
        cursor: &mut PackCursor,
    ) -> bool {
        if pack_pos >= pack.p.num_objects.get() {
            return false; // not actually in the pack
        }
        let delta_obj_offset = offset;
        let (ty, _) = pack.p.unpack_object_header(cursor, &mut offset);
        if ty < 0 {
            return false; // broken packfile, punt
        }
        if ty == OBJ_REF_DELTA || ty == OBJ_OFS_DELTA {
            // Find the position of the base object so we can look it up
            // in our bitmaps. If we can't come up with an offset, or if
            // that offset is not in the revidx, the pack is corrupt.
            // There's nothing we can do, so just punt on this object,
            // and the normal slow path will complain about it in
            // more detail.
            let Some(base_offset) = pack.p.get_delta_base(cursor, &mut offset, ty, delta_obj_offset) else {
                return true;
            };
            let base_bitmap_pos = match &self.of {
                // Cross-pack deltas are rejected for now, but could
                // theoretically be supported in the future.
                //
                // We would need to ensure that we're sending both
                // halves of the delta/base pair, regardless of whether
                // or not the two cross a pack boundary. If they do,
                // then we must convert the delta to an REF_DELTA to
                // refer back to the base in the other pack.
                BitmapOf::Midx(m) => m.midx_pair_to_pack_pos(pack.pack_int_id, base_offset),
                // We assume delta dependencies always point backwards.
                // This lets us do a single pass, and is basically
                // always true due to the way OFS_DELTAs work. You would
                // not typically find REF_DELTA in a bitmapped pack,
                // since we only bitmap packs we write fresh, and
                // OFS_DELTA is the default). But let's double check to
                // make sure the pack wasn't written with odd
                // parameters.
                BitmapOf::Pack(_) => pack.p.offset_to_pack_pos(base_offset).filter(|&base_pos| base_pos < pack_pos),
            };
            // And finally, if we're not sending the base as part of our
            // reuse chunk, then don't send this object either. The base
            // would come after us, along with other objects not
            // necessarily in the pack, which means we'd need to convert
            // to REF_DELTA on the fly. Better to just let the normal
            // object_entry code path handle it.
            if !base_bitmap_pos.is_some_and(|pos| reuse.get(pos as usize)) {
                return true;
            }
        }
        // If we got here, then the object is OK to reuse. Mark it.
        reuse.set(bitmap_pos);
        true
    }

    fn reuse_partial_packfile_from_bitmap_1(&self, pack: &BitmappedPack, result: &Bitmap, reuse: &mut Bitmap) {
        let mut cursor = PackCursor::default();
        let (start, nr) = (pack.bitmap_pos as usize, pack.bitmap_nr as usize);
        let mut first = start / BITS_IN_EWORD;
        if start == 0 {
            // If we're processing the first (in the case of a MIDX, the
            // preferred pack) or the only (in the case of single-pack
            // bitmaps) pack, then we can reuse whole words at a time.
            //
            // This is because we know that any deltas in this range *must*
            // have their bases chosen from the same pack, since:
            //
            // - In the single pack case, there is no other pack to choose
            //   them from.
            //
            // - In the MIDX case, the first pack is the preferred pack, so
            //   all ties are broken in favor of that pack (i.e. the one
            //   we're currently processing). So any duplicate bases will be
            //   resolved in favor of the pack we're processing.
            let max = (nr / BITS_IN_EWORD).min(reuse.words.len()).min(result.words.len());
            first = result.words[..max].iter().take_while(|&&word| word == u64::MAX).count();
            reuse.words[..first].fill(u64::MAX);
        }
        for (i, &word) in result.words.iter().enumerate().skip(first) {
            let go_on = for_each_bit_in_word(word, i * BITS_IN_EWORD, &mut |bit_pos| {
                if bit_pos < start {
                    return true;
                }
                if bit_pos >= start + nr {
                    return false;
                }
                let (pack_pos, ofs) = match &self.of {
                    BitmapOf::Midx(m) => {
                        let ofs = m.nth_midxed_offset(m.pack_pos_to_midx(bit_pos as u32));
                        let pack_pos = pack.p.offset_to_pack_pos(ofs).unwrap_or_else(|| {
                            BUG!("could not find object in pack {} at offset {} in MIDX", b(pack.p.basename()), ofs)
                        });
                        (pack_pos, ofs)
                    }
                    BitmapOf::Pack(_) => {
                        let pack_pos = (bit_pos - start) as u32;
                        if pack_pos >= pack.p.num_objects.get() {
                            BUG!(
                                "advanced beyond the end of pack {} ({} > {})",
                                b(pack.p.basename()),
                                pack_pos,
                                pack.p.num_objects.get()
                            );
                        }
                        (pack_pos, pack.p.pack_pos_to_offset(pack_pos))
                    }
                };
                // If we couldn't reuse
                // any bits, there is no point in trying more
                // bits in the current word, or any other words
                // in result.
                self.try_partial_reuse(pack, bit_pos, pack_pos, ofs, reuse, &mut cursor)
            });
            if !go_on {
                break;
            }
        }
    }

    /// `reuse_partial_packfile_from_bitmap()`: the packs and the objects of the
    /// result, which are removed from there, that can be copied verbatim.
    pub fn reuse_partial_packfile_from_bitmap(&self, multi_pack_reuse: bool) -> Option<(Vec<BitmappedPack>, Bitmap)> {
        let mut result = self.walk_result();
        let mut packs: Vec<BitmappedPack> = Vec::new();
        let mut objects_nr = 0;

        self.load_reverse_index();

        match &self.of {
            BitmapOf::Midx(m) if multi_pack_reuse && m.chunk_bitmapped_packs.is_some() => {
                for i in 0..m.total_packs() {
                    let Some(pack) = m.nth_bitmapped_pack(i) else {
                        let name =
                            m.layers().find(|m| i >= m.num_packs_in_base).map(|m| m.pack_name(i - m.num_packs_in_base));
                        warning!("unable to load pack: '{}', disabling pack-reuse", b(name.unwrap_or_default()));
                        return None;
                    };
                    if pack.bitmap_nr == 0 {
                        continue;
                    }
                    objects_nr += pack.p.num_objects.get() as usize;
                    if pack.p.is_valid() {
                        packs.push(pack);
                    }
                }
                qsort_by_key(&mut packs, |pack| pack.bitmap_pos);
            }
            of => {
                let (pack, pack_int_id, from_midx) = match of {
                    BitmapOf::Midx(m) => {
                        let bottom = m.layers().last().expect("there is a layer");
                        let Some(preferred) = bottom.midx_preferred_pack() else {
                            warning!("unable to compute preferred pack, disabling pack-reuse");
                            return None;
                        };
                        (bottom.nth_midxed_pack(preferred)?, preferred, Some(Rc::clone(m)))
                    }
                    // Any value for 'pack_int_id' will do here. When we
                    // process the pack via try_partial_reuse(), we won't
                    // use the `pack_int_id` field since we have a non-MIDX
                    // bitmap.
                    BitmapOf::Pack(p) => (*p, u32::MAX, None),
                };
                objects_nr = pack.num_objects.get() as usize;
                if pack.is_valid() {
                    let bitmap_nr = pack.num_objects.get();
                    packs.push(BitmappedPack { p: pack, bitmap_pos: 0, bitmap_nr, from_midx, pack_int_id });
                }
            }
        }
        if packs.is_empty() {
            return None;
        }

        let mut reuse = Bitmap::with_words(objects_nr.div_ceil(BITS_IN_EWORD));
        for pack in &packs {
            self.reuse_partial_packfile_from_bitmap_1(pack, &result, &mut reuse);
        }
        if reuse.is_empty() {
            return None;
        }

        // Drop any reused objects from the result, since they will not
        // need to be handled separately.
        *self.result.borrow_mut() = None;
        Rc::make_mut(&mut result).and_not(&reuse);
        *self.result.borrow_mut() = Some(result);
        Some((packs, reuse))
    }

    /// `bitmap_walk_contains()`
    pub fn walk_contains(&self, bitmap: Option<&Bitmap>, oid: &ObjectId) -> bool {
        bitmap.is_some_and(|bitmap| self.position(oid).is_some_and(|pos| bitmap.get(pos)))
    }

    /// `traverse_bitmap_commit_list()`
    pub fn traverse_bitmap_commit_list(&self, revs: &RevInfo, show_reachable: &mut ShowReachableFn<'_>) {
        let result = self.walk_result();
        for (ty, wanted) in [
            (ObjectType::Commit, true),
            (ObjectType::Tree, revs.tree_objects),
            (ObjectType::Blob, revs.blob_objects),
            (ObjectType::Tag, revs.tag_objects),
        ] {
            if wanted {
                self.show_objects_for_type(&result, ty, show_reachable);
            }
        }
        self.show_extended_objects(revs, show_reachable);
    }

    /// The number of objects of the given type in the result.
    fn count_object_type(&self, ty: ObjectType) -> u32 {
        let objects = self.walk_result();
        let packed: u32 =
            objects.words.iter().zip(self.type_iterator(ty)).map(|(word, filter)| (word & filter).count_ones()).sum();
        let extended = self.ext_objects().iter().filter(|(pos, obj, _)| obj.type_() == ty && objects.get(*pos)).count();
        packed + extended as u32
    }

    /// `count_bitmap_commit_list()`: the number of commits, trees, blobs and tags.
    pub fn count_bitmap_commit_list(&self) -> [u32; 4] {
        [ObjectType::Commit, ObjectType::Tree, ObjectType::Blob, ObjectType::Tag].map(|ty| self.count_object_type(ty))
    }

    /// `create_bitmap_mapping()`: 1 + the position in the new pack for each object,
    /// or 0. Also sets the hashes of the paths.
    pub fn create_bitmap_mapping(&self, mapping: &mut PackingData) -> Vec<u32> {
        match &self.of {
            BitmapOf::Pack(_) => {
                self.load_reverse_index();
            }
            BitmapOf::Midx(m) => {
                if !m.load_midx_revindex() {
                    BUG!("rebuild_existing_bitmaps: missing required rev-cache extension");
                }
            }
        }
        (0..self.num_objects_total())
            .map(|i| {
                let index_pos = self.bit_pos_to_index(i);
                let Some(oe) = mapping.find(&self.bit_pos_to_object_id(i)) else { return 0 };
                if mapping.objects[oe].hash == 0 {
                    mapping.objects[oe].hash = self.name_hash(index_pos);
                }
                mapping.in_pack_pos[oe] + 1
            })
            .collect()
    }

    /// `bitmap_has_oid_in_uninteresting()`: after a traversal has been performed by
    /// [`prepare_bitmap_walk`], this can be queried to see if a particular object
    /// was reachable from any of the objects flagged as UNINTERESTING.
    pub fn has_oid_in_uninteresting(&self, oid: &ObjectId) -> bool {
        self.walk_contains(self.haves.borrow().as_deref(), oid)
    }

    fn get_disk_usage_for_type(&self, ty: ObjectType) -> i64 {
        let result = self.walk_result();
        let mut total = 0;
        for (i, (word, filter)) in result.words.iter().zip(self.type_iterator(ty)).enumerate() {
            for_each_bit_in_word(word & filter, i * BITS_IN_EWORD, &mut |pos| {
                let (pack, offset) = self.bit_pos_to_offset(pos as u32);
                let pack_pos = match &self.of {
                    BitmapOf::Pack(_) => pos as u32,
                    BitmapOf::Midx(_) => pack.offset_to_pack_pos(offset).unwrap_or_else(|| {
                        die!(
                            "could not find '{}' in pack '{}' at offset {}",
                            self.bit_pos_to_object_id(pos as u32),
                            b(&pack.pack_name),
                            offset
                        )
                    }),
                };
                total += pack.pack_pos_to_offset(pack_pos + 1) - offset;
                true
            });
        }
        total
    }

    fn get_disk_usage_for_extended(&self) -> i64 {
        let result = self.walk_result();
        let mut total = 0;
        for (_, obj, _) in self.ext_objects().into_iter().filter(|(pos, _, _)| result.get(*pos)) {
            let mut oi = ObjectInfo::new(WANT_DISK_SIZE);
            if self.repo().objects().read_object_info(&obj.oid, Some(&mut oi), 0).is_err() {
                die!("unable to get disk usage of '{}'", obj.oid);
            }
            total += oi.disk_size;
        }
        total
    }

    /// `get_disk_usage_from_bitmap()`
    pub fn get_disk_usage(&self, revs: &RevInfo) -> i64 {
        let mut total = self.get_disk_usage_for_type(ObjectType::Commit);
        if revs.tree_objects {
            total += self.get_disk_usage_for_type(ObjectType::Tree);
        }
        if revs.blob_objects {
            total += self.get_disk_usage_for_type(ObjectType::Blob);
        }
        if revs.tag_objects {
            total += self.get_disk_usage_for_type(ObjectType::Tag);
        }
        total + self.get_disk_usage_for_extended()
    }

    /// All bitmapped commits, which bypasses the commit lookup table (if one
    /// exists) by forcing the bitmap to eagerly load its entries.
    fn all_bitmapped_commits(&self) -> Vec<(ObjectId, usize)> {
        if self.table_lookup.is_some() && !self.load_bitmap_entries_v1() {
            die!("failed to load bitmap indexes");
        }
        let stored = self.stored.borrow();
        self.bitmaps.borrow().iter().map(|(oid, &at)| (*oid, stored[at].map_pos)).collect()
    }

    fn dump_ewah_object_ids(&self, bitmap: Option<&EwahBitmap>) {
        if let Some(bitmap) = bitmap {
            bitmap.each_bit(|pos| printf!("{}\n", self.bit_pos_to_object_id(pos as u32)));
        }
    }
}

/// `can_filter_bitmap()`: check whether the filter can be computed via the bitmap.
pub fn can_filter_bitmap(filter: &ListObjectsFilterOptions) -> bool {
    match &filter.choice {
        ListObjectsFilterChoice::Disabled
        | ListObjectsFilterChoice::BlobNone
        | ListObjectsFilterChoice::BlobLimit(_)
        | ListObjectsFilterChoice::TreeDepth(0)
        | ListObjectsFilterChoice::ObjectType(_) => true,
        ListObjectsFilterChoice::TreeDepth(_)
        | ListObjectsFilterChoice::SparseOid(_)
        | ListObjectsFilterChoice::Auto => false,
        ListObjectsFilterChoice::Combine(sub) => sub.iter().all(can_filter_bitmap),
    }
}

/// `prepare_bitmap_walk()`: performs the walk with bitmaps. `None` if that is not
/// possible, in which case `revs` can still be used.
pub fn prepare_bitmap_walk(revs: &mut RevInfo, filter_provided_objects: bool) -> Option<Rc<BitmapIndex>> {
    // We can't do pathspec limiting with bitmaps, because we don't know
    // which commits are associated with which object changes (let alone
    // even which objects are associated with which paths).
    if revs.prune || !can_filter_bitmap(&revs.filter) {
        return None;
    }

    // try to open a bitmapped pack, but don't parse it yet
    // because we may not need to use it
    let bitmap_git = open_bitmap(revs.repo)?;

    let (mut wants, mut haves) = (Vec::new(), Vec::new());
    for entry in &revs.pending {
        let mut object = entry.item;
        if object.type_() == ObjectType::None {
            object = revs.repo.parse_object_or_die(&object.oid, None);
        }
        let mut insert = |object: ObjectRef| {
            if object.has(UNINTERESTING) { haves.push(object) } else { wants.push(object) }
        };
        while let Some(tag) = object.as_tag() {
            insert(object);
            object = revs.repo.parse_object_or_die(&tag.tagged_oid(), None);
            object.set_flags(tag.object.flags() & UNINTERESTING);
        }
        insert(object);
    }

    let use_boundary_traversal = if crate::wrapper::getenv(GIT_TEST_PACK_USE_BITMAP_BOUNDARY_TRAVERSAL).is_some() {
        git_env_bool(GIT_TEST_PACK_USE_BITMAP_BOUNDARY_TRAVERSAL, false)
    } else {
        revs.repo.settings().pack_use_bitmap_boundary_traversal
    };

    // if we have a HAVES list, but none of those haves is contained
    // in the packfile that has a bitmap, we don't have anything to
    // optimize here
    if !use_boundary_traversal && !haves.is_empty() && !bitmap_git.in_bitmapped_pack(&haves) {
        return None;
    }

    // if we don't want anything, we're done here
    if wants.is_empty() {
        return None;
    }

    // now we're going to use bitmaps, so load the actual bitmap entries
    // from disk. this is the point of no return; after this the rev_list
    // becomes invalidated and we must perform the revwalk through bitmaps
    if !bitmap_git.load_bitmap() {
        return None;
    }
    let bitmap_git = Rc::new(bitmap_git);

    if !use_boundary_traversal {
        revs.pending.clear();
    }

    let repo = Some(bitmap_git.repo());
    let mut haves_bitmap = None;
    if !haves.is_empty() {
        haves_bitmap = if use_boundary_traversal {
            trace2::region_enter("pack-bitmap", "haves/boundary", repo);
            let found = bitmap_git.find_boundary_objects(revs, &haves);
            trace2::region_leave("pack-bitmap", "haves/boundary", repo);
            Some(found)
        } else {
            trace2::region_enter("pack-bitmap", "haves/classic", repo);
            revs.ignore_missing_links = true;
            let found = bitmap_git.find_objects(revs, &haves, None);
            reset_revision_walk();
            revs.ignore_missing_links = false;
            trace2::region_leave("pack-bitmap", "haves/classic", repo);
            found
        };
        if haves_bitmap.is_none() {
            BUG!("failed to perform bitmap walk");
        }
    }
    let haves_bitmap = haves_bitmap.map(Rc::new);

    if use_boundary_traversal {
        revs.pending.clear();
        reset_revision_walk();
    }

    let Some(mut wants_bitmap) = bitmap_git.find_objects(revs, &wants, haves_bitmap.as_ref()) else {
        BUG!("failed to perform bitmap walk")
    };
    if let Some(haves_bitmap) = &haves_bitmap {
        wants_bitmap.and_not(haves_bitmap);
    }

    let is_filtered = revs.filter.choice != ListObjectsFilterChoice::Disabled;
    let tips = if is_filtered && filter_provided_objects { &[] } else { &wants[..] };
    bitmap_git.filter_bitmap(tips, &mut wants_bitmap, &revs.filter);

    if revs.unpacked {
        bitmap_git.filter_packed_objects_from_bitmap(&mut wants_bitmap);
    }

    *bitmap_git.result.borrow_mut() = Some(Rc::new(wants_bitmap));
    *bitmap_git.haves.borrow_mut() = haves_bitmap;

    for (key, nr) in [
        ("pseudo_merges_satisfied", &PSEUDO_MERGES_SATISFIED_NR),
        ("pseudo_merges_cascades", &PSEUDO_MERGES_CASCADES_NR),
        ("bitmap/hits", &EXISTING_BITMAPS_HITS_NR),
        ("bitmap/misses", &EXISTING_BITMAPS_MISSES_NR),
        ("bitmap/roots_with_bitmap", &ROOTS_WITH_BITMAPS_NR),
        ("bitmap/roots_without_bitmap", &ROOTS_WITHOUT_BITMAPS_NR),
    ] {
        trace2::data_intmax("bitmap", repo, key, i64::from(nr.load(Relaxed)));
    }
    Some(bitmap_git)
}

/// `show_object()`: sets the bits of what is listed.
struct FillIn<'a> {
    index: &'a BitmapIndex,
    base: &'a RefCell<Bitmap>,
}

impl ShowObjects for FillIn<'_> {
    fn show_commit(&mut self, _: &mut RevInfo, _: CommitRef) {}

    fn show_object(&mut self, _: &mut RevInfo, object: ObjectRef, name: &[u8]) {
        let pos = self.index.position_or_add(object, name);
        self.base.borrow_mut().set(pos);
    }
}

/// `show_boundary_commit()`
struct BoundaryWalk<'a> {
    index: &'a BitmapIndex,
    base: Option<Bitmap>,
    boundary: Vec<CommitRef>,
}

impl ShowObjects for BoundaryWalk<'_> {
    fn show_commit(&mut self, _: &mut RevInfo, commit: CommitRef) {
        if commit.object.has(BOUNDARY) {
            self.boundary.push(commit);
        }
        if commit.object.has(UNINTERESTING) && !self.index.walk_contains(self.base.as_ref(), &commit.object.oid) {
            self.index.add_commit_to_bitmap(&mut self.base, commit);
        }
    }

    fn show_object(&mut self, _: &mut RevInfo, _: ObjectRef, _: &[u8]) {
        BUG!("should not be called");
    }
}

/// `struct bitmap_test_data`
struct BitmapTest<'a> {
    bitmap_git: &'a BitmapIndex,
    base: Bitmap,
    /// Of each layer, the newest first: its first position, and what is of each type.
    layers: Vec<(usize, [(ObjectType, Bitmap); 4])>,
    prg: Progress,
    seen: u64,
}

impl BitmapTest<'_> {
    fn check(&mut self, obj: ObjectRef) {
        let Some(pos) = self.bitmap_git.position(&obj.oid) else { die!("object not in bitmap: '{}'", obj.oid) };
        // Only the layer that has the object counts.
        let Some((_, types)) = self.layers.iter().find(|(first, _)| pos >= *first) else {
            BUG!("NULL base bitmap for object position: {}", pos)
        };
        let mut found = types.iter().filter(|(_, bitmap)| bitmap.get(pos)).map(|(ty, _)| *ty);
        let Some(bitmap_type) = found.next() else { die!("object '{}' not found in type bitmaps", obj.oid) };
        if found.next().is_some() {
            die!("object '{}' does not have a unique type", obj.oid);
        }
        if bitmap_type != obj.type_() {
            die!("object '{}': real type '{}', expected: '{}'", obj.oid, obj.type_().name(), bitmap_type.name());
        }
        self.base.set(pos);
        self.seen += 1;
        self.prg.display(self.seen);
    }
}

impl ShowObjects for BitmapTest<'_> {
    fn show_commit(&mut self, _: &mut RevInfo, commit: CommitRef) {
        self.check(commit.obj());
    }

    fn show_object(&mut self, _: &mut RevInfo, object: ObjectRef, _: &[u8]) {
        self.check(object);
    }
}

/// `test_bitmap_walk()`: compares the bitmap of a commit with a walk.
pub fn test_bitmap_walk(revs: &mut RevInfo) {
    let Some(bitmap_git) = prepare_bitmap_git(revs.repo) else { die!("failed to load bitmap indexes") };
    if revs.pending.len() != 1 {
        die!("you must specify exactly one commit to test");
    }
    let total: u32 = bitmap_git.layers().map(|index| index.entry_count).sum();
    eprintf!(
        "Bitmap v{} test ({} entries{}, {} total)\n",
        bitmap_git.version,
        bitmap_git.entry_count,
        if bitmap_git.table_lookup.is_some() { "" } else { " loaded" },
        total
    );

    let root = revs.pending[0].item;
    let Some((bm, found)) = root.as_commit().and_then(|commit| bitmap_git.find_bitmap_for_commit(commit)) else {
        die!("commit '{}' doesn't have an indexed bitmap", root.oid);
    };
    eprintf!("Found bitmap for '{}'. {} bits / {:08x} checksum\n", root.oid, bm.bit_size(), bm.checksum());
    match &found.of {
        BitmapOf::Midx(m) => eprintf!("Located via MIDX '{}'.\n", m.checksum()),
        BitmapOf::Pack(p) => eprintf!("Located via pack '{}'.\n", p.hash.get()),
    }
    let result = Bitmap::from_ewah(&bm);

    revs.tag_objects = true;
    revs.tree_objects = true;
    revs.blob_objects = true;
    if !revs.prepare_walk() {
        die!("revision walk setup failed");
    }

    let layers = bitmap_git.layers().map(|index| {
        let first = match &index.of {
            BitmapOf::Midx(m) => m.num_objects_in_base as usize,
            BitmapOf::Pack(_) => 0,
        };
        let types = [ObjectType::Commit, ObjectType::Tree, ObjectType::Blob, ObjectType::Tag];
        let bitmaps = index.types.get().unwrap_or_else(|| BUG!("the bitmap has not been loaded"));
        (first, types.map(|ty| (ty, Bitmap::from_ewah(&bitmaps[type_index(ty)]))))
    });
    let mut test = BitmapTest {
        bitmap_git: &bitmap_git,
        base: Bitmap::new(),
        layers: layers.collect(),
        prg: start_progress(revs.repo, "Verifying bitmap entries", result.popcount() as u64),
        seen: 0,
    };
    traverse_commit_list(revs, &mut test);
    test.prg.stop();

    if !result.equals(&test.base) {
        die!("mismatch in bitmap results");
    }
    eprintf!("OK!\n");
}

/// `test_bitmap_commits()`.
pub fn test_bitmap_commits(r: &'static Repository) -> i32 {
    let Some(bitmap_git) = prepare_bitmap_git(r) else { die!("failed to load bitmap indexes") };
    for (oid, _) in bitmap_git.all_bitmapped_commits() {
        printf!("{}\n", oid);
    }
    0
}

/// `test_bitmap_commits_with_offset()`.
pub fn test_bitmap_commits_with_offset(r: &'static Repository) -> i32 {
    let Some(bitmap_git) = prepare_bitmap_git(r) else { die!("failed to load bitmap indexes") };
    for (oid, map_pos) in bitmap_git.all_bitmapped_commits() {
        // The positions of the commit, the XOR offset, the flags and the bitmap
        printf!("{} {} {} {} {}\n", oid, map_pos, map_pos + 4, map_pos + 5, map_pos + 6);
    }
    0
}

/// `test_bitmap_hashes()`
pub fn test_bitmap_hashes(r: &'static Repository) -> i32 {
    let Some(bitmap_git) = prepare_bitmap_git(r) else { return 0 };
    if bitmap_git.hashes.is_none() {
        return 0;
    }
    for i in 0..bitmap_git.of.num_objects() {
        let index_pos = bitmap_git.bit_pos_to_index(i);
        printf!("{} {}\n", bitmap_git.bit_pos_to_object_id(i), bitmap_git.name_hash(index_pos));
    }
    0
}

/// `test_bitmap_pseudo_merges()`
pub fn test_bitmap_pseudo_merges(r: &'static Repository) -> i32 {
    let Some(bitmap_git) = prepare_bitmap_git(r) else { return 0 };
    let map = &bitmap_git.pseudo_merges;
    for merge in &map.v {
        let commits = map.commits(merge).map_or(0, EwahBitmap::popcount);
        let objects = map.bitmap(merge).map_or(0, |bitmap| bitmap.popcount());
        printf!("at={}, commits={}, objects={}\n", merge.at, commits, objects);
    }
    0
}

fn test_bitmap_pseudo_merge(r: &'static Repository, n: u32, objects: bool) -> i32 {
    let Some(bitmap_git) = prepare_bitmap_git(r).filter(|index| !index.pseudo_merges.v.is_empty()) else { return 0 };
    let map = &bitmap_git.pseudo_merges;
    let Some(merge) = map.v.get(n as usize) else {
        return error!("pseudo-merge index out of range ({} >= {})", n, map.v.len());
    };
    if objects {
        bitmap_git.dump_ewah_object_ids(map.bitmap(merge).as_deref());
    } else {
        bitmap_git.dump_ewah_object_ids(map.commits(merge));
    }
    0
}

/// `test_bitmap_pseudo_merge_commits()`
pub fn test_bitmap_pseudo_merge_commits(r: &'static Repository, n: u32) -> i32 {
    test_bitmap_pseudo_merge(r, n, false)
}

/// `test_bitmap_pseudo_merge_objects()`
pub fn test_bitmap_pseudo_merge_objects(r: &'static Repository, n: u32) -> i32 {
    test_bitmap_pseudo_merge(r, n, true)
}

/// `rebuild_bitmap()`: false if the bitmap has objects that are not in the new
/// pack.
pub fn rebuild_bitmap(reposition: &[u32], source: &EwahBitmap, dest: &mut Bitmap) -> bool {
    source.iter().enumerate().all(|(i, word)| {
        for_each_bit_in_word(word, i * BITS_IN_EWORD, &mut |pos| {
            let bit_pos = reposition.get(pos).copied().unwrap_or(0);
            if bit_pos > 0 {
                dest.set(bit_pos as usize - 1);
            }
            bit_pos > 0 // otherwise can't reuse, we don't have the object
        })
    })
}

fn bitmap_preferred_tips(r: &'static Repository) -> Vec<Vec<u8>> {
    r.config_get_string_multi("pack.preferbitmaptips").ok().flatten().unwrap_or_default()
}

/// `for_each_preferred_bitmap_tip()`: iterate over all references that are
/// configured as preferred bitmap tips via "pack.preferBitmapTips".
pub fn for_each_preferred_bitmap_tip(repo: &'static Repository, cb: &mut dyn FnMut(&Reference<'_>) -> i32) {
    for mut prefix in bitmap_preferred_tips(repo) {
        if !prefix.ends_with(b"/") {
            prefix.push(b'/');
        }
        let opts = RefsForEachRefOptions { prefix: Some(&prefix), ..Default::default() };
        get_main_ref_store(repo).for_each_ref_ext(&opts, cb);
    }
}

/// `bitmap_is_preferred_refname()`
pub fn bitmap_is_preferred_refname(r: &'static Repository, refname: &[u8]) -> bool {
    bitmap_preferred_tips(r).iter().any(|prefix| refname.starts_with(prefix))
}

fn verify_bitmap_file(algo: HashAlgo, name: &[u8]) -> bool {
    let fd = git_open(name);
    // It is OK to not have the file.
    if fd < 0 {
        return true;
    }
    let Some(st) = fstat(fd) else {
        close(fd);
        return true;
    };
    let data = Mmap::map_or_die(fd, 0, st.st_size as usize);
    close(fd);
    if !hashfile_checksum_valid(algo, &data) {
        error!("bitmap file '{}' has invalid checksum", b(name));
        return false;
    }
    true
}

/// `verify_bitmap_files()`: whether all bitmap files of the source are intact.
pub fn verify_bitmap_files(source: &'static OdbSourcePacked) -> bool {
    let algo = source.base().odb.repo.hash_algo();
    let mut ok = true;
    if let Some(m) = source.get_multi_pack_index() {
        ok &= verify_bitmap_file(algo, &midx_bitmap_filename(&m));
    }
    for p in source.get_packs() {
        ok &= verify_bitmap_file(algo, &pack_bitmap_filename(p));
    }
    ok
}
