//! Multi-pack indices: reading and verifying. Ported from midx.c.
//!
//! An index may be split into a chain of layers. Positions of objects and packs
//! count from the first layer on, so the functions taking them work on any
//! position below the end of the given layer.

use crate::bswap::{get_be32, get_be64};
use crate::chunk_format::{ChunkFile, oid_version};
use crate::csum_file::hashfile_checksum_valid;
use crate::dir::remove_path;
use crate::hash::{HashAlgo, ObjectId};
use crate::hash_lookup::{bsearch_hash, objects_of_fanout};
use crate::hex::get_oid_hex;
use crate::mmap::Mmap;
use crate::object_file::git_open;
use crate::odb::source::OdbSource;
use crate::odb::source_packed::OdbSourcePacked;
use crate::packfile::{PackEntry, PackedGit, for_each_file_in_pack_dir, for_each_file_in_pack_subdir};
use crate::parse::git_env_bool;
use crate::progress::Progress;
use crate::progress::{start_delayed_progress, start_sparse_progress};
use crate::qsort::qsort_by_key;
use crate::repository::Repository;
use crate::stdio::Stream;
use crate::trace2;
use crate::usage::{b, set_errno};
use crate::wrapper::{close, fstat, stat, unlink};
use std::cell::{Cell, OnceCell, RefCell};
use std::cmp::Ordering;
use std::ops::Range;
use std::rc::Rc;

pub const MIDX_SIGNATURE: u32 = 0x4d49_4458; // "MIDX"
pub const MIDX_VERSION_V1: u8 = 1;
pub const MIDX_VERSION_V2: u8 = 2;
const MIDX_BYTE_FILE_VERSION: usize = 4;
const MIDX_BYTE_HASH_VERSION: usize = 5;
const MIDX_BYTE_NUM_CHUNKS: usize = 6;
const MIDX_BYTE_NUM_PACKS: usize = 8;
pub(crate) const MIDX_HEADER_SIZE: usize = 12;
pub(crate) const MIDX_CHUNK_ALIGNMENT: u64 = 4;
pub(crate) const MIDX_CHUNKID_PACKNAMES: u32 = 0x504e_414d; // "PNAM"
pub(crate) const MIDX_CHUNKID_BITMAPPEDPACKS: u32 = 0x4254_4d50; // "BTMP"
pub(crate) const MIDX_CHUNKID_OIDFANOUT: u32 = 0x4f49_4446; // "OIDF"
pub(crate) const MIDX_CHUNKID_OIDLOOKUP: u32 = 0x4f49_444c; // "OIDL"
pub(crate) const MIDX_CHUNKID_OBJECTOFFSETS: u32 = 0x4f4f_4646; // "OOFF"
pub(crate) const MIDX_CHUNKID_LARGEOFFSETS: u32 = 0x4c4f_4646; // "LOFF"
pub(crate) const MIDX_CHUNKID_REVINDEX: u32 = 0x5249_4458; // "RIDX"
pub const MIDX_CHUNKID_BASE: u32 = 0x4241_5345; // "BASE"
pub(crate) const MIDX_CHUNK_OFFSET_WIDTH: usize = 2 * 4;
pub(crate) const MIDX_LARGE_OFFSET_NEEDED: u32 = 0x8000_0000;
pub(crate) const MIDX_CHUNK_BITMAPPED_PACKS_WIDTH: usize = 2 * 4;

pub const MIDX_PROGRESS: u32 = 1 << 0;
pub const MIDX_WRITE_REV_INDEX: u32 = 1 << 1;
pub const MIDX_WRITE_BITMAP: u32 = 1 << 2;
pub const MIDX_WRITE_BITMAP_HASH_CACHE: u32 = 1 << 3;
pub const MIDX_WRITE_BITMAP_LOOKUP_TABLE: u32 = 1 << 4;
pub const MIDX_WRITE_INCREMENTAL: u32 = 1 << 5;
pub const MIDX_WRITE_COMPACT: u32 = 1 << 6;
pub const MIDX_WRITE_NO_CHAIN: u32 = 1 << 7;

pub const MIDX_EXT_REV: &str = "rev";
pub const MIDX_EXT_BITMAP: &str = "bitmap";
pub const MIDX_EXT_MIDX: &str = "midx";

#[derive(Clone, Copy)]
enum MidxPack {
    NotLoaded,
    /// `MIDX_PACK_ERROR`
    Error,
    Loaded(&'static PackedGit),
}

/// `struct multi_pack_index`: one layer.
pub struct MultiPackIndex {
    pub source: &'static OdbSourcePacked,
    data: Mmap,
    /// A separate .rev file.
    pub(crate) revindex_map: RefCell<Option<Mmap>>,
    /// Whether `revindex_data` is set: from the file, or else from the chunk.
    pub(crate) revindex_loaded: Cell<bool>,
    pub version: u8,
    hash_len: usize,
    pub num_chunks: u8,
    pub num_packs: u32,
    pub num_objects: u32,
    /// `None` until determined, `Some(None)` if there is no reverse index.
    preferred_pack_idx: Cell<Option<Option<u32>>>,
    pub has_chain: bool,
    pub(crate) chunk_bitmapped_packs: Option<Range<usize>>,
    chunk_oid_fanout: Range<usize>,
    chunk_oid_lookup: Range<usize>,
    chunk_object_offsets: Range<usize>,
    chunk_large_offsets: Option<Range<usize>>,
    pub(crate) chunk_revindex: Option<Range<usize>>,
    pub base_midx: Option<Rc<MultiPackIndex>>,
    pub num_objects_in_base: u32,
    pub num_packs_in_base: u32,
    pack_names: Vec<Range<usize>>,
    pack_names_sorted: OnceCell<Vec<u32>>,
    packs: RefCell<Vec<MidxPack>>,
}

/// `struct bitmapped_pack`: the objects of a pack in the order of the
/// pseudo-pack.
#[derive(Clone)]
pub struct BitmappedPack {
    pub p: &'static PackedGit,
    pub bitmap_pos: u32,
    pub bitmap_nr: u32,
    /// The layer the pack is from, if any.
    pub from_midx: Option<Rc<MultiPackIndex>>,
    pub pack_int_id: u32,
}

/// `enum midx_fill_result`
pub enum MidxFill {
    /// The midx does not know the object, or it is known to be corrupt.
    Miss,
    Hit(PackEntry),
    /// We can no longer open the pack that has the object: the signature of a
    /// concurrent repack having removed that pack.
    OwnerUnavailable,
}

/// `get_midx_filename()`
pub fn get_midx_filename(source: &OdbSourcePacked) -> Vec<u8> {
    xstrfmt!("{}/pack/multi-pack-index", b(source.base().path()))
}

/// `get_midx_filename_ext()`
pub fn get_midx_filename_ext(source: &OdbSourcePacked, hash: &ObjectId, ext: &str) -> Vec<u8> {
    xstrfmt!("{}/pack/multi-pack-index-{}.{}", b(source.base().path()), hash, ext)
}

/// `get_midx_chain_dirname()`
pub fn get_midx_chain_dirname(source: &OdbSourcePacked) -> Vec<u8> {
    xstrfmt!("{}/pack/multi-pack-index.d", b(source.base().path()))
}

/// `get_midx_chain_filename()`
pub fn get_midx_chain_filename(source: &OdbSourcePacked) -> Vec<u8> {
    xstrfmt!("{}/multi-pack-index-chain", b(&get_midx_chain_dirname(source)))
}

/// `get_split_midx_filename_ext()`
pub fn get_split_midx_filename_ext(source: &OdbSourcePacked, hash: &ObjectId, ext: &str) -> Vec<u8> {
    xstrfmt!("{}/multi-pack-index-{}.{}", b(&get_midx_chain_dirname(source)), hash, ext)
}

/// `midx_read_oid_fanout()`: returns the number of objects.
fn midx_read_oid_fanout(chunk: &[u8]) -> Option<u32> {
    if chunk.len() != 4 * 256 {
        error!("multi-pack-index OID fanout is of the wrong size");
        return None;
    }
    match objects_of_fanout(chunk) {
        Ok(num_objects) => Some(num_objects),
        Err(i) => {
            let (fanout1, fanout2) = (get_be32(chunk, 4 * (i - 1)), get_be32(chunk, 4 * i));
            error!("oid fanout out of order: fanout[{}] = {:x} > {:x} = fanout[{}]", i - 1, fanout1, fanout2, i);
            None
        }
    }
}

/// What [`read_layout`] found out about a file; the chunks and names are ranges of it.
struct MidxLayout {
    version: u8,
    num_chunks: u8,
    num_packs: u32,
    num_objects: u32,
    chunk_bitmapped_packs: Option<Range<usize>>,
    chunk_oid_fanout: Range<usize>,
    chunk_oid_lookup: Range<usize>,
    chunk_object_offsets: Range<usize>,
    chunk_large_offsets: Option<Range<usize>>,
    chunk_revindex: Option<Range<usize>>,
    pack_names: Vec<Range<usize>>,
}

/// The part of `load_multi_pack_index_one()` that looks at the contents of the file, which has at least a header and a hash.
fn read_layout(data: &[u8], algo: HashAlgo) -> Option<MidxLayout> {
    let signature = get_be32(data, 0);
    if signature != MIDX_SIGNATURE {
        die!("multi-pack-index signature 0x{:08x} does not match signature 0x{:08x}", signature, MIDX_SIGNATURE);
    }
    let version = data[MIDX_BYTE_FILE_VERSION];
    if version != MIDX_VERSION_V1 && version != MIDX_VERSION_V2 {
        die!("multi-pack-index version {} not recognized", version);
    }
    let hash_version = data[MIDX_BYTE_HASH_VERSION];
    if hash_version != oid_version(algo) {
        error!("multi-pack-index hash version {} does not match version {}", hash_version, oid_version(algo));
        return None;
    }
    let num_chunks = data[MIDX_BYTE_NUM_CHUNKS];
    let num_packs = get_be32(data, MIDX_BYTE_NUM_PACKS);
    let cf =
        ChunkFile::read_table_of_contents(data, algo, MIDX_HEADER_SIZE, usize::from(num_chunks), MIDX_CHUNK_ALIGNMENT)?;

    let Some(chunk_pack_names) = cf.chunk(MIDX_CHUNKID_PACKNAMES) else {
        die!("multi-pack-index required pack-name chunk missing or corrupted");
    };
    let fanout = cf.chunk(MIDX_CHUNKID_OIDFANOUT);
    let Some((chunk_oid_fanout, num_objects)) =
        fanout.and_then(|chunk| midx_read_oid_fanout(&data[chunk.clone()]).map(|nr| (chunk, nr)))
    else {
        die!("multi-pack-index required OID fanout chunk missing or corrupted");
    };
    let n = num_objects as usize;
    let lookup = cf.chunk(MIDX_CHUNKID_OIDLOOKUP).filter(|chunk| {
        let sized = chunk.len() == n * algo.rawsz();
        if !sized {
            error!("multi-pack-index OID lookup chunk is the wrong size");
        }
        sized
    });
    let Some(chunk_oid_lookup) = lookup else {
        die!("multi-pack-index required OID lookup chunk missing or corrupted");
    };
    let offsets = cf.chunk(MIDX_CHUNKID_OBJECTOFFSETS).filter(|chunk| {
        let sized = chunk.len() == n * MIDX_CHUNK_OFFSET_WIDTH;
        if !sized {
            error!("multi-pack-index object offset chunk is the wrong size");
        }
        sized
    });
    let Some(chunk_object_offsets) = offsets else {
        die!("multi-pack-index required object offsets chunk missing or corrupted");
    };
    let chunk_large_offsets = cf.chunk(MIDX_CHUNKID_LARGEOFFSETS);
    let test_chunk = |env, id| if git_env_bool(env, true) { cf.chunk(id) } else { None };
    let chunk_bitmapped_packs = test_chunk("GIT_TEST_MIDX_READ_BTMP", MIDX_CHUNKID_BITMAPPEDPACKS);
    let chunk_revindex = test_chunk("GIT_TEST_MIDX_READ_RIDX", MIDX_CHUNKID_REVINDEX);

    let mut pack_names: Vec<Range<usize>> = Vec::new();
    let mut cur = chunk_pack_names.start;
    for _ in 0..num_packs {
        let Some(len) = data[cur..chunk_pack_names.end].iter().position(|&c| c == 0) else {
            die!("multi-pack-index pack-name chunk is too short");
        };
        let name = cur..cur + len;
        if version == MIDX_VERSION_V1
            && let Some(previous) = pack_names.last()
            && data[name.clone()] <= data[previous.clone()]
        {
            die!(
                "multi-pack-index pack names out of order: '{}' before '{}'",
                b(&data[previous.clone()]),
                b(&data[name])
            );
        }
        cur = name.end + 1;
        pack_names.push(name);
    }
    Some(MidxLayout {
        version,
        num_chunks,
        num_packs,
        num_objects,
        chunk_bitmapped_packs,
        chunk_oid_fanout,
        chunk_oid_lookup,
        chunk_object_offsets,
        chunk_large_offsets,
        chunk_revindex,
        pack_names,
    })
}

/// The position within a layer of an object or pack of the chain, which is not in a layer below. `total` counts those up to this layer
/// and wraps, as in C: nothing is found then.
fn position_in_layer(pos: u32, total: u32, in_base: u32) -> Option<u32> {
    (pos < total).then(|| pos - in_base)
}

/// The offset of an object in its pack. The position has been compared with the number of objects.
fn object_offset(offsets: &[u8], large_offsets: Option<&[u8]>, pos: u32) -> i64 {
    let offset32 = get_be32(offsets, pos as usize * MIDX_CHUNK_OFFSET_WIDTH + 4);
    if let Some(chunk) = large_offsets
        && offset32 & MIDX_LARGE_OFFSET_NEEDED != 0
    {
        let i = (offset32 ^ MIDX_LARGE_OFFSET_NEEDED) as usize;
        if i >= chunk.len() / 8 {
            die!("multi-pack-index large offset out of bounds");
        }
        return get_be64(chunk, 8 * i) as i64;
    }
    i64::from(offset32)
}

/// The pack of an object, by its number in the layer. The position has been compared with the number of objects.
fn object_pack(offsets: &[u8], pos: u32, num_packs: u32) -> u32 {
    let pack_int_id = get_be32(offsets, pos as usize * MIDX_CHUNK_OFFSET_WIDTH);
    if pack_int_id >= num_packs {
        die!("bad pack-int-id: {} ({} total packs)", pack_int_id, num_packs);
    }
    pack_int_id
}

fn load_multi_pack_index_one(source: &'static OdbSourcePacked, midx_name: &[u8]) -> Option<MultiPackIndex> {
    let algo = source.base().odb.repo.hash_algo();
    let fd = git_open(midx_name);
    if fd < 0 {
        return None;
    }
    let Some(st) = fstat(fd) else {
        error_errno!("failed to read {}", b(midx_name));
        close(fd);
        return None;
    };
    let midx_size = st.st_size as usize;
    if midx_size < MIDX_HEADER_SIZE + algo.rawsz() {
        error!("multi-pack-index file {} is too small", b(midx_name));
        close(fd);
        return None;
    }
    let data = Mmap::map_or_die(fd, 0, midx_size);
    close(fd);

    let MidxLayout {
        version,
        num_chunks,
        num_packs,
        num_objects,
        chunk_bitmapped_packs,
        chunk_oid_fanout,
        chunk_oid_lookup,
        chunk_object_offsets,
        chunk_large_offsets,
        chunk_revindex,
        pack_names,
    } = read_layout(&data, algo)?;

    let r = Some(source.base().odb.repo);
    trace2::data_intmax("midx", r, "load/num_packs", i64::from(num_packs));
    trace2::data_intmax("midx", r, "load/num_objects", i64::from(num_objects));
    Some(MultiPackIndex {
        source,
        data,
        revindex_map: RefCell::default(),
        revindex_loaded: Cell::new(false),
        version,
        hash_len: algo.rawsz(),
        num_chunks,
        num_packs,
        num_objects,
        preferred_pack_idx: Cell::new(None),
        has_chain: false,
        chunk_bitmapped_packs,
        chunk_oid_fanout,
        chunk_oid_lookup,
        chunk_object_offsets,
        chunk_large_offsets,
        chunk_revindex,
        base_midx: None,
        num_objects_in_base: 0,
        num_packs_in_base: 0,
        packs: RefCell::new(vec![MidxPack::NotLoaded; pack_names.len()]),
        pack_names,
        pack_names_sorted: OnceCell::new(),
    })
}

/// `open_multi_pack_index_chain()`: the descriptor and the size, or errno.
fn open_multi_pack_index_chain(algo: HashAlgo, chain_file: &[u8]) -> Option<(i32, i64)> {
    let fd = git_open(chain_file);
    if fd < 0 {
        return None;
    }
    let Some(st) = fstat(fd) else {
        close(fd);
        return None;
    };
    if st.st_size < algo.hexsz() as i64 {
        close(fd);
        if st.st_size == 0 {
            // treat empty files the same as missing
            set_errno(libc::ENOENT);
        } else {
            warning!("multi-pack-index chain file too small");
            set_errno(libc::EINVAL);
        }
        return None;
    }
    Some((fd, st.st_size))
}

fn add_midx_to_chain(midx: &mut MultiPackIndex, midx_chain: Option<&Rc<MultiPackIndex>>) -> bool {
    if let Some(chain) = midx_chain {
        let Some(num_packs) = chain.num_packs.checked_add(chain.num_packs_in_base) else {
            warning!("pack count in base MIDX too high: {}", chain.num_packs_in_base);
            return false;
        };
        let Some(num_objects) = chain.num_objects.checked_add(chain.num_objects_in_base) else {
            warning!("object count in base MIDX too high: {}", chain.num_objects_in_base);
            return false;
        };
        midx.num_packs_in_base = num_packs;
        midx.num_objects_in_base = num_objects;
    }
    midx.base_midx = midx_chain.cloned();
    midx.has_chain = true;
    true
}

fn load_midx_chain_fd_st(source: &'static OdbSourcePacked, fd: i32, size: i64) -> Option<Rc<MultiPackIndex>> {
    let algo = source.base().odb.repo.hash_algo();
    let mut midx_chain = None;
    let mut fp = Stream::from_fd(fd);
    let count = size / (algo.hexsz() as i64 + 1);
    let mut line = Vec::new();
    for _ in 0..count {
        if !crate::strbuf::getdelim(&mut line, &mut fp, b'\n') {
            break;
        }
        let Some(layer) = get_oid_hex(&line, algo) else {
            warning!("invalid multi-pack-index chain: line '{}' not a hash", b(&line));
            break;
        };
        let m = load_multi_pack_index_one(source, &get_split_midx_filename_ext(source, &layer, MIDX_EXT_MIDX));
        let Some(m) = m.and_then(|mut m| add_midx_to_chain(&mut m, midx_chain.as_ref()).then_some(m)) else {
            warning!("unable to find all multi-pack index files");
            break;
        };
        midx_chain = Some(Rc::new(m));
    }
    fp.close();
    midx_chain
}

/// `load_multi_pack_index()`: reads the index from disk, without making the
/// source use it.
pub fn load_multi_pack_index(source: &'static OdbSourcePacked) -> Option<Rc<MultiPackIndex>> {
    if let Some(m) = load_multi_pack_index_one(source, &get_midx_filename(source)) {
        return Some(Rc::new(m));
    }
    let algo = source.base().odb.repo.hash_algo();
    let (fd, size) = open_multi_pack_index_chain(algo, &get_midx_chain_filename(source))?;
    load_midx_chain_fd_st(source, fd, size)
}

/// Matches "foo.idx" against either "foo.pack" _or_ "foo.idx".
pub(crate) fn cmp_idx_or_pack_name(idx_or_pack_name: &[u8], idx_name: &[u8]) -> Ordering {
    // Skip past any initial matching prefix.
    let common = idx_or_pack_name.iter().zip(idx_name).take_while(|(a, b)| a == b).count();
    let (idx_or_pack_name, idx_name) = (&idx_or_pack_name[common..], &idx_name[common..]);

    // If we didn't match completely, we may have matched "pack-1234." and
    // be left with "idx" and "pack" respectively, which is also OK. We do
    // not have to check for "idx" and "idx", because that would have been
    // a complete match.
    //
    // Technically this matches "fooidx" and "foopack", but we'd never have
    // such names in the first place.
    if idx_name == b"idx" && idx_or_pack_name == b"pack" {
        return Ordering::Equal;
    }

    // This not only checks for a complete match, but also orders based on
    // the first non-identical character, which means our ordering will
    // match a raw strcmp(). That makes it OK to use this to binary search
    // a naively-sorted list.
    idx_or_pack_name.cmp(idx_name)
}

impl MultiPackIndex {
    pub(crate) fn repo(&self) -> &'static Repository {
        self.source.base().odb.repo
    }

    pub(crate) fn data(&self) -> &[u8] {
        &self.data
    }

    /// `midx_get_checksum_hash()`, which names the layer.
    pub fn checksum(&self) -> ObjectId {
        ObjectId::from_raw(&self.data[self.data.len() - self.hash_len..], self.repo().hash_algo())
    }

    /// The path of a file that belongs to this layer.
    pub(crate) fn sibling_path(&self, ext: &str) -> Vec<u8> {
        if self.has_chain {
            get_split_midx_filename_ext(self.source, &self.checksum(), ext)
        } else {
            get_midx_filename_ext(self.source, &self.checksum(), ext)
        }
    }

    /// The number of packs up to this layer.
    pub fn total_packs(&self) -> u32 {
        self.num_packs.wrapping_add(self.num_packs_in_base)
    }

    /// The number of objects up to this layer.
    pub fn total_objects(&self) -> u32 {
        self.num_objects.wrapping_add(self.num_objects_in_base)
    }

    /// This layer and those below.
    pub fn layers(&self) -> impl Iterator<Item = &MultiPackIndex> {
        std::iter::successors(Some(self), |m| m.base_midx.as_deref())
    }

    /// The name of a pack of this layer, ending in ".idx".
    pub fn pack_name(&self, local_pack_int_id: u32) -> &[u8] {
        &self.data[self.pack_names[local_pack_int_id as usize].clone()]
    }

    /// `close_midx()`: the packs are no longer covered by a multi-pack index. The
    /// mapping is released with the last reference.
    pub fn close(&self) {
        for m in self.layers() {
            for pack in m.packs.borrow_mut().iter_mut() {
                if let MidxPack::Loaded(p) = std::mem::replace(pack, MidxPack::NotLoaded) {
                    p.multi_pack_index.set(false);
                }
            }
        }
    }

    /// `midx_for_object()`: the layer and the position in it.
    fn midx_for_object(&self, pos: u32) -> (&MultiPackIndex, u32) {
        let Some(m) = self.layers().find(|m| pos >= m.num_objects_in_base) else {
            BUG!("NULL multi-pack-index for object position: {}", pos);
        };
        let Some(local) = position_in_layer(pos, m.total_objects(), m.num_objects_in_base) else {
            die!("invalid MIDX object position, MIDX is likely corrupt");
        };
        (m, local)
    }

    /// `midx_for_pack()`
    pub(crate) fn midx_for_pack(&self, pack_int_id: u32) -> (&MultiPackIndex, u32) {
        let Some(m) = self.layers().find(|m| pack_int_id >= m.num_packs_in_base) else {
            BUG!("NULL multi-pack-index for pack ID: {}", pack_int_id);
        };
        let Some(local) = position_in_layer(pack_int_id, m.total_packs(), m.num_packs_in_base) else {
            die!("bad pack-int-id: {} ({} total packs)", pack_int_id, m.total_packs());
        };
        (m, local)
    }

    /// `prepare_midx_pack()`: false if the pack does not exist.
    pub fn prepare_midx_pack(&self, pack_int_id: u32) -> bool {
        let (m, local) = self.midx_for_pack(pack_int_id);
        match m.packs.borrow()[local as usize] {
            MidxPack::Error => return false,
            MidxPack::Loaded(_) => return true,
            MidxPack::NotLoaded => {}
        }
        let packed = m.source;
        let idx_name = xstrfmt!("{}/pack/{}", b(packed.base().path()), b(m.pack_name(local)));
        let p = packed.load_pack(&idx_name, packed.local);
        m.packs.borrow_mut()[local as usize] = match p {
            Some(p) => {
                p.multi_pack_index.set(true);
                MidxPack::Loaded(p)
            }
            None => MidxPack::Error,
        };
        p.is_some()
    }

    /// `nth_midxed_pack()`: `None` unless it has been prepared.
    pub fn nth_midxed_pack(&self, pack_int_id: u32) -> Option<&'static PackedGit> {
        let (m, local) = self.midx_for_pack(pack_int_id);
        match m.packs.borrow()[local as usize] {
            MidxPack::Loaded(p) => Some(p),
            _ => None,
        }
    }

    /// `nth_bitmapped_pack()`
    pub fn nth_bitmapped_pack(self: &Rc<Self>, pack_int_id: u32) -> Option<BitmappedPack> {
        let mut m = self;
        while pack_int_id < m.num_packs_in_base {
            m = m.base_midx.as_ref().unwrap_or_else(|| BUG!("NULL multi-pack-index for pack ID: {}", pack_int_id));
        }
        let local = m.midx_for_pack(pack_int_id).1;
        let Some(chunk) = &m.chunk_bitmapped_packs else {
            error!("MIDX does not contain the BTMP chunk");
            return None;
        };
        if !m.prepare_midx_pack(pack_int_id) {
            error!("could not load bitmapped pack {}", pack_int_id);
            return None;
        }
        let at = MIDX_CHUNK_BITMAPPED_PACKS_WIDTH * local as usize;
        // C does not check the size.
        let Some(entry) = m.data[chunk.clone()].get(at..at + MIDX_CHUNK_BITMAPPED_PACKS_WIDTH) else {
            error!("MIDX BTMP chunk is too short");
            return None;
        };
        Some(BitmappedPack {
            p: m.nth_midxed_pack(pack_int_id)?,
            bitmap_pos: get_be32(entry, 0),
            bitmap_nr: get_be32(entry, 4),
            from_midx: Some(Rc::clone(m)),
            pack_int_id,
        })
    }

    /// The positions of the objects of this layer whose name starts with a byte.
    pub(crate) fn fanout_range(&self, first: u8) -> Range<u32> {
        let first = usize::from(first);
        let fanout = &self.data[self.chunk_oid_fanout.clone()];
        let start = if first > 0 { get_be32(fanout, 4 * (first - 1)) } else { 0 };
        self.num_objects_in_base + start..self.num_objects_in_base + get_be32(fanout, 4 * first)
    }

    /// `bsearch_one_midx()`: the position of an object in this layer. `Err` is
    /// where it would be.
    pub fn bsearch_one(&self, oid: &ObjectId) -> Result<u32, u32> {
        let (fanout, table) = (&self.data[self.chunk_oid_fanout.clone()], &self.data[self.chunk_oid_lookup.clone()]);
        bsearch_hash(oid.raw(), self.repo().hash_algo(), fanout, table, self.hash_len)
            .map(|pos| pos + self.num_objects_in_base)
            .map_err(|pos| pos + self.num_objects_in_base)
    }

    /// `bsearch_midx()`: searches all layers.
    pub fn bsearch(&self, oid: &ObjectId) -> Option<u32> {
        self.layers().find_map(|m| m.bsearch_one(oid).ok())
    }

    /// `midx_has_oid()`
    pub fn has_oid(&self, oid: &ObjectId) -> bool {
        self.bsearch(oid).is_some()
    }

    /// `nth_midxed_object_oid()`
    pub fn nth_midxed_object_oid(&self, n: u32) -> Option<ObjectId> {
        if n >= self.total_objects() {
            return None;
        }
        let (m, n) = self.midx_for_object(n);
        let table = &m.data[m.chunk_oid_lookup.clone()];
        Some(ObjectId::from_raw(&table[m.hash_len * n as usize..], self.repo().hash_algo()))
    }

    /// `nth_midxed_offset()`
    pub fn nth_midxed_offset(&self, pos: u32) -> i64 {
        let (m, pos) = self.midx_for_object(pos);
        let offsets = &m.data[m.chunk_object_offsets.clone()];
        object_offset(offsets, m.chunk_large_offsets.as_ref().map(|chunk| &m.data[chunk.clone()]), pos)
    }

    /// `nth_midxed_pack_int_id()`
    pub fn nth_midxed_pack_int_id(&self, pos: u32) -> u32 {
        let (m, pos) = self.midx_for_object(pos);
        let offsets = &m.data[m.chunk_object_offsets.clone()];
        m.num_packs_in_base + object_pack(offsets, pos, m.num_packs)
    }

    /// `midx_fill_entry()`: `bad_pack` is set, if it is not yet, when the object is
    /// known to be corrupt.
    pub fn fill_entry(&self, oid: &ObjectId, bad_pack: Option<&mut Option<&'static PackedGit>>) -> MidxFill {
        let Some(pos) = self.bsearch(oid) else { return MidxFill::Miss };
        let pack_int_id = self.nth_midxed_pack_int_id(pos);
        if !self.prepare_midx_pack(pack_int_id) {
            return MidxFill::OwnerUnavailable;
        }
        // We are about to tell the caller where they can locate the
        // requested object.  We better make sure the packfile is
        // still here and can be accessed before supplying that
        // answer, as it may have been deleted since the MIDX was
        // loaded!
        let Some(p) = self.nth_midxed_pack(pack_int_id).filter(|p| p.is_valid()) else {
            return MidxFill::OwnerUnavailable;
        };
        if p.is_bad_object(oid) {
            if let Some(bad_pack) = bad_pack {
                bad_pack.get_or_insert(p);
            }
            return MidxFill::Miss;
        }
        MidxFill::Hit(PackEntry { offset: self.nth_midxed_offset(pos), p })
    }

    /// `midx_layer_contains_pack()`
    pub fn layer_contains_pack(&self, idx_or_pack_name: &[u8]) -> bool {
        let sorted = (self.version == MIDX_VERSION_V2).then(|| {
            self.pack_names_sorted.get_or_init(|| {
                let mut ids: Vec<u32> = (0..self.num_packs).collect();
                ids.sort_by_key(|&i| self.pack_name(i));
                ids
            })
        });
        let (mut first, mut last) = (0, self.num_packs);
        while first < last {
            let mid = first + (last - first) / 2;
            let current = self.pack_name(sorted.map_or(mid, |ids| ids[mid as usize]));
            match cmp_idx_or_pack_name(idx_or_pack_name, current) {
                Ordering::Equal => return true,
                Ordering::Greater => first = mid + 1,
                Ordering::Less => last = mid,
            }
        }
        false
    }

    /// `midx_contains_pack()`
    pub fn contains_pack(&self, idx_or_pack_name: &[u8]) -> bool {
        self.layers().any(|m| m.layer_contains_pack(idx_or_pack_name))
    }

    /// `midx_preferred_pack()`: `None` if there is no reverse index.
    pub fn midx_preferred_pack(&self) -> Option<u32> {
        if self.preferred_pack_idx.get().is_none() {
            let preferred = self
                .load_midx_revindex()
                .then(|| self.nth_midxed_pack_int_id(self.pack_pos_to_midx(self.num_objects_in_base)));
            self.preferred_pack_idx.set(Some(preferred));
        }
        self.preferred_pack_idx.get().flatten()
    }

    /// `midx_checksum_valid()`
    pub fn checksum_valid(&self) -> bool {
        hashfile_checksum_valid(self.repo().hash_algo(), &self.data)
    }
}

/// `clear_midx_file_ext()`
fn clear_midx_file_ext(full_path: &[u8], file_name: &[u8], ext: &str, keep: &[Vec<u8>]) {
    if !file_name.starts_with(b"multi-pack-index-") || !file_name.ends_with(ext.as_bytes()) {
        return;
    }
    if keep.iter().any(|name| name == file_name) {
        return;
    }
    if unlink(full_path) != 0 {
        die_errno!("failed to remove {}", b(full_path));
    }
}

/// `clear_midx_files_ext()`
pub(crate) fn clear_midx_files_ext(source: &OdbSourcePacked, ext: &str, keep_hash: Option<&ObjectId>) {
    let keep: Vec<_> = keep_hash.iter().map(|hash| xstrfmt!("multi-pack-index-{}.{}", hash, ext)).collect();
    for_each_file_in_pack_dir(source.base().path(), &mut |path, name| clear_midx_file_ext(path, name, ext, &keep));
}

/// `clear_incremental_midx_files_ext()`
pub(crate) fn clear_incremental_midx_files_ext(source: &OdbSourcePacked, ext: &str, keep_hashes: &[Vec<u8>]) {
    let keep: Vec<_> = keep_hashes.iter().map(|hash| xstrfmt!("multi-pack-index-{}.{}", b(hash), ext)).collect();
    for_each_file_in_pack_subdir(source.base().path(), Some("multi-pack-index.d"), &mut |path, name| {
        clear_midx_file_ext(path, name, ext, &keep);
    });
}

fn close_all_midx(r: &Repository) -> &'static OdbSourcePacked {
    let files = r.objects().source().files();
    for dir in files.dirs() {
        dir.packed.close_midx();
    }
    files.primary().packed
}

/// `clear_midx_file()`: removes the index of the primary object directory, but
/// not a chain.
pub fn clear_midx_file(r: &Repository) {
    let packed = close_all_midx(r);
    let midx = get_midx_filename(packed);
    if remove_path(&midx) != 0 {
        die!("failed to clear multi-pack-index at {}", b(&midx));
    }
    clear_midx_files_ext(packed, MIDX_EXT_BITMAP, None);
    clear_midx_files_ext(packed, MIDX_EXT_REV, None);
}

/// `clear_incremental_midx_files()`: removes the layers that are not in
/// `keep_hashes`; with `None`, removes the chain.
pub fn clear_incremental_midx_files(r: &Repository, keep_hashes: Option<&[Vec<u8>]>) {
    let packed = close_all_midx(r);
    let chain = get_midx_chain_filename(packed);
    if keep_hashes.is_none() && remove_path(&chain) != 0 {
        die!("failed to clear multi-pack-index chain at {}", b(&chain));
    }
    for ext in [MIDX_EXT_BITMAP, MIDX_EXT_REV, MIDX_EXT_MIDX] {
        clear_incremental_midx_files_ext(packed, ext, keep_hashes.unwrap_or_default());
    }
}

/// Limit calls to `display()` for performance reasons.
/// The interval here was arbitrarily chosen.
const SPARSE_PROGRESS_INTERVAL: u32 = 1 << 12;

fn midx_display_sparse_progress(progress: &mut Option<Progress>, n: u32) {
    if n & (SPARSE_PROGRESS_INTERVAL - 1) == 0
        && let Some(progress) = progress
    {
        progress.display(u64::from(n));
    }
}

fn stop_progress(progress: &mut Option<Progress>) {
    if let Some(progress) = progress.take() {
        progress.stop();
    }
}

/// `verify_midx_file()`: whether the index is valid, or missing.
pub fn verify_midx_file(source: &'static OdbSourcePacked, flags: u32) -> bool {
    let r = source.base().odb.repo;
    let Some(m) = load_multi_pack_index(source) else {
        if stat(&get_midx_filename(source)).is_some() {
            error!("multi-pack-index file exists, but failed to parse");
            return false;
        }
        return true;
    };
    let valid = Cell::new(true);
    macro_rules! midx_report {
        ($($a:tt)*) => {{
            valid.set(false);
            eprintf!("{}\n", tr!($($a)*));
        }};
    }
    let show = flags & MIDX_PROGRESS != 0;

    if !m.checksum_valid() {
        midx_report!("incorrect checksum");
    }

    let mut progress =
        show.then(|| start_delayed_progress(r, tr!("Looking for referenced packfiles"), u64::from(m.total_packs())));
    for i in 0..m.total_packs() {
        if !m.prepare_midx_pack(i) {
            midx_report!("failed to load pack in position {}", i);
        }
        if let Some(progress) = &mut progress {
            progress.display(u64::from(i) + 1);
        }
    }
    stop_progress(&mut progress);

    if m.num_objects == 0 {
        midx_report!("the midx contains no oid");
        // Remaining tests assume that we have objects, so we can
        // return here.
        m.close();
        return false;
    }

    progress = show.then(|| {
        start_sparse_progress(r, tr!("Verifying OID order in multi-pack-index"), u64::from(m.num_objects) - 1)
    });
    // As in C, this looks at the last layer once per layer.
    for _ in m.layers() {
        for i in 0..m.num_objects - 1 {
            let oids = [i, i + 1].map(|i| m.nth_midxed_object_oid(m.num_objects_in_base + i));
            if let [Some(oid1), Some(oid2)] = oids
                && oid1 >= oid2
            {
                midx_report!("oid lookup out of order: oid[{}] = {} >= {} = oid[{}]", i, oid1, oid2, i + 1);
            }
            midx_display_sparse_progress(&mut progress, i + 1);
        }
    }
    stop_progress(&mut progress);

    // Create an array mapping each object to its packfile id.  Sort it
    // to group the objects by packfile.  Use this permutation to visit
    // each of the objects and only require 1 packfile to be open at a
    // time.
    let mut pairs: Vec<(u32, u32)> = (0..m.total_objects()).map(|i| (i, m.nth_midxed_pack_int_id(i))).collect();
    progress = show.then(|| start_sparse_progress(r, tr!("Sorting objects by packfile"), u64::from(m.num_objects)));
    midx_display_sparse_progress(&mut progress, 0);
    qsort_by_key(&mut pairs[..m.num_objects as usize], |&(_, pack_int_id)| std::cmp::Reverse(pack_int_id));
    stop_progress(&mut progress);

    progress = show.then(|| start_sparse_progress(r, tr!("Verifying object offsets"), u64::from(m.num_objects)));
    for (i, &(pos, pack_int_id)) in pairs.iter().enumerate() {
        if i > 0
            && pairs[i - 1].1 != pack_int_id
            && let Some(p) = m.nth_midxed_pack(pairs[i - 1].1)
        {
            p.close_pack_fd();
            p.close_pack_index();
        }
        let Some(oid) = m.nth_midxed_object_oid(pos) else { continue };
        let MidxFill::Hit(e) = m.fill_entry(&oid, None) else {
            midx_report!("failed to load pack entry for oid[{}] = {}", pos, oid);
            continue;
        };
        if !e.p.open_pack_index() {
            midx_report!("failed to load pack-index for packfile {}", b(&e.p.pack_name));
            break;
        }
        let (m_offset, p_offset) = (e.offset, e.p.find_pack_entry_one(&oid).unwrap_or(0));
        if m_offset != p_offset {
            midx_report!("incorrect object offset for oid[{}] = {}: {:x} != {:x}", pos, oid, m_offset, p_offset);
        }
        midx_display_sparse_progress(&mut progress, i as u32 + 1);
    }
    stop_progress(&mut progress);
    m.close();
    valid.get()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_names_match_both_extensions() {
        assert_eq!(cmp_idx_or_pack_name(b"pack-1.pack", b"pack-1.idx"), Ordering::Equal);
        assert_eq!(cmp_idx_or_pack_name(b"pack-1.idx", b"pack-1.idx"), Ordering::Equal);
        assert_eq!(cmp_idx_or_pack_name(b"pack-1.pack", b"pack-2.idx"), Ordering::Less);
        assert_eq!(cmp_idx_or_pack_name(b"pack-3.idx", b"pack-2.idx"), Ordering::Greater);
        assert_eq!(cmp_idx_or_pack_name(b"pack-1", b"pack-1.idx"), Ordering::Less);
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;
    use crate::proofs::{may_die, reporting};

    const SIZE: usize = 68;
    const RAW: usize = 20;

    /// What I03 shows for `read_table_of_contents()`: the chunks are in front of the hash of the file. Each is asked for once. Names of
    /// at most 5 bytes in all.
    fn any_chunk(_: &ChunkFile, id: u32) -> Option<Range<usize>> {
        let (start, end): (usize, usize) = (kani::any(), kani::any());
        kani::assume(start <= end && end <= SIZE - RAW);
        kani::assume(id != MIDX_CHUNKID_PACKNAMES || end - start <= 5);
        kani::any::<bool>().then_some(start..end)
    }

    fn any_contents(_: &[u8], _: HashAlgo, _: usize, _: usize, _: u64) -> Option<ChunkFile> {
        kani::any::<bool>().then(ChunkFile::default)
    }

    /// Any number of objects, for chunks of any size: more than what `i03_midx_fanout` shows.
    fn any_fanout(_: &[u8]) -> Option<u32> {
        kani::any()
    }

    fn any_env(_: &str, _: bool) -> bool {
        kani::any()
    }

    fn layout(version: u8) {
        let mut data: [u8; SIZE] = kani::any();
        data[MIDX_BYTE_FILE_VERSION] = version;
        let got = read_layout(&data, HashAlgo::Sha1);
        if let Some(m) = &got {
            assert!(m.pack_names.len() == m.num_packs as usize, "a name for each pack");
            let i: usize = kani::any();
            assert!(i >= m.pack_names.len() || data[m.pack_names[i].clone()].iter().all(|&c| c != 0), "a name");
            let pos: u32 = kani::any();
            if pos < m.num_objects {
                let names = &data[m.chunk_oid_lookup.clone()];
                assert!((pos as usize + 1) * RAW <= names.len(), "the name of the object");
                let offsets = &data[m.chunk_object_offsets.clone()];
                if kani::any() {
                    assert!(object_pack(offsets, pos, m.num_packs) < m.num_packs, "one of the packs");
                    kani::cover!(pos == 1 && m.num_packs == 2, "an object");
                } else {
                    object_offset(offsets, m.chunk_large_offsets.as_ref().map(|chunk| &data[chunk.clone()]), pos);
                    kani::cover!(
                        get_be32(offsets, pos as usize * MIDX_CHUNK_OFFSET_WIDTH) >= m.num_packs,
                        "offset despite bad pack"
                    );
                }
            }
        }
        kani::cover!(got.is_none(), "refused");
    }

    #[kani::proof]
    fn i03_midx_position_in_layer() {
        let (pos, num, base): (u32, u32, u32) = (kani::any(), kani::any(), kani::any());
        // The search for the layer ends at the first one with this, and the lowest has no base.
        kani::assume(pos >= base);
        let got = position_in_layer(pos, num.wrapping_add(base), base);
        assert!(got.is_none_or(|at| at < num && base + at == pos), "one of the layer");
        kani::cover!(got.is_some_and(|at| at > 0), "a position");
        kani::cover!(got.is_none(), "refused");
        kani::cover!(true, "the end is reached");
    }

    may_die! {
        #[kani::unwind(8)]
        #[kani::stub(crate::chunk_format::ChunkFile::chunk, any_chunk)]
        #[kani::stub(crate::chunk_format::ChunkFile::read_table_of_contents, any_contents)]
        #[kani::stub(midx_read_oid_fanout, any_fanout)]
        #[kani::stub(crate::parse::git_env_bool, any_env)]
        fn i03_midx_version_1() {
            layout(MIDX_VERSION_V1);
            kani::cover!(true, "the end is reached");
        }

        #[kani::unwind(8)]
        #[kani::stub(crate::chunk_format::ChunkFile::chunk, any_chunk)]
        #[kani::stub(crate::chunk_format::ChunkFile::read_table_of_contents, any_contents)]
        #[kani::stub(midx_read_oid_fanout, any_fanout)]
        #[kani::stub(crate::parse::git_env_bool, any_env)]
        fn i03_midx_version_2() {
            layout(MIDX_VERSION_V2);
            kani::cover!(true, "the end is reached");
        }
    }

    /// What I02 shows for `objects_of_fanout()`.
    fn any_values(_: &[u8]) -> Result<u32, usize> {
        kani::any::<Option<u32>>().ok_or(kani::any_where(|&i| 0 < i && i < 256))
    }

    reporting! {
        #[kani::unwind(5)]
        #[kani::stub(crate::hash_lookup::objects_of_fanout, any_values)]
        fn i03_midx_fanout() {
            let bytes: [u8; 1028] = kani::any();
            let len: usize = kani::any_where(|&len| len <= 1028);
            let got = midx_read_oid_fanout(&bytes[..len]);
            assert!(got.is_none() || len == 1024, "the size");
            kani::cover!(!(got.is_none()), "accepted");
            kani::cover!(got.is_none() && len == 1024, "refused");
            kani::cover!(true, "the end is reached");
        }
    }
}
