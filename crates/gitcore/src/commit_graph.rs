//! The commit-graph file, which has the parents, dates and generation numbers of
//! commits. Ported from commit-graph.c.

use crate::abspath::absolute_path;
use crate::alloc::{CommitRef, TreeRef};
use crate::bloom::{
    BLOOM_COMPUTED, BLOOM_NOT_COMPUTED, BLOOM_TRUNC_EMPTY, BLOOM_TRUNC_LARGE, BLOOM_UPGRADED,
    BLOOMDATA_CHUNK_HEADER_SIZE, BloomFilterSettings, DEFAULT_BLOOM_MAX_CHANGES, deinit_bloom_filters,
    get_bloom_filter, get_or_compute_bloom_filter, init_bloom_filters,
};
use crate::bswap::{get_be32, get_be64};
use crate::chunk_format::{CHUNK_TOC_ENTRY_SIZE, ChunkFile, ChunkWriter, oid_version};
use crate::commit::{
    COMMIT_NOT_FROM_GRAPH, GENERATION_NUMBER_INFINITY, GENERATION_NUMBER_V1_MAX, GENERATION_NUMBER_V2_OFFSET_MAX,
    GENERATION_NUMBER_ZERO, list_count, list_free, list_insert_at, list_iter, lookup_commit,
    lookup_commit_reference_gently, prepare_commit_graft,
};
use crate::commit_slab::CommitSlab;
use crate::csum_file::{CSUM_FSYNC, CSUM_HASH_IN_STREAM, Hashfile, hashfile_checksum_valid};
use crate::dir::read_dir;
use crate::environment::FSYNC_COMPONENT_COMMIT_GRAPH;
use crate::hash::{HashAlgo, ObjectId};
use crate::hash_lookup::{bsearch_hash, objects_of_fanout, oid_pos};
use crate::hex::get_oid_hex;
use crate::json_writer::JsonWriter;
use crate::lockfile::{LOCK_DIE_ON_ERROR, LockFile};
use crate::mmap::Mmap;
use crate::object::ObjectType;
use crate::object_file::git_open;
use crate::odb::source::OdbSource;
use crate::odb::{
    ForEachObjectOptions, ODB_COUNT_OBJECTS_APPROXIMATE, ODB_FOR_EACH_OBJECT_PACK_ORDER, ObjectInfo, Odb, WANT_TYPE,
};
use crate::oid_array::OidArray;
use crate::oidset::OidSet;
use crate::packfile::PackedGit;
use crate::parse::{git_env_bool, git_env_ulong};
use crate::path::{adjust_shared_perm, safe_create_leading_directories};
use crate::progress::{Progress, start_delayed_progress, start_progress};
use crate::qsort::qsort_by_key;
use crate::refs::get_main_ref_store;
use crate::replace_object::{prepare_replace_object, replace_refs_enabled};
use crate::repository::Repository;
use crate::shallow::is_repository_shallow;
use crate::strbuf::until_nul;
use crate::string_list::StringList;
use crate::tempfile::mks_tempfile_sm;
use crate::trace2;
use crate::tree::lookup_tree;
use crate::usage::{b, set_errno};
use crate::wrapper::{Stat, close, cstr, fstat, read_in_full, rename, stat, unlink};
use std::cell::{Cell, RefCell};
use std::fmt;
use std::ops::Range;
use std::rc::Rc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::{SystemTime, UNIX_EPOCH};

pub const GIT_TEST_COMMIT_GRAPH: &str = "GIT_TEST_COMMIT_GRAPH";
pub const GIT_TEST_COMMIT_GRAPH_DIE_ON_PARSE: &str = "GIT_TEST_COMMIT_GRAPH_DIE_ON_PARSE";
pub const GIT_TEST_COMMIT_GRAPH_CHANGED_PATHS: &str = "GIT_TEST_COMMIT_GRAPH_CHANGED_PATHS";
/// This environment variable controls whether commits looked up via the
/// commit graph will be double checked to exist in the object database.
pub const GIT_COMMIT_GRAPH_PARANOIA: &str = "GIT_COMMIT_GRAPH_PARANOIA";

/// This method is only used to enhance coverage of the commit-graph
/// feature in the test suite with the `GIT_TEST_COMMIT_GRAPH` and
/// `GIT_TEST_COMMIT_GRAPH_CHANGED_PATHS` environment variables. Do not
/// call this method outside of a builtin, and only if you know what
/// you are doing!
pub fn git_test_write_commit_graph_or_die(repo: &'static Repository) {
    if !git_env_bool(GIT_TEST_COMMIT_GRAPH, false) {
        return;
    }
    let mut opts = CommitGraphWriteOptions { flags: COMMIT_GRAPH_WRITE_REACHABLE, ..Default::default() };
    if git_env_bool(GIT_TEST_COMMIT_GRAPH_CHANGED_PATHS, false) {
        opts.flags |= COMMIT_GRAPH_WRITE_BLOOM_FILTERS;
    }
    if commit_graph_write(repo, repo.objects().source().files().primary().abspath(), &opts) != 0 {
        die!("failed to write commit-graph under GIT_TEST_COMMIT_GRAPH");
    }
}

const GRAPH_SIGNATURE: u32 = u32::from_be_bytes(*b"CGPH");
const GRAPH_CHUNKID_OIDFANOUT: u32 = u32::from_be_bytes(*b"OIDF");
const GRAPH_CHUNKID_OIDLOOKUP: u32 = u32::from_be_bytes(*b"OIDL");
const GRAPH_CHUNKID_DATA: u32 = u32::from_be_bytes(*b"CDAT");
const GRAPH_CHUNKID_GENERATION_DATA: u32 = u32::from_be_bytes(*b"GDA2");
const GRAPH_CHUNKID_GENERATION_DATA_OVERFLOW: u32 = u32::from_be_bytes(*b"GDO2");
const GRAPH_CHUNKID_EXTRAEDGES: u32 = u32::from_be_bytes(*b"EDGE");
const GRAPH_CHUNKID_BLOOMINDEXES: u32 = u32::from_be_bytes(*b"BIDX");
const GRAPH_CHUNKID_BLOOMDATA: u32 = u32::from_be_bytes(*b"BDAT");
const GRAPH_CHUNKID_BASE: u32 = u32::from_be_bytes(*b"BASE");

const GRAPH_VERSION: u8 = 1;

const GRAPH_EXTRA_EDGES_NEEDED: u32 = 0x8000_0000;
const GRAPH_EDGE_LAST_MASK: u32 = 0x7fff_ffff;
const GRAPH_PARENT_NONE: u32 = 0x7000_0000;
const GRAPH_LAST_EDGE: u32 = 0x8000_0000;

const GRAPH_HEADER_SIZE: usize = 8;
const GRAPH_FANOUT_SIZE: usize = 4 * 256;

const CORRECTED_COMMIT_DATE_OFFSET_OVERFLOW: u32 = 1 << 31;

// Remember to update object flag allocation in object.rs
const REACHABLE: u32 = 1 << 15;

/// `struct commit_graph_data`
#[derive(Clone, Copy)]
struct CommitGraphData {
    graph_pos: u32,
    generation: u64,
}

impl Default for CommitGraphData {
    fn default() -> Self {
        // We avoid initializing generation with checking if graph position
        // is not COMMIT_NOT_FROM_GRAPH.
        CommitGraphData { graph_pos: COMMIT_NOT_FROM_GRAPH, generation: 0 }
    }
}

thread_local! {
    static COMMIT_GRAPH_DATA: RefCell<CommitSlab<CommitGraphData>> = const { RefCell::new(CommitSlab::new()) };
    /// Only used while writing.
    static TOPO_LEVELS: RefCell<CommitSlab<u32>> = const { RefCell::new(CommitSlab::new()) };
}

fn graph_data_width(algo: HashAlgo) -> usize {
    algo.rawsz() + 16
}

fn graph_min_size(algo: HashAlgo) -> usize {
    GRAPH_HEADER_SIZE + 4 * CHUNK_TOC_ENTRY_SIZE + GRAPH_FANOUT_SIZE + algo.rawsz()
}

fn get_configured_generation_version(r: &'static Repository) -> i32 {
    r.config_get_int("commitgraph.generationversion").unwrap_or(2)
}

fn peek(c: CommitRef) -> Option<CommitGraphData> {
    COMMIT_GRAPH_DATA.with_borrow(|slab| slab.peek(c).copied())
}

/// Commits should be parsed before accessing generation, graph positions.
pub fn commit_graph_position(c: CommitRef) -> u32 {
    peek(c).map_or(COMMIT_NOT_FROM_GRAPH, |data| data.graph_pos)
}

pub fn commit_graph_generation(c: CommitRef) -> u64 {
    peek(c).map(|data| data.generation).filter(|&g| g != 0).unwrap_or(GENERATION_NUMBER_INFINITY)
}

fn commit_graph_generation_from_graph(c: CommitRef) -> u64 {
    peek(c).filter(|data| data.graph_pos != COMMIT_NOT_FROM_GRAPH).map_or(GENERATION_NUMBER_INFINITY, |d| d.generation)
}

/// `commit_graph_data_at(c)->generation`
fn generation(c: CommitRef) -> u64 {
    peek(c).map_or(0, |data| data.generation)
}

fn set_generation(c: CommitRef, generation: u64) {
    COMMIT_GRAPH_DATA.with_borrow_mut(|slab| slab.at(c).generation = generation);
}

fn topo_level(c: CommitRef) -> u64 {
    TOPO_LEVELS.with_borrow(|slab| slab.peek(c).copied().unwrap_or(0).into())
}

fn set_topo_level(c: CommitRef, level: u64) {
    TOPO_LEVELS.with_borrow_mut(|slab| *slab.at(c) = level as u32);
}

pub fn get_commit_graph_filename(dir: &[u8]) -> Vec<u8> {
    [dir, b"/info/commit-graph"].concat()
}

fn get_split_graph_filename(dir: &[u8], oid_hex: &[u8]) -> Vec<u8> {
    [dir, b"/info/commit-graphs/graph-", oid_hex, b".graph"].concat()
}

pub fn get_commit_graph_chain_filename(dir: &[u8]) -> Vec<u8> {
    [dir, b"/info/commit-graphs/commit-graph-chain"].concat()
}

/// `chunk_bloom_indexes`, `chunk_bloom_data` and `bloom_filter_settings`, which
/// only exist together.
pub struct BloomChunks {
    pub indexes: Range<usize>,
    pub data: Range<usize>,
    pub settings: BloomFilterSettings,
}

/// `struct commit_graph`; the chunks are ranges of the file.
pub struct CommitGraph {
    map: Mmap,
    repo: &'static Repository,
    hash_algo: HashAlgo,
    pub num_chunks: u8,
    pub num_commits: u32,
    pub oid: ObjectId,
    pub dir: Vec<u8>,
    pub filename: Vec<u8>,
    pub num_commits_in_base: u32,
    pub read_generation_data: Cell<bool>,
    pub base_graph: Option<Rc<CommitGraph>>,
    pub chunk_oid_fanout: Range<usize>,
    pub chunk_oid_lookup: Range<usize>,
    pub chunk_commit_data: Range<usize>,
    pub chunk_generation_data: Option<Range<usize>>,
    pub chunk_generation_data_overflow: Option<Range<usize>>,
    pub chunk_extra_edges: Option<Range<usize>>,
    pub chunk_base_graphs: Option<Range<usize>>,
    pub bloom: RefCell<Option<BloomChunks>>,
    /// Whether to record the topological levels of the commits that are read.
    topo_levels: Cell<bool>,
}

fn commit_graph_compatible(r: &'static Repository) -> bool {
    if !r.has_git_dir() {
        return false;
    }
    if replace_refs_enabled(r) {
        prepare_replace_object(r);
        if r.objects().replace_map.borrow().as_ref().is_some_and(|map| !map.is_empty()) {
            return false;
        }
    }
    prepare_commit_graft(r);
    let grafts = &r.parsed_objects.grafts;
    grafts.is_empty() && !grafts.substituted_parent.get() && !is_repository_shallow(r)
}

/// `open_commit_graph()`: the descriptor and its status.
pub fn open_commit_graph(graph_file: &[u8]) -> Option<(i32, Stat)> {
    let fd = git_open(graph_file);
    if fd < 0 {
        return None;
    }
    let st = fstat(fd);
    if st.is_none() {
        close(fd);
    }
    Some((fd, st?))
}

/// `load_commit_graph_one_fd_st()`: loads a commit graph of the object directory
/// `dir`. The directory may be given as a relative path; it is canonicalized so
/// that graphs loaded from the same directory compare equal regardless of how the
/// caller spelled the path. Closes the descriptor.
pub fn load_commit_graph_one_fd_st(repo: &'static Repository, dir: &[u8], fd: i32, st: &Stat) -> Option<CommitGraph> {
    let graph_size = st.st_size as usize;
    if graph_size < graph_min_size(repo.hash_algo()) {
        close(fd);
        error!("commit-graph file is too small");
        return None;
    }
    let graph_map = Mmap::map_or_die(fd, 0, graph_size);
    close(fd);
    let mut graph = commit_graph_parse(repo, graph_map)?;
    graph.dir = absolute_path(dir);
    Some(graph)
}

fn read_oid_fanout(fanout: &[u8]) -> bool {
    if fanout.len() != GRAPH_FANOUT_SIZE {
        error!("commit-graph oid fanout chunk is wrong size");
        return false;
    }
    if objects_of_fanout(fanout).is_err() {
        error!("commit-graph fanout values out of order");
        return false;
    }
    true
}

/// What [`read_layout`] found out about a file; the chunks are ranges of it.
struct GraphLayout {
    num_chunks: u8,
    num_commits: u32,
    chunk_oid_fanout: Range<usize>,
    chunk_oid_lookup: Range<usize>,
    chunk_commit_data: Range<usize>,
    chunk_generation_data: Option<Range<usize>>,
    chunk_generation_data_overflow: Option<Range<usize>>,
    chunk_extra_edges: Option<Range<usize>>,
    chunk_base_graphs: Option<Range<usize>>,
    bloom: Option<BloomChunks>,
}

/// The part of [`commit_graph_parse`] that looks at the contents of the file. `versions` returns the configured ones of the generation
/// numbers and of the changed paths; it is called once the parts that are always there have been checked.
fn read_layout(map: &[u8], hash_algo: HashAlgo, versions: impl FnOnce() -> (i32, i32)) -> Option<GraphLayout> {
    let size = map.len();
    if size < graph_min_size(hash_algo) {
        return None;
    }
    let signature = get_be32(map, 0);
    if signature != GRAPH_SIGNATURE {
        error!("commit-graph signature {:X} does not match signature {:X}", signature, GRAPH_SIGNATURE);
        return None;
    }
    let version = map[4];
    if version != GRAPH_VERSION {
        error!("commit-graph version {:X} does not match version {:X}", version, GRAPH_VERSION);
        return None;
    }
    let hash_version = map[5];
    if hash_version != oid_version(hash_algo) {
        error!("commit-graph hash version {:X} does not match version {:X}", hash_version, oid_version(hash_algo));
        return None;
    }
    let num_chunks = map[6];
    let toc_size = (usize::from(num_chunks) + 1) * CHUNK_TOC_ENTRY_SIZE;
    if size < GRAPH_HEADER_SIZE + toc_size + GRAPH_FANOUT_SIZE + hash_algo.rawsz() {
        error!("commit-graph file is too small to hold {} chunks", num_chunks);
        return None;
    }
    let cf = ChunkFile::read_table_of_contents(map, hash_algo, GRAPH_HEADER_SIZE, num_chunks.into(), 1)?;

    let Some(chunk_oid_fanout) = cf.chunk(GRAPH_CHUNKID_OIDFANOUT).filter(|c| read_oid_fanout(&map[c.clone()])) else {
        error!("commit-graph required OID fanout chunk missing or corrupted");
        return None;
    };
    let num_commits = get_be32(map, chunk_oid_fanout.start + 4 * 255);
    let right_size = |c: &Range<usize>, width: usize| c.len() / width == num_commits as usize;
    let chunk_oid_lookup = cf
        .chunk(GRAPH_CHUNKID_OIDLOOKUP)
        .filter(|c| right_size(c, hash_algo.rawsz()) || error!("commit-graph OID lookup chunk is the wrong size") == 0);
    let Some(chunk_oid_lookup) = chunk_oid_lookup else {
        error!("commit-graph required OID lookup chunk missing or corrupted");
        return None;
    };
    let chunk_commit_data = cf.chunk(GRAPH_CHUNKID_DATA).filter(|c| {
        right_size(c, graph_data_width(hash_algo)) || error!("commit-graph commit data chunk is wrong size") == 0
    });
    let Some(chunk_commit_data) = chunk_commit_data else {
        error!("commit-graph required commit data chunk missing or corrupted");
        return None;
    };

    let (generation_version, changed_paths_version) = versions();
    let (mut chunk_generation_data, mut chunk_generation_data_overflow) = (None, None);
    if generation_version >= 2 {
        chunk_generation_data = cf
            .chunk(GRAPH_CHUNKID_GENERATION_DATA)
            .filter(|c| right_size(c, 4) || error!("commit-graph generations chunk is wrong size") == 0);
        chunk_generation_data_overflow = cf.chunk(GRAPH_CHUNKID_GENERATION_DATA_OVERFLOW);
    }

    let mut bloom = None;
    if changed_paths_version != 0 {
        let indexes = cf.chunk(GRAPH_CHUNKID_BLOOMINDEXES).filter(|c| {
            if !right_size(c, 4) {
                warning!("commit-graph changed-path index chunk is too small");
            }
            right_size(c, 4)
        });
        let data = cf.chunk(GRAPH_CHUNKID_BLOOMDATA).filter(|c| {
            let ok = c.len() >= BLOOMDATA_CHUNK_HEADER_SIZE;
            if !ok {
                warning!(
                    "ignoring too-small changed-path chunk ({} < {}) in commit-graph file",
                    c.len(),
                    BLOOMDATA_CHUNK_HEADER_SIZE
                );
            }
            ok
        });
        // We need both the bloom chunks to exist together. Else ignore the data
        if let (Some(indexes), Some(data)) = (indexes, data) {
            let settings = BloomFilterSettings {
                hash_version: get_be32(map, data.start),
                num_hashes: get_be32(map, data.start + 4),
                bits_per_entry: get_be32(map, data.start + 8),
                max_changed_paths: DEFAULT_BLOOM_MAX_CHANGES,
            };
            bloom = Some(BloomChunks { indexes, data, settings });
        }
    }

    Some(GraphLayout {
        num_chunks,
        num_commits,
        chunk_oid_fanout,
        chunk_oid_lookup,
        chunk_commit_data,
        chunk_generation_data,
        chunk_generation_data_overflow,
        chunk_extra_edges: cf.chunk(GRAPH_CHUNKID_EXTRAEDGES),
        chunk_base_graphs: cf.chunk(GRAPH_CHUNKID_BASE),
        bloom,
    })
}

/// The position within a layer of a position in the chain, which is not in a layer below. `None` if it is behind the last commit.
fn position_in_layer(pos: u32, num_commits: u32, num_commits_in_base: u32) -> Option<u32> {
    (u64::from(pos) < u64::from(num_commits) + u64::from(num_commits_in_base)).then(|| pos - num_commits_in_base)
}

/// The fields after the name of the tree of a commit. Its position has been compared with the number of commits.
fn commit_fields(data: &[u8], algo: HashAlgo, lex_index: u32) -> [u32; 4] {
    let at = graph_data_width(algo) * lex_index as usize + algo.rawsz();
    std::array::from_fn(|i| get_be32(data, at + 4 * i))
}

/// The corrected date of a commit, whose position has been compared with the number of commits.
fn corrected_date(date: u64, data: &[u8], overflow: Option<&[u8]>, lex_index: u32) -> u64 {
    let offset = get_be32(data, 4 * lex_index as usize);
    if offset & CORRECTED_COMMIT_DATE_OFFSET_OVERFLOW == 0 {
        return date + u64::from(offset);
    }
    let Some(overflow) = overflow else {
        die!("commit-graph requires overflow generation data but has none");
    };
    let offset_pos = (offset ^ CORRECTED_COMMIT_DATE_OFFSET_OVERFLOW) as usize;
    if overflow.len() / 8 <= offset_pos {
        die!("commit-graph overflow generation data is too small");
    }
    date.wrapping_add(get_be64(overflow, 8 * offset_pos))
}

/// One of the parents after the first of a merge with more than two; `None` behind the end.
fn extra_edge(edges: &[u8], pos: usize) -> Option<u32> {
    (pos < edges.len() / 4).then(|| get_be32(edges, 4 * pos))
}

pub fn commit_graph_parse(r: &'static Repository, map: Mmap) -> Option<CommitGraph> {
    let (hash_algo, size) = (r.hash_algo(), map.len());
    let GraphLayout {
        num_chunks,
        num_commits,
        chunk_oid_fanout,
        chunk_oid_lookup,
        chunk_commit_data,
        chunk_generation_data,
        chunk_generation_data_overflow,
        chunk_extra_edges,
        chunk_base_graphs,
        bloom,
    } = read_layout(&map, hash_algo, || {
        let settings = r.settings();
        (settings.commit_graph_generation_version, settings.commit_graph_changed_paths_version)
    })?;
    if bloom.is_some() {
        init_bloom_filters();
    }

    Some(CommitGraph {
        repo: r,
        hash_algo,
        num_chunks,
        num_commits,
        oid: ObjectId::from_raw(&map[size - hash_algo.rawsz()..], hash_algo),
        dir: Vec::new(),
        filename: Vec::new(),
        num_commits_in_base: 0,
        read_generation_data: Cell::new(chunk_generation_data.is_some()),
        base_graph: None,
        chunk_oid_fanout,
        chunk_oid_lookup,
        chunk_commit_data,
        chunk_generation_data,
        chunk_generation_data_overflow,
        chunk_extra_edges,
        chunk_base_graphs,
        bloom: RefCell::new(bloom),
        topo_levels: Cell::new(false),
        map,
    })
}

fn load_commit_graph_one(repo: &'static Repository, dir: &[u8], graph_file: &[u8]) -> Option<CommitGraph> {
    let (fd, st) = open_commit_graph(graph_file)?;
    let mut g = load_commit_graph_one_fd_st(repo, dir, fd, &st)?;
    g.filename = absolute_path(graph_file);
    Some(g)
}

fn load_commit_graph_v1(repo: &'static Repository, dir: &[u8]) -> Option<Rc<CommitGraph>> {
    load_commit_graph_one(repo, dir, &get_commit_graph_filename(dir)).map(Rc::new)
}

/// The layers of a chain, starting with the topmost.
pub fn layers(g: Option<&Rc<CommitGraph>>) -> impl Iterator<Item = &Rc<CommitGraph>> {
    std::iter::successors(g, |g| g.base_graph.as_ref())
}

/// returns true if and only if all graphs in the chain have
/// corrected commit dates stored in the generation_data chunk.
fn validate_mixed_generation_chain(g: Option<&Rc<CommitGraph>>) -> bool {
    let read_generation_data = layers(g).all(|g| g.read_generation_data.get());
    if !read_generation_data {
        layers(g).for_each(|g| g.read_generation_data.set(false));
    }
    read_generation_data
}

fn validate_mixed_bloom_settings(g: Option<&Rc<CommitGraph>>) {
    let mut settings: Option<BloomFilterSettings> = None;
    for g in layers(g) {
        let Some(own) = g.bloom.borrow().as_ref().map(|bloom| bloom.settings) else { continue };
        if *settings.get_or_insert(own) != own {
            g.bloom.take();
            warning!("disabling Bloom filters for commit-graph layer '{}' due to incompatible settings", g.oid);
        }
    }
}

/// `add_graph_to_chain()`: `oids` are those of the layers below `g`.
fn add_graph_to_chain(g: &mut CommitGraph, chain: &Option<Rc<CommitGraph>>, oids: &[ObjectId]) -> bool {
    let rawsz = g.hash_algo.rawsz();
    if !oids.is_empty() && g.chunk_base_graphs.is_none() {
        warning!("commit-graph has no base graphs chunk");
        return false;
    }
    let bases = g.chunk_base_graphs.clone().unwrap_or(0..0);
    if bases.len() / rawsz < oids.len() {
        warning!("commit-graph base graphs chunk is too small");
        return false;
    }
    let mut cur_g = chain.as_ref();
    for (oid, base) in oids.iter().zip(g.map[bases].chunks_exact(rawsz)).rev() {
        if !cur_g.is_some_and(|cur_g| *oid == cur_g.oid && oid.raw() == base) {
            warning!("commit-graph chain does not match");
            return false;
        }
        cur_g = cur_g.and_then(|g| g.base_graph.as_ref());
    }
    if let Some(chain) = chain {
        let Some(num_commits_in_base) = chain.num_commits.checked_add(chain.num_commits_in_base) else {
            warning!("commit count in base graph too high: {}", chain.num_commits_in_base);
            return false;
        };
        g.num_commits_in_base = num_commits_in_base;
    }
    g.base_graph = chain.clone();
    true
}

/// `open_commit_graph_chain()`: fails with `errno` set.
pub fn open_commit_graph_chain(chain_file: &[u8], algo: HashAlgo) -> Option<(i32, Stat)> {
    let (fd, st) = open_commit_graph(chain_file)?;
    if (st.st_size as usize) < algo.hexsz() {
        close(fd);
        if st.st_size == 0 {
            // treat empty files the same as missing
            set_errno(libc::ENOENT);
        } else {
            warning!("commit-graph chain file too small");
            set_errno(libc::EINVAL);
        }
        return None;
    }
    Some((fd, st))
}

/// `load_commit_graph_chain_fd_st()`: also returns whether the chain is
/// incomplete. Closes the descriptor.
pub fn load_commit_graph_chain_fd_st(odb: &'static Odb, fd: i32, st: &Stat) -> (Option<Rc<CommitGraph>>, bool) {
    let algo = odb.repo.hash_algo();
    let mut chain = vec![0; st.st_size as usize];
    let len = read_in_full(fd, &mut chain).max(0) as usize;
    close(fd);
    let lines = chain[..len].split_inclusive(|&c| c == b'\n').map(|l| until_nul(l.strip_suffix(b"\n").unwrap_or(l)));

    let mut graph_chain = None;
    let mut oids = Vec::new();
    let mut valid = true;
    for line in lines.take(st.st_size as usize / (algo.hexsz() + 1)) {
        let Some(oid) = get_oid_hex(line, algo) else {
            warning!("invalid commit-graph chain: line '{}' not a hash", b(line));
            valid = false;
            break;
        };
        valid = false;
        for dir in odb.source().files().dirs() {
            let graph_name = get_split_graph_filename(dir.abspath(), line);
            if let Some(mut g) = load_commit_graph_one(odb.repo, dir.abspath(), &graph_name) {
                if add_graph_to_chain(&mut g, &graph_chain, &oids) {
                    graph_chain = Some(Rc::new(g));
                    valid = true;
                }
                break;
            }
        }
        if !valid {
            warning!("unable to find all commit-graph files");
            break;
        }
        oids.push(oid);
    }
    validate_mixed_generation_chain(graph_chain.as_ref());
    validate_mixed_bloom_settings(graph_chain.as_ref());
    (graph_chain, !valid)
}

fn load_commit_graph_chain(repo: &'static Repository, dir: &[u8]) -> Option<Rc<CommitGraph>> {
    let (fd, st) = open_commit_graph_chain(&get_commit_graph_chain_filename(dir), repo.hash_algo())?;
    load_commit_graph_chain_fd_st(repo.objects(), fd, &st).0
}

pub fn read_commit_graph_one(repo: &'static Repository, dir: &[u8]) -> Option<Rc<CommitGraph>> {
    load_commit_graph_v1(repo, dir).or_else(|| load_commit_graph_chain(repo, dir))
}

/// `prepare_commit_graph()`: on the first invocation, this function attempts to
/// load the commit graph if the repository is configured to have one.
pub fn prepare_commit_graph(r: &'static Repository) -> Option<Rc<CommitGraph>> {
    // Early return if there is no object database or if the commit graph is
    // disabled.
    //
    // This must come before the "already attempted?" check below, because
    // we want to disable even an already-loaded graph file.
    let odb = r.objects.get().filter(|_| !r.commit_graph_disabled.get())?;
    if odb.commit_graph_attempted.replace(true) {
        return odb.commit_graph.borrow().clone();
    }
    // If this repository is not configured to use commit graphs, do not load
    // one. (But report commit_graph_attempted anyway so that commit graph loading
    // is not attempted again for this repository.)
    if !git_env_bool(GIT_TEST_COMMIT_GRAPH, false) && !r.settings().core_commit_graph || !commit_graph_compatible(r) {
        return None;
    }
    let graph = odb.source().files().dirs().into_iter().find_map(|dir| read_commit_graph_one(r, dir.abspath()));
    odb.commit_graph.replace(graph.clone());
    graph
}

/// Whether the repository has a commit-graph file and generation numbers are
/// computed in that file.
pub fn generation_numbers_enabled(r: &'static Repository) -> bool {
    prepare_commit_graph(r)
        .filter(|g| g.num_commits != 0)
        .is_some_and(|g| get_be32(&g.map, g.chunk_commit_data.start + g.hash_algo.rawsz() + 8) >> 2 != 0)
}

/// Whether the repository has a commit-graph file and generation data chunk has
/// been written for the file.
pub fn corrected_commit_dates_enabled(r: &'static Repository) -> bool {
    prepare_commit_graph(r).is_some_and(|g| g.num_commits != 0 && g.read_generation_data.get())
}

pub fn get_bloom_filter_settings(r: &'static Repository) -> Option<BloomFilterSettings> {
    let g = prepare_commit_graph(r);
    layers(g.as_ref()).find_map(|g| g.bloom.borrow().as_ref().map(|bloom| bloom.settings))
}

pub fn commit_graph_close(o: &Odb) {
    if o.commit_graph.take().is_some() {
        COMMIT_GRAPH_DATA.with_borrow_mut(CommitSlab::clear);
        deinit_bloom_filters();
    }
}

impl CommitGraph {
    /// The contents of the file.
    pub fn data(&self) -> &[u8] {
        &self.map
    }

    fn bsearch(&self, oid: &ObjectId) -> Option<u32> {
        let (fanout, lookup) = (&self.map[self.chunk_oid_fanout.clone()], &self.map[self.chunk_oid_lookup.clone()]);
        bsearch_hash(oid.raw(), self.hash_algo, fanout, lookup, self.hash_algo.rawsz()).ok()
    }

    /// The name of the commit at a position within this layer.
    fn nth_oid(&self, lex_index: u32) -> ObjectId {
        let rawsz = self.hash_algo.rawsz();
        let at = self.chunk_oid_lookup.start + rawsz * lex_index as usize;
        ObjectId::from_raw(&self.map[at..at + rawsz], self.hash_algo)
    }

    /// The layer of a position in the chain, and the position within it.
    fn layer(&self, pos: u32) -> (&CommitGraph, u32) {
        let mut g = self;
        while pos < g.num_commits_in_base {
            g = g.base_graph.as_ref().unwrap_or_else(|| BUG!("NULL commit-graph"));
        }
        let Some(lex_index) = position_in_layer(pos, g.num_commits, g.num_commits_in_base) else {
            die!("invalid commit position. commit-graph is likely corrupt");
        };
        (g, lex_index)
    }

    /// The fields after the name of the tree at a position within this layer.
    fn commit_data(&self, lex_index: u32) -> [u32; 4] {
        commit_fields(&self.map[self.chunk_commit_data.clone()], self.hash_algo, lex_index)
    }

    /// `insert_parent_or_die()`
    fn parent_or_die(&self, pos: u32) -> CommitRef {
        if u64::from(pos) >= u64::from(self.num_commits) + u64::from(self.num_commits_in_base) {
            die!("invalid parent position {}", pos);
        }
        let (g, lex_index) = self.layer(pos);
        let oid = g.nth_oid(lex_index);
        let Some(c) = lookup_commit(self.repo, &oid) else { die!("could not find commit {}", oid) };
        COMMIT_GRAPH_DATA.with_borrow_mut(|slab| slab.at(c).graph_pos = pos);
        c
    }

    fn fill_commit_graph_info(&self, item: CommitRef, pos: u32) {
        let (g, lex_index) = self.layer(pos);
        let [_, _, level_and_date_high, date_low] = g.commit_data(lex_index);
        let date = u64::from(level_and_date_high & 0x3) << 32 | u64::from(date_low);
        item.set_date(date);
        let level = level_and_date_high >> 2;

        let generation = if g.read_generation_data.get() {
            let chunk = g.chunk_generation_data.as_ref().expect("the data is read");
            let overflow = g.chunk_generation_data_overflow.as_ref().map(|chunk| &g.map[chunk.clone()]);
            corrected_date(date, &g.map[chunk.clone()], overflow, lex_index)
        } else {
            level.into()
        };
        COMMIT_GRAPH_DATA.with_borrow_mut(|slab| *slab.at(item) = CommitGraphData { graph_pos: pos, generation });
        if g.topo_levels.get() {
            set_topo_level(item, level.into());
        }
    }

    fn fill_commit(&self, item: CommitRef, pos: u32) -> bool {
        self.fill_commit_graph_info(item, pos);
        let (g, lex_index) = self.layer(pos);
        item.object.set_parsed(true);
        item.set_maybe_tree(None);

        let [first, second, ..] = g.commit_data(lex_index);
        if first == GRAPH_PARENT_NONE {
            return true;
        }
        // A commit that is parsed once more keeps the parents that it had after the new ones, as in C:
        // `git upload-pack` names them twice to `git pack-objects` when it makes a commit unshallow.
        let mut pptr = list_insert_at(g.parent_or_die(first), item.parents_cell());
        if second == GRAPH_PARENT_NONE {
            return true;
        }
        if second & GRAPH_EXTRA_EDGES_NEEDED == 0 {
            list_insert_at(g.parent_or_die(second), pptr);
            return true;
        }
        let mut parent_data_pos = (second & GRAPH_EDGE_LAST_MASK) as usize;
        let edges = &g.map[g.chunk_extra_edges.clone().unwrap_or(0..0)];
        loop {
            let Some(edge_value) = extra_edge(edges, parent_data_pos) else {
                error!("commit-graph extra-edges pointer out of bounds");
                list_free(item.parents_cell().take());
                item.object.set_parsed(false);
                return false;
            };
            pptr = list_insert_at(g.parent_or_die(edge_value & GRAPH_EDGE_LAST_MASK), pptr);
            parent_data_pos += 1;
            if edge_value & GRAPH_LAST_EDGE != 0 {
                return true;
            }
        }
    }

    /// `search_commit_pos_in_graph()`
    fn search_commit_pos(&self, id: &ObjectId) -> Option<u32> {
        std::iter::successors(Some(self), |g| g.base_graph.as_deref())
            .find_map(|g| g.bsearch(id).map(|lex_index| lex_index + g.num_commits_in_base))
    }

    /// `find_commit_pos_in_graph()`
    fn find_commit_pos(&self, item: CommitRef) -> Option<u32> {
        match commit_graph_position(item) {
            COMMIT_NOT_FROM_GRAPH => self.search_commit_pos(&item.object.oid),
            graph_pos => Some(graph_pos),
        }
    }

    /// `parse_commit_in_graph_one()`
    fn parse_commit(&self, item: CommitRef) -> bool {
        item.object.parsed() || self.find_commit_pos(item).is_some_and(|pos| self.fill_commit(item, pos))
    }

    /// `get_commit_tree_in_graph_one()`
    fn commit_tree(&self, c: CommitRef) -> Option<TreeRef> {
        if c.maybe_tree().is_some() {
            return c.maybe_tree();
        }
        let graph_pos = commit_graph_position(c);
        if graph_pos == COMMIT_NOT_FROM_GRAPH {
            BUG!("get_commit_tree_in_graph_one called from non-commit-graph commit");
        }
        let (g, lex_index) = self.layer(graph_pos);
        let at = g.chunk_commit_data.start + graph_data_width(g.hash_algo) * lex_index as usize;
        let oid = ObjectId::from_raw(&g.map[at..at + g.hash_algo.rawsz()], g.hash_algo);
        c.set_maybe_tree(lookup_tree(self.repo, &oid));
        c.maybe_tree()
    }
}

/// `repo_find_commit_pos_in_graph()`: the graph `c` is found in and its position
/// there. Initializes the commit-graphs belonging to `r` if it hasn't been
/// already.
///
/// Note: this is a low-level helper that does not alter any slab data
/// associated with `c`. Useful in circumstances where the slab data is
/// already being modified (e.g., writing the commit-graph itself).
///
/// In most cases, callers should use [`parse_commit_in_graph`] instead.
pub fn repo_find_commit_pos_in_graph(r: &'static Repository, c: CommitRef) -> Option<(Rc<CommitGraph>, u32)> {
    let g = prepare_commit_graph(r)?;
    let pos = g.find_commit_pos(c)?;
    Some((g, pos))
}

/// Look up the given commit ID in the commit-graph. This will only return a
/// commit if the ID exists both in the graph and in the object database such
/// that we don't return commits whose object has been pruned. Otherwise, this
/// function returns `None`.
pub fn lookup_commit_in_graph(repo: &'static Repository, id: &ObjectId) -> Option<CommitRef> {
    static PARANOIA: OnceLock<bool> = OnceLock::new();
    let paranoia = *PARANOIA.get_or_init(|| git_env_bool(GIT_COMMIT_GRAPH_PARANOIA, false));
    let g = prepare_commit_graph(repo)?;
    let pos = g.search_commit_pos(id)?;
    if paranoia && !repo.objects().has_object(id, 0) {
        return None;
    }
    let commit = lookup_commit(repo, id)?;
    (commit.object.parsed() || g.fill_commit(commit, pos)).then_some(commit)
}

/// Given a commit, try to fill the commit info, including:
///  1. tree object
///  2. date
///  3. parents.
///
/// Returns whether the commit was found in the packed graph.
///
/// See `parse_commit_buffer()` for the fallback after this call.
pub fn parse_commit_in_graph(r: &'static Repository, item: CommitRef) -> bool {
    static CHECKED_ENV: OnceLock<()> = OnceLock::new();
    CHECKED_ENV.get_or_init(|| {
        if git_env_bool(GIT_TEST_COMMIT_GRAPH_DIE_ON_PARSE, false) {
            die!("dying as requested by the '{}' variable on commit-graph parse!", GIT_TEST_COMMIT_GRAPH_DIE_ON_PARSE);
        }
    });
    prepare_commit_graph(r).is_some_and(|g| g.parse_commit(item))
}

/// It is possible that we loaded commit contents from the commit buffer,
/// but we also want to ensure the commit-graph content is correctly
/// checked and filled. Fill the graph_pos and generation members of
/// the given commit.
pub fn load_commit_graph_info(r: &'static Repository, item: CommitRef) {
    if let Some((g, pos)) = repo_find_commit_pos_in_graph(r, item) {
        g.fill_commit_graph_info(item, pos);
    }
}

pub fn get_commit_tree_in_graph(r: &'static Repository, c: CommitRef) -> Option<TreeRef> {
    let g = r.objects().commit_graph.borrow().clone();
    g.unwrap_or_else(|| BUG!("commit {} is from a commit-graph that is not loaded", c.object.oid)).commit_tree(c)
}

pub const COMMIT_GRAPH_WRITE_APPEND: u32 = 1 << 0;
pub const COMMIT_GRAPH_WRITE_PROGRESS: u32 = 1 << 1;
pub const COMMIT_GRAPH_WRITE_SPLIT: u32 = 1 << 2;
pub const COMMIT_GRAPH_WRITE_BLOOM_FILTERS: u32 = 1 << 3;
pub const COMMIT_GRAPH_NO_WRITE_BLOOM_FILTERS: u32 = 1 << 4;
pub const COMMIT_GRAPH_WRITE_REACHABLE: u32 = 1 << 5;

/// `enum commit_graph_split_flags`
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum CommitGraphSplit {
    #[default]
    Unspecified,
    MergeProhibited,
    Replace,
}

pub struct CommitGraphWriteOptions<'a> {
    pub flags: u32,
    /// Paths of the pack indices whose commits to write.
    pub pack_indexes: Option<&'a StringList>,
    pub commits: Option<&'a OidSet>,
    pub size_multiple: i32,
    pub max_commits: i32,
    /// Graph files that are not newer are removed; 0 means now.
    pub expire_time: u64,
    pub split_flags: CommitGraphSplit,
    /// Negative for no limit.
    pub max_new_filters: i32,
}

impl Default for CommitGraphWriteOptions<'_> {
    fn default() -> Self {
        CommitGraphWriteOptions {
            flags: 0,
            pack_indexes: None,
            commits: None,
            size_multiple: 2,
            max_commits: 0,
            expire_time: 0,
            split_flags: CommitGraphSplit::Unspecified,
            max_new_filters: -1,
        }
    }
}

struct WriteContext<'a> {
    r: &'static Repository,
    dir: Vec<u8>,
    oids: OidArray,
    commits: Vec<CommitRef>,
    num_extra_edges: u32,
    num_generation_data_overflows: u32,
    approx_nr_objects: u64,
    progress: Option<Progress>,
    progress_done: u64,
    progress_cnt: u64,

    base_graph_name: Option<Vec<u8>>,
    num_commit_graphs_before: usize,
    num_commit_graphs_after: usize,
    commit_graph_filenames_before: Vec<Vec<u8>>,
    commit_graph_filenames_after: Vec<Vec<u8>>,
    commit_graph_hash_after: Vec<Vec<u8>>,
    new_num_commits_in_base: u32,
    new_base_graph: Option<Rc<CommitGraph>>,

    changed_paths: bool,
    order_by_pack: bool,
    write_generation_data: bool,
    trust_generation_numbers: bool,

    opts: &'a CommitGraphWriteOptions<'a>,
    total_bloom_filter_data_size: u64,
    bloom_settings: BloomFilterSettings,

    count_bloom_filter_computed: i32,
    count_bloom_filter_not_computed: i32,
    count_bloom_filter_trunc_empty: i32,
    count_bloom_filter_trunc_large: i32,
    count_bloom_filter_upgraded: i32,
}

fn write_graph_chunk_fanout(f: &mut Hashfile, ctx: &mut WriteContext<'_>) -> i32 {
    // Write the first-level table (the list is sorted,
    // but we use a 256-entry lookup to be able to avoid
    // having to do eight extra binary search iterations).
    let mut count = 0;
    for i in 0..=255 {
        while ctx.commits.get(count).is_some_and(|c| c.object.oid.raw()[0] == i) {
            ctx.count_progress();
            count += 1;
        }
        f.write_be32(count as u32);
    }
    0
}

fn write_graph_chunk_oids(f: &mut Hashfile, ctx: &mut WriteContext<'_>) -> i32 {
    for i in 0..ctx.commits.len() {
        ctx.count_progress();
        f.write(ctx.commits[i].object.oid.raw());
    }
    0
}

fn write_graph_chunk_data(f: &mut Hashfile, ctx: &mut WriteContext<'_>) -> i32 {
    let mut num_extra_edges = 0;
    for i in 0..ctx.commits.len() {
        let c = ctx.commits[i];
        ctx.count_progress();
        if c.parse_no_graph(ctx.r) != 0 {
            die!("unable to parse commit {}", c.object.oid);
        }
        let Some(tree) = c.tree_oid(ctx.r) else { die!("unable to get tree of commit {}", c.object.oid) };
        f.write(tree.raw());

        let mut parents = list_iter(c.parents());
        f.write_be32(parents.next().map_or(GRAPH_PARENT_NONE, |parent| ctx.edge_value(c, parent)));
        let second = parents.next();
        let more = parents.count() as u32;
        f.write_be32(match second {
            None => GRAPH_PARENT_NONE,
            Some(parent) if more == 0 => ctx.edge_value(c, parent),
            Some(_) => {
                num_extra_edges += more + 1;
                GRAPH_EXTRA_EDGES_NEEDED | (num_extra_edges - more - 1)
            }
        });
        f.write_be32((c.date() >> 32) as u32 & 0x3 | (topo_level(c) as u32) << 2);
        f.write_be32(c.date() as u32);
    }
    0
}

/// Compute the generation offset between the commit date and its generation.
/// This is what's ultimately stored as generation number in the commit graph.
///
/// Note that the computation of the commit date is more involved than you might
/// think. Instead of using the full commit date, we're in fact masking bits so
/// that only the 34 lowest bits are considered. This results from the fact that
/// commit graphs themselves only ever store 34 bits of the commit date
/// themselves.
///
/// This means that if we have a commit date that exceeds 34 bits we'll end up
/// in situations where depending on whether the commit has been parsed from the
/// object database or the commit graph we'll have different dates, where the
/// ones parsed from the object database would have full 64 bit precision.
///
/// But ultimately, we only ever want the offset to be relative to what we
/// actually end up storing on disk, and hence we have to mask all the other
/// bits.
fn compute_generation_offset(c: CommitRef) -> u64 {
    generation(c).wrapping_sub(c.date() & ((1 << 34) - 1))
}

fn write_graph_chunk_generation_data(f: &mut Hashfile, ctx: &mut WriteContext<'_>) -> i32 {
    let mut num_generation_data_overflows = 0;
    for i in 0..ctx.commits.len() {
        let c = ctx.commits[i];
        c.parse(ctx.r);
        let offset = compute_generation_offset(c);
        ctx.count_progress();
        if offset > GENERATION_NUMBER_V2_OFFSET_MAX {
            f.write_be32(CORRECTED_COMMIT_DATE_OFFSET_OVERFLOW | num_generation_data_overflows);
            num_generation_data_overflows += 1;
        } else {
            f.write_be32(offset as u32);
        }
    }
    0
}

fn write_graph_chunk_generation_data_overflow(f: &mut Hashfile, ctx: &mut WriteContext<'_>) -> i32 {
    for i in 0..ctx.commits.len() {
        let offset = compute_generation_offset(ctx.commits[i]);
        ctx.count_progress();
        if offset > GENERATION_NUMBER_V2_OFFSET_MAX {
            f.write_be64(offset);
        }
    }
    0
}

fn write_graph_chunk_extra_edges(f: &mut Hashfile, ctx: &mut WriteContext<'_>) -> i32 {
    for i in 0..ctx.commits.len() {
        let c = ctx.commits[i];
        ctx.count_progress();
        let parents: Vec<CommitRef> = list_iter(c.parents()).collect();
        if let [_, rest @ .., last] = &parents[..]
            && !rest.is_empty()
        {
            for &parent in rest {
                f.write_be32(ctx.edge_value(c, parent));
            }
            f.write_be32(ctx.edge_value(c, *last) | GRAPH_LAST_EDGE);
        }
    }
    0
}

fn write_graph_chunk_bloom_indexes(f: &mut Hashfile, ctx: &mut WriteContext<'_>) -> i32 {
    let mut cur_pos: u32 = 0;
    for i in 0..ctx.commits.len() {
        let filter = get_bloom_filter(ctx.r, ctx.commits[i]);
        cur_pos = cur_pos.wrapping_add(filter.map_or(0, |filter| filter.data().len() as u32));
        ctx.count_progress();
        f.write_be32(cur_pos);
    }
    0
}

fn trace2_bloom_filter_settings(ctx: &WriteContext<'_>) {
    let mut jw = JsonWriter::new();
    jw.object_begin(false);
    jw.object_intmax("hash_version", ctx.bloom_settings.hash_version.into());
    jw.object_intmax("num_hashes", ctx.bloom_settings.num_hashes.into());
    jw.object_intmax("bits_per_entry", ctx.bloom_settings.bits_per_entry.into());
    jw.object_intmax("max_changed_paths", ctx.bloom_settings.max_changed_paths.into());
    jw.end();
    trace2::data_json("bloom", Some(ctx.r), "settings", &jw);
}

fn write_graph_chunk_bloom_data(f: &mut Hashfile, ctx: &mut WriteContext<'_>) -> i32 {
    trace2_bloom_filter_settings(ctx);
    f.write_be32(ctx.bloom_settings.hash_version);
    f.write_be32(ctx.bloom_settings.num_hashes);
    f.write_be32(ctx.bloom_settings.bits_per_entry);
    for i in 0..ctx.commits.len() {
        let filter = get_bloom_filter(ctx.r, ctx.commits[i]);
        ctx.count_progress();
        if let Some(filter) = filter {
            f.write(filter.data());
        }
    }
    0
}

fn write_graph_chunk_base(f: &mut Hashfile, ctx: &mut WriteContext<'_>) -> i32 {
    let bases: Vec<_> = layers(ctx.new_base_graph.as_ref()).collect();
    for g in bases.iter().rev() {
        f.write(g.oid.raw());
    }
    if bases.len() + 1 != ctx.num_commit_graphs_after {
        return error!("failed to write correct number of base graph ids");
    }
    0
}

fn display(progress: &mut Option<Progress>, n: u64) {
    if let Some(progress) = progress {
        progress.display(n);
    }
}

fn stop(progress: &mut Option<Progress>) {
    if let Some(progress) = progress.take() {
        progress.stop();
    }
}

/// `compute_generation_from_max()`
fn compute_generation_from_max(c: CommitRef, max_gen: u64, generation_version: i32) -> u64 {
    match generation_version {
        // topological levels
        1 => max_gen.min(GENERATION_NUMBER_V1_MAX - 1) + 1,
        // corrected commit date
        2 if c.date() > max_gen => c.date(),
        // 0 if the date of an ancestor is the largest number
        2 => max_gen.wrapping_add(1),
        _ => BUG!("attempting unimplemented version"),
    }
}

fn compute_reachable_generation_numbers(
    r: &'static Repository,
    commits: &[CommitRef],
    progress: &mut Option<Progress>,
    generation_version: i32,
    get_generation: fn(CommitRef) -> u64,
    set_generation: fn(CommitRef, u64),
) {
    let mut list = Vec::new();
    let mut steps = 0;
    for (i, &c) in commits.iter().enumerate() {
        c.parse(r);
        let generation = get_generation(c);
        display(progress, i as u64 + 1);
        if generation != GENERATION_NUMBER_ZERO && generation != GENERATION_NUMBER_INFINITY {
            continue;
        }
        list.push(c);
        while let Some(&current) = list.last() {
            steps += 1;
            let mut max_gen = 0;
            let missing = list_iter(current.parents()).find(|parent| {
                parent.parse(r);
                let generation = get_generation(*parent);
                max_gen = max_gen.max(generation);
                generation == GENERATION_NUMBER_ZERO
            });
            match missing {
                Some(parent) => list.push(parent),
                None => {
                    list.pop();
                    let generation = compute_generation_from_max(current, max_gen, generation_version);
                    set_generation(current, generation);
                    if generation == GENERATION_NUMBER_ZERO && !list.is_empty() {
                        die!("generation number overflow at commit {}", current.object.oid);
                    }
                }
            }
        }
    }
    trace2::data_intmax("commit-graph", Some(r), "generation-dfs-steps", steps);
}

/// After this method, all commits reachable from those in the given
/// list will have non-zero, non-infinite generation numbers.
pub fn ensure_generations_valid(r: &'static Repository, commits: &[CommitRef]) {
    let version = get_configured_generation_version(r);
    compute_reachable_generation_numbers(r, commits, &mut None, version, generation, set_generation);
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

impl WriteContext<'_> {
    fn start_progress(&self, title: impl fmt::Display, total: u64) -> Option<Progress> {
        (self.opts.flags & COMMIT_GRAPH_WRITE_PROGRESS != 0).then(|| start_delayed_progress(self.r, title, total))
    }

    fn split(&self) -> bool {
        self.opts.flags & COMMIT_GRAPH_WRITE_SPLIT != 0
    }

    fn count_progress(&mut self) {
        self.progress_cnt += 1;
        display(&mut self.progress, self.progress_cnt);
    }

    /// The position of a parent of `c` in the new graph.
    fn edge_value(&self, c: CommitRef, parent: CommitRef) -> u32 {
        if let Ok(pos) = oid_pos(&parent.object.oid, self.commits.len(), |i| self.commits[i].object.oid) {
            return pos as u32 + self.new_num_commits_in_base;
        }
        self.new_base_graph
            .as_ref()
            .and_then(|g| g.find_commit_pos(parent))
            .unwrap_or_else(|| BUG!("missing parent {} for commit {}", parent.object.oid, c.object.oid))
    }

    fn add_packed_commit(&mut self, oid: &ObjectId, type_: ObjectType) {
        if self.progress.is_some() {
            self.progress_done += 1;
            display(&mut self.progress, self.progress_done);
        }
        if type_ == ObjectType::Commit {
            self.oids.append(*oid);
            // `set_commit_pos()`: keeps track of the order in which commits are
            // added to our list, by means of the index of the commit.
            lookup_commit(self.r, oid);
        }
    }

    fn close_reachable(&mut self) {
        let r = self.r;
        let split_flags = self.opts.split_flags;
        self.progress = self.start_progress(tr!("Loading known commits in commit graph"), self.oids.len() as u64);
        for i in 0..self.oids.len() {
            display(&mut self.progress, i as u64 + 1);
            if let Some(commit) = lookup_commit(r, &self.oids.oid[i]) {
                commit.object.set_flags(REACHABLE);
            }
        }
        stop(&mut self.progress);

        // As this loop runs, oids may grow, but not more than the number of
        // missing commits in the reachable closure.
        self.progress = self.start_progress(tr!("Expanding reachable commits in commit graph"), 0);
        let mut i = 0;
        while i < self.oids.len() {
            display(&mut self.progress, i as u64 + 1);
            let commit = lookup_commit(r, &self.oids.oid[i]);
            i += 1;
            let Some(commit) = commit else { continue };
            let add_missing_parents = if self.split() {
                commit.parse(r) == 0 && commit_graph_position(commit) == COMMIT_NOT_FROM_GRAPH
                    || split_flags == CommitGraphSplit::Replace
            } else {
                commit.parse_no_graph(r) == 0
            };
            if add_missing_parents {
                for parent in list_iter(commit.parents()).filter(|p| !p.object.has(REACHABLE)) {
                    self.oids.append(parent.object.oid);
                    parent.object.set_flags(REACHABLE);
                }
            }
        }
        stop(&mut self.progress);

        self.progress = self.start_progress(tr!("Clearing commit marks in commit graph"), self.oids.len() as u64);
        for i in 0..self.oids.len() {
            display(&mut self.progress, i as u64 + 1);
            if let Some(commit) = lookup_commit(r, &self.oids.oid[i]) {
                commit.object.clear_flags(REACHABLE);
            }
        }
        stop(&mut self.progress);
    }

    fn compute_topological_levels(&mut self) {
        self.progress =
            self.start_progress(tr!("Computing commit graph topological levels"), self.commits.len() as u64);
        let progress = &mut self.progress;
        compute_reachable_generation_numbers(self.r, &self.commits, progress, 1, topo_level, set_topo_level);
        stop(&mut self.progress);
    }

    fn compute_generation_numbers(&mut self) {
        self.progress =
            self.start_progress(tr!("Computing commit graph generation numbers"), self.commits.len() as u64);
        if !self.trust_generation_numbers {
            for c in &self.commits {
                c.parse(self.r);
                set_generation(*c, GENERATION_NUMBER_ZERO);
            }
        }
        let progress = &mut self.progress;
        compute_reachable_generation_numbers(self.r, &self.commits, progress, 2, generation, set_generation);
        let overflows = |c: &&CommitRef| compute_generation_offset(**c) > GENERATION_NUMBER_V2_OFFSET_MAX;
        self.num_generation_data_overflows += self.commits.iter().filter(overflows).count() as u32;
        stop(&mut self.progress);
    }

    fn compute_bloom_filters(&mut self) {
        init_bloom_filters();
        let mut progress =
            self.start_progress(tr!("Computing commit changed paths Bloom filters"), self.commits.len() as u64);
        let mut sorted_commits = self.commits.clone();
        if self.order_by_pack {
            // Upstream compares the addresses of the positions, not their values.
            sorted_commits.sort_by_key(|c| c.index());
        } else {
            // lower generation commits first; use date as a heuristic when
            // generations are equal
            qsort_by_key(&mut sorted_commits, |c| (generation(*c), c.date()));
        }
        let max_new_filters = match self.opts.max_new_filters {
            n if n >= 0 => n,
            _ => self.commits.len() as i32,
        };
        for (i, c) in sorted_commits.into_iter().enumerate() {
            let mut computed = 0;
            let compute = self.count_bloom_filter_computed < max_new_filters;
            let filter = get_or_compute_bloom_filter(self.r, c, compute, Some(&self.bloom_settings), &mut computed);
            if computed & BLOOM_COMPUTED != 0 {
                self.count_bloom_filter_computed += 1;
                self.count_bloom_filter_trunc_empty += i32::from(computed & BLOOM_TRUNC_EMPTY != 0);
                self.count_bloom_filter_trunc_large += i32::from(computed & BLOOM_TRUNC_LARGE != 0);
            } else if computed & BLOOM_UPGRADED != 0 {
                self.count_bloom_filter_upgraded += 1;
            } else if computed & BLOOM_NOT_COMPUTED != 0 {
                self.count_bloom_filter_not_computed += 1;
            }
            self.total_bloom_filter_data_size += filter.map_or(0, |filter| filter.data().len() as u64);
            display(&mut progress, i as u64 + 1);
        }
        for (key, count) in [
            ("filter-computed", self.count_bloom_filter_computed),
            ("filter-not-computed", self.count_bloom_filter_not_computed),
            ("filter-trunc-empty", self.count_bloom_filter_trunc_empty),
            ("filter-trunc-large", self.count_bloom_filter_trunc_large),
            ("filter-upgraded", self.count_bloom_filter_upgraded),
        ] {
            trace2::data_intmax("commit-graph", Some(self.r), key, count.into());
        }
        stop(&mut progress);
    }

    fn fill_oids_from_reachable(&mut self) {
        let r = self.r;
        let mut commits = OidSet::default();
        let mut progress = self.start_progress(tr!("Collecting referenced commits"), 0);
        get_main_ref_store(r).for_each_ref(&mut |ref_| {
            let oid = ref_.get_peeled_oid(r).unwrap_or(ref_.oid);
            let mut oi = ObjectInfo::new(WANT_TYPE);
            if r.objects().read_object_info(&oid, Some(&mut oi), 0).is_ok() && oi.type_ == ObjectType::Commit {
                commits.insert(oid);
            }
            display(&mut progress, commits.len() as u64);
            0
        });
        stop(&mut progress);
        self.fill_oids_from_commits(&commits);
    }

    fn fill_oids_from_packs(&mut self, pack_indexes: &StringList) -> i32 {
        let nr = pack_indexes.len();
        let title = trn!(
            nr as u64,
            "Finding commits for commit graph in {} pack",
            "Finding commits for commit graph in {} packs",
            nr
        );
        self.progress = self.start_progress(title, 0);
        self.progress_done = 0;
        let mut ret = 0;
        for name in pack_indexes.strings() {
            let Some(p) = PackedGit::add(self.r, name, true) else {
                ret = error!("error adding pack {}", b(name));
                break;
            };
            if !p.open_pack_index() {
                ret = error!("error opening index for {}", b(name));
                p.close();
                break;
            }
            p.for_each_object(ODB_FOR_EACH_OBJECT_PACK_ORDER, &mut |oid, pack, pos| {
                let mut oi = ObjectInfo::new(WANT_TYPE);
                if !pack.packed_object_info(None, pack.nth_packed_object_offset(pos), None, &mut oi) {
                    die!("unable to get type of object {}", oid);
                }
                self.add_packed_commit(oid, oi.type_);
                0
            });
            p.close();
        }
        stop(&mut self.progress);
        ret
    }

    fn fill_oids_from_commits(&mut self, commits: &OidSet) {
        for oid in commits.iter() {
            self.oids.append(*oid);
        }
    }

    fn fill_oids_from_all_packs(&mut self) {
        self.progress =
            self.start_progress(tr!("Finding commits for commit graph among packed objects"), self.approx_nr_objects);
        let opts = ForEachObjectOptions { flags: ODB_FOR_EACH_OBJECT_PACK_ORDER, ..Default::default() };
        for dir in self.r.objects().source().files().dirs() {
            let mut add = |oid: &ObjectId, oi: Option<&mut ObjectInfo>| {
                self.add_packed_commit(oid, oi.expect("requested").type_);
                0
            };
            dir.packed.for_each_object(Some(&ObjectInfo::new(WANT_TYPE)), &mut add, &opts);
        }
        if self.progress_done < self.approx_nr_objects {
            display(&mut self.progress, self.approx_nr_objects);
        }
        stop(&mut self.progress);
    }

    fn copy_oids_to_commits(&mut self) {
        let r = self.r;
        let replace = self.opts.split_flags == CommitGraphSplit::Replace;
        self.num_extra_edges = 0;
        let mut progress = self.start_progress(tr!("Finding extra edges in commit graph"), self.oids.len() as u64);
        self.oids.sort();
        let split = self.split();
        let mut i = 0;
        for oids in self.oids.oid.chunk_by(|a, b| a == b) {
            display(&mut progress, i + 1);
            i += oids.len() as u64;
            let Some(commit) = lookup_commit(r, &oids[0]) else { die!("unable to parse commit {}", oids[0]) };
            if split && !replace && commit_graph_position(commit) != COMMIT_NOT_FROM_GRAPH {
                continue;
            }
            if split && replace {
                commit.parse(r);
            } else {
                commit.parse_no_graph(r);
            }
            let num_parents = list_count(commit.parents()) as u32;
            if num_parents > 2 {
                self.num_extra_edges += num_parents - 1;
            }
            self.commits.push(commit);
        }
        stop(&mut progress);
    }

    fn write_file(&mut self) -> i32 {
        let (r, algo, split) = (self.r, self.r.hash_algo(), self.split());
        let graph_name = if split {
            [&self.dir[..], b"/info/commit-graphs/tmp_graph_XXXXXX"].concat()
        } else {
            get_commit_graph_filename(&self.dir)
        };
        if safe_create_leading_directories(Some(r), &graph_name).is_err() {
            return error!("unable to create leading directories of {}", b(&graph_name));
        }

        let mut lk = LockFile::new();
        let mut graph_layer = None; // when COMMIT_GRAPH_WRITE_SPLIT is non-zero
        let mut f = if split {
            lk.hold_mode(r, &get_commit_graph_chain_filename(&self.dir), LOCK_DIE_ON_ERROR, 0o444);
            let Some(layer) = mks_tempfile_sm(&graph_name, 0, 0o444) else {
                return error!("unable to create temporary graph layer");
            };
            if adjust_shared_perm(r, layer.path()) != 0 {
                return error!("unable to adjust shared permissions for '{}'", b(layer.path()));
            }
            let layer = graph_layer.insert(layer);
            Hashfile::new(algo, layer.fd(), layer.path())
        } else {
            lk.hold_mode(r, &graph_name, LOCK_DIE_ON_ERROR, 0o444);
            Hashfile::new(algo, lk.fd(), lk.path())
        };

        let nr = self.commits.len() as u64;
        let hashsz = algo.rawsz() as u64;
        let mut cf: ChunkWriter<WriteContext<'_>> = ChunkWriter::default();
        cf.add(GRAPH_CHUNKID_OIDFANOUT, GRAPH_FANOUT_SIZE as u64, write_graph_chunk_fanout);
        cf.add(GRAPH_CHUNKID_OIDLOOKUP, hashsz * nr, write_graph_chunk_oids);
        cf.add(GRAPH_CHUNKID_DATA, (hashsz + 16) * nr, write_graph_chunk_data);
        if self.write_generation_data {
            cf.add(GRAPH_CHUNKID_GENERATION_DATA, 4 * nr, write_graph_chunk_generation_data);
        }
        if self.num_generation_data_overflows != 0 {
            let size = 8 * u64::from(self.num_generation_data_overflows);
            cf.add(GRAPH_CHUNKID_GENERATION_DATA_OVERFLOW, size, write_graph_chunk_generation_data_overflow);
        }
        if self.num_extra_edges != 0 {
            cf.add(GRAPH_CHUNKID_EXTRAEDGES, 4 * u64::from(self.num_extra_edges), write_graph_chunk_extra_edges);
        }
        if self.changed_paths {
            cf.add(GRAPH_CHUNKID_BLOOMINDEXES, 4 * nr, write_graph_chunk_bloom_indexes);
            let size = BLOOMDATA_CHUNK_HEADER_SIZE as u64 + self.total_bloom_filter_data_size;
            cf.add(GRAPH_CHUNKID_BLOOMDATA, size, write_graph_chunk_bloom_data);
        }
        if self.num_commit_graphs_after > 1 {
            cf.add(GRAPH_CHUNKID_BASE, hashsz * (self.num_commit_graphs_after as u64 - 1), write_graph_chunk_base);
        }

        f.write_be32(GRAPH_SIGNATURE);
        f.write_u8(GRAPH_VERSION);
        f.write_u8(oid_version(algo));
        f.write_u8(cf.len() as u8);
        f.write_u8((self.num_commit_graphs_after - 1) as u8);

        let passes = cf.len();
        let title =
            trn!(passes as u64, "Writing out commit graph in {} pass", "Writing out commit graph in {} passes", passes);
        self.progress = self.start_progress(title, passes as u64 * nr);
        cf.write(&mut f, self);
        stop(&mut self.progress);

        let after = self.num_commit_graphs_after;
        if split && self.base_graph_name.is_some() && after > 1 {
            let base = self.new_base_graph.as_ref().expect("the base has a name");
            let new_base_hash = base.oid.to_string().into_bytes();
            self.commit_graph_filenames_after[after - 2] = get_split_graph_filename(&base.dir, &new_base_hash);
            self.commit_graph_hash_after[after - 2] = new_base_hash;
        }

        commit_graph_close(r.objects());
        let (file_hash, _) = f.finalize(FSYNC_COMPONENT_COMMIT_GRAPH, CSUM_HASH_IN_STREAM | CSUM_FSYNC);

        if let Some(mut graph_layer) = graph_layer {
            if let Some(base_graph_name) = &self.base_graph_name {
                let dest = &self.commit_graph_filenames_after[after.saturating_sub(2)];
                if base_graph_name != dest && rename(base_graph_name, dest) != 0 {
                    return error!("failed to rename base commit-graph file");
                }
            } else {
                unlink(&get_commit_graph_filename(&self.dir));
            }

            let hash = file_hash.to_string().into_bytes();
            let final_graph_name = get_split_graph_filename(&self.dir, &hash);
            self.commit_graph_hash_after[after - 1] = hash;
            let renamed = graph_layer.rename(&final_graph_name);
            self.commit_graph_filenames_after[after - 1] = final_graph_name;

            let chainf = lk.fdopen();
            for hash in &self.commit_graph_hash_after {
                chainf.write(hash);
                chainf.putc(b'\n');
            }
            if !renamed {
                return error!("failed to rename temporary commit-graph file");
            }
        }
        lk.commit();
        0
    }

    fn split_graph_merge_strategy(&mut self, graph_to_merge: Option<&Rc<CommitGraph>>) {
        let split_flags = self.opts.split_flags;
        let max_commits = self.opts.max_commits as u32;
        let size_mult = match self.opts.size_multiple {
            0 => 2,
            // As the conversion to size_t
            n => n as i64 as u64,
        };
        let before = self.num_commit_graphs_before;
        let mut g = graph_to_merge;
        let mut num_commits = self.commits.len() as u32;
        let mut after = if split_flags == CommitGraphSplit::Replace { 1 } else { before + 1 };

        if split_flags == CommitGraphSplit::Unspecified {
            while let Some(top) = g {
                let Some(limit) = size_mult.checked_mul(num_commits.into()) else {
                    die!("size_t overflow: {} * {}", size_mult, num_commits);
                };
                if u64::from(top.num_commits) > limit && !(max_commits != 0 && num_commits > max_commits)
                    || top.dir != self.dir
                {
                    break;
                }
                num_commits = num_commits
                    .checked_add(top.num_commits)
                    .unwrap_or_else(|| die!("cannot merge graphs with {}, {} commits", num_commits, top.num_commits));
                g = top.base_graph.as_ref();
                after -= 1;
            }
        }
        if split_flags != CommitGraphSplit::Replace {
            self.new_base_graph = g.cloned();
        }
        if after == 2 {
            let g = g.expect("one layer is kept");
            if g.filename == get_commit_graph_filename(&g.dir) && g.dir != self.dir {
                after = 1;
                self.new_base_graph = None;
            }
        }
        self.num_commit_graphs_after = after;
        self.commit_graph_filenames_after = self.commit_graph_filenames_before.iter().take(after).cloned().collect();
        self.commit_graph_filenames_after.resize(after, Vec::new());
        self.commit_graph_hash_after = vec![Vec::new(); after];

        for (i, g) in (0..before).rev().zip(layers(graph_to_merge)) {
            if i < after {
                self.commit_graph_hash_after[i] = g.oid.to_string().into_bytes();
            }
            // If the topmost remaining layer has generation data chunk, the
            // resultant layer also has generation data chunk.
            if i + 2 == after {
                self.write_generation_data = g.chunk_generation_data.is_some();
            }
        }
    }

    fn merge_commit_graph(&mut self, g: &CommitGraph) {
        if self.commits.len() as u64 + u64::from(g.num_commits) > u64::from(u32::MAX) {
            die!(
                "cannot merge graph {}, too many commits: {}",
                g.oid,
                self.commits.len() as u64 + u64::from(g.num_commits)
            );
        }
        for i in 0..g.num_commits {
            display(&mut self.progress, u64::from(i) + 1);
            // only add commits if they still exist in the repo
            self.commits.extend(lookup_commit_reference_gently(self.r, &g.nth_oid(i), true));
        }
    }

    fn sort_and_scan_merged_commits(&mut self) {
        self.progress = self.start_progress(tr!("Scanning merged commits"), self.commits.len() as u64);
        self.commits.sort_unstable_by_key(|c| c.object.oid);
        self.num_extra_edges = 0;
        let (progress, num_extra_edges) = (&mut self.progress, &mut self.num_extra_edges);
        let (mut i, mut last) = (0, None);
        self.commits.retain(|c| {
            i += 1;
            display(progress, i);
            // Silently ignore duplicates. These were likely created due to a
            // commit appearing in multiple layers of the chain, which is
            // unexpected but not invalid. We should make sure there is a
            // unique copy in the new layer.
            if last.replace(c.object.oid) == Some(c.object.oid) {
                return false;
            }
            let num_parents = list_count(c.parents()) as u32;
            if num_parents > 2 {
                *num_extra_edges += num_parents - 1;
            }
            true
        });
        stop(&mut self.progress);
    }

    fn merge_commit_graphs(&mut self, g: Option<&Rc<CommitGraph>>) {
        let mut current_graph_number = self.num_commit_graphs_before;
        let mut g = g;
        while let Some(top) = g.filter(|_| current_graph_number >= self.num_commit_graphs_after) {
            current_graph_number -= 1;
            self.progress = self.start_progress(tr!("Merging commit-graph"), 0);
            self.merge_commit_graph(top);
            stop(&mut self.progress);
            g = top.base_graph.as_ref();
        }
        if let Some(g) = g {
            self.new_num_commits_in_base = g.num_commits + g.num_commits_in_base;
            self.new_base_graph = Some(g.clone());
        }
        self.base_graph_name = self.new_base_graph.as_ref().map(|g| g.filename.clone());
        self.sort_and_scan_merged_commits();
    }

    fn mark_commit_graphs(&self) {
        let now = now();
        for name in self.commit_graph_filenames_before.iter().skip(self.num_commit_graphs_after - 1) {
            if let Some(st) = stat(name) {
                let times = libc::utimbuf { actime: st.st_atime, modtime: now };
                // SAFETY: the path is NUL-terminated and `times` is valid.
                unsafe { libc::utime(cstr(name).as_ptr(), &times) };
            }
        }
    }

    fn expire_commit_graphs(&mut self) {
        let expire_time = if self.opts.expire_time != 0 { self.opts.expire_time } else { now() as u64 };
        if !self.split() {
            unlink(&get_commit_graph_chain_filename(&self.dir));
            self.commit_graph_filenames_after.clear();
        }
        let path = [&self.dir[..], b"/info/commit-graphs"].concat();
        for de in read_dir(&path).into_iter().flatten() {
            let path = [&path[..], b"/", &de.name].concat();
            if stat(&path).is_some_and(|st| st.st_mtime as u64 <= expire_time)
                && path.ends_with(b".graph")
                && !self.commit_graph_filenames_after.contains(&path)
            {
                unlink(&path);
            }
        }
    }

    fn write(&mut self, g: Option<&Rc<CommitGraph>>) -> i32 {
        let opts = self.opts;
        let replace = self.split() && opts.split_flags == CommitGraphSplit::Replace;
        if opts.flags & COMMIT_GRAPH_WRITE_APPEND != 0
            && let Some(g) = g
        {
            (0..g.num_commits).for_each(|i| self.oids.append(g.nth_oid(i)));
        }
        if let Some(pack_indexes) = opts.pack_indexes {
            self.order_by_pack = true;
            let res = self.fill_oids_from_packs(pack_indexes);
            if res != 0 {
                return res;
            }
        } else if let Some(commits) = opts.commits {
            self.fill_oids_from_commits(commits);
        } else if opts.flags & COMMIT_GRAPH_WRITE_REACHABLE != 0 {
            self.fill_oids_from_reachable();
        } else {
            self.order_by_pack = true;
            self.fill_oids_from_all_packs();
        }

        self.close_reachable();
        self.copy_oids_to_commits();
        if self.commits.len() >= GRAPH_EDGE_LAST_MASK as usize {
            return error!("too many commits to write graph");
        }
        if self.commits.is_empty() && !replace {
            return 0;
        }
        if self.split() {
            self.split_graph_merge_strategy(g);
            if !replace {
                self.merge_commit_graphs(g);
            }
        } else {
            self.num_commit_graphs_after = 1;
        }

        self.trust_generation_numbers = validate_mixed_generation_chain(g);
        self.compute_topological_levels();
        if self.write_generation_data {
            self.compute_generation_numbers();
        }
        if self.changed_paths {
            self.compute_bloom_filters();
        }
        let res = self.write_file();
        if self.changed_paths {
            deinit_bloom_filters();
        }
        if self.split() {
            self.mark_commit_graphs();
        }
        self.expire_commit_graphs();
        res
    }
}

/// The `commit_graph_write*` methods return zero on success
/// and a negative value on failure. Note that if the repository
/// is not compatible with the commit-graph feature, then the
/// methods will return 0 without writing a commit-graph.
///
/// The object directory `dir` may be given as a relative path; it is
/// canonicalized internally so that it compares equal to the directory of
/// graphs that have already been loaded.
pub fn commit_graph_write(r: &'static Repository, dir: &[u8], opts: &CommitGraphWriteOptions<'_>) -> i32 {
    let reachable = opts.flags & COMMIT_GRAPH_WRITE_REACHABLE != 0;
    if [opts.pack_indexes.is_some(), opts.commits.is_some(), reachable].iter().filter(|&&set| set).count() > 1 {
        BUG!("attempting to write commit-graph with mutually incompatible options");
    }
    let (core_commit_graph, changed_paths_version) = {
        let settings = r.settings();
        (settings.core_commit_graph, settings.commit_graph_changed_paths_version)
    };
    if !core_commit_graph {
        warning!("attempting to write a commit-graph, but 'core.commitGraph' is disabled");
        return 0;
    }
    if !commit_graph_compatible(r) {
        return 0;
    }
    if !(-1..=2).contains(&changed_paths_version) {
        warning!(
            "attempting to write a commit-graph, but 'commitGraph.changedPathsVersion' ({}) is not supported",
            changed_paths_version
        );
        return 0;
    }

    let mut settings = BloomFilterSettings::default();
    let mut hash_version = changed_paths_version;
    let from_env = |name: &str, value: &mut u32| *value = git_env_ulong(name, (*value).into()) as u32;
    from_env("GIT_TEST_BLOOM_SETTINGS_BITS_PER_ENTRY", &mut settings.bits_per_entry);
    from_env("GIT_TEST_BLOOM_SETTINGS_NUM_HASHES", &mut settings.num_hashes);
    from_env("GIT_TEST_BLOOM_SETTINGS_MAX_CHANGED_PATHS", &mut settings.max_changed_paths);

    TOPO_LEVELS.with_borrow_mut(CommitSlab::clear);
    let g = prepare_commit_graph(r);
    layers(g.as_ref()).for_each(|g| g.topo_levels.set(true));

    let mut changed_paths = opts.flags & COMMIT_GRAPH_WRITE_BLOOM_FILTERS != 0;
    if opts.flags & COMMIT_GRAPH_NO_WRITE_BLOOM_FILTERS == 0
        && let Some(existing) = g.as_ref().and_then(|g| g.bloom.borrow().as_ref().map(|bloom| bloom.settings))
    {
        // We have changed-paths already. Keep them in the next graph
        changed_paths = true;
        settings = existing;
        // don't propagate the hash_version unless unspecified
        if hash_version == -1 {
            hash_version = existing.hash_version as i32;
        }
    }
    settings.hash_version = if hash_version == 2 { 2 } else { 1 };

    let mut commit_graph_filenames_before = Vec::new();
    if opts.flags & COMMIT_GRAPH_WRITE_SPLIT != 0 {
        commit_graph_filenames_before.extend(layers(g.as_ref()).map(|g| g.filename.clone()));
        commit_graph_filenames_before.reverse();
    }

    let res = WriteContext {
        r,
        dir: absolute_path(dir),
        oids: OidArray::default(),
        commits: Vec::new(),
        num_extra_edges: 0,
        num_generation_data_overflows: 0,
        approx_nr_objects: r.objects().count_objects(ODB_COUNT_OBJECTS_APPROXIMATE).unwrap_or(0),
        progress: None,
        progress_done: 0,
        progress_cnt: 0,
        base_graph_name: None,
        num_commit_graphs_before: commit_graph_filenames_before.len(),
        num_commit_graphs_after: 0,
        commit_graph_filenames_before,
        commit_graph_filenames_after: Vec::new(),
        commit_graph_hash_after: Vec::new(),
        new_num_commits_in_base: 0,
        new_base_graph: None,
        changed_paths,
        order_by_pack: false,
        write_generation_data: get_configured_generation_version(r) == 2,
        trust_generation_numbers: false,
        opts,
        total_bloom_filter_data_size: 0,
        bloom_settings: settings,
        count_bloom_filter_computed: 0,
        count_bloom_filter_not_computed: 0,
        count_bloom_filter_trunc_empty: 0,
        count_bloom_filter_trunc_large: 0,
        count_bloom_filter_upgraded: 0,
    }
    .write(g.as_ref());

    TOPO_LEVELS.with_borrow_mut(CommitSlab::clear);
    layers(r.objects().commit_graph.borrow().as_ref()).for_each(|g| g.topo_levels.set(false));
    res
}

pub const COMMIT_GRAPH_VERIFY_SHALLOW: u32 = 1 << 0;
pub const COMMIT_GRAPH_VERIFY_PROGRESS: u32 = 1 << 1;

const VERIFY_COMMIT_GRAPH_ERROR_HASH: u32 = 2;
static VERIFY_COMMIT_GRAPH_ERROR: AtomicU32 = AtomicU32::new(0);

macro_rules! graph_report {
    ($($arg:tt)*) => {{
        VERIFY_COMMIT_GRAPH_ERROR.store(1, Relaxed);
        eprintf!("{}\n", tr!($($arg)*));
    }};
}

fn verify_one_commit_graph(g: &CommitGraph, progress: &mut Option<Progress>, seen: &mut u64) -> u32 {
    let r = g.repo;
    if !hashfile_checksum_valid(g.hash_algo, &g.map) {
        graph_report!("the commit-graph file has incorrect checksum and is likely corrupt");
        VERIFY_COMMIT_GRAPH_ERROR.store(VERIFY_COMMIT_GRAPH_ERROR_HASH, Relaxed);
    }

    let mut cur_fanout_pos = 0;
    let check_fanout = |pos: u32, nr: u32| {
        let fanout_value = get_be32(&g.map, g.chunk_oid_fanout.start + 4 * pos as usize);
        if nr != fanout_value {
            graph_report!("commit-graph has incorrect fanout value: fanout[{}] = {} != {}", pos, fanout_value, nr);
        }
    };
    let mut prev_oid = None;
    for i in 0..g.num_commits {
        let cur_oid = g.nth_oid(i);
        if let Some(prev_oid) = prev_oid.replace(cur_oid).filter(|prev| *prev >= cur_oid) {
            graph_report!("commit-graph has incorrect OID order: {} then {}", prev_oid, cur_oid);
        }
        while u32::from(cur_oid.raw()[0]) > cur_fanout_pos {
            check_fanout(cur_fanout_pos, i);
            cur_fanout_pos += 1;
        }
        if !lookup_commit(r, &cur_oid).is_some_and(|graph_commit| g.parse_commit(graph_commit)) {
            graph_report!("failed to parse commit {} from commit-graph", cur_oid);
        }
    }
    (cur_fanout_pos..256).for_each(|pos| check_fanout(pos, g.num_commits));

    let error = VERIFY_COMMIT_GRAPH_ERROR.load(Relaxed);
    if error & !VERIFY_COMMIT_GRAPH_ERROR_HASH != 0 {
        return error;
    }

    let (mut seen_gen_zero, mut seen_gen_non_zero) = (None, None);
    for i in 0..g.num_commits {
        *seen += 1;
        display(progress, *seen);
        let cur_oid = g.nth_oid(i);
        let graph_commit = lookup_commit(r, &cur_oid).expect("found above");
        let odb_commit = r.parsed_objects.create(|a| a.alloc_commit_node(&cur_oid).obj());
        let odb_commit = odb_commit.as_commit().expect("new commit");
        if odb_commit.parse_internal(r, false, false) != 0 {
            graph_report!("failed to parse commit {} from object database for commit-graph", cur_oid);
            continue;
        }

        let Some(graph_tree) = g.commit_tree(graph_commit).map(|t| t.object.oid) else {
            graph_report!("root tree OID for commit {} in commit-graph is not that of a tree", cur_oid);
            continue;
        };
        let odb_tree = odb_commit.tree_oid(r).expect("the commit is parsed");
        if graph_tree != odb_tree {
            graph_report!("root tree OID for commit {} in commit-graph is {} != {}", cur_oid, graph_tree, odb_tree);
        }

        let mut max_generation = 0;
        let mut odb_parents = list_iter(odb_commit.parents());
        for graph_parent in list_iter(graph_commit.parents()) {
            let Some(odb_parent) = odb_parents.next() else {
                graph_report!("commit-graph parent list for commit {} is too long", cur_oid);
                break;
            };
            // parse parent in case it is in a base graph
            g.parse_commit(graph_parent);
            if graph_parent.object.oid != odb_parent.object.oid {
                graph_report!(
                    "commit-graph parent for {} is {} != {}",
                    cur_oid,
                    graph_parent.object.oid,
                    odb_parent.object.oid
                );
            }
            max_generation = max_generation.max(commit_graph_generation_from_graph(graph_parent));
        }
        if odb_parents.next().is_some() {
            graph_report!("commit-graph parent list for commit {} terminates early", cur_oid);
        }

        if commit_graph_generation_from_graph(graph_commit) != 0 {
            seen_gen_non_zero = Some(cur_oid);
        } else {
            seen_gen_zero = Some(cur_oid);
        }
        if seen_gen_zero.is_some() {
            continue;
        }

        // If we are using topological level and one of our parents has
        // generation GENERATION_NUMBER_V1_MAX, then our generation is
        // also GENERATION_NUMBER_V1_MAX. Decrement to avoid extra logic
        // in the following condition.
        if !g.read_generation_data.get() && max_generation == GENERATION_NUMBER_V1_MAX {
            max_generation -= 1;
        }
        let generation = commit_graph_generation(graph_commit);
        if generation < max_generation.wrapping_add(1) {
            graph_report!(
                "commit-graph generation for commit {} is {} < {}",
                cur_oid,
                generation,
                max_generation.wrapping_add(1)
            );
        }
        if graph_commit.date() != odb_commit.date() {
            graph_report!(
                "commit date for commit {} in commit-graph is {} != {}",
                cur_oid,
                graph_commit.date(),
                odb_commit.date()
            );
        }
    }
    if let (Some(zero), Some(non_zero)) = (seen_gen_zero, seen_gen_non_zero) {
        graph_report!(
            "commit-graph has both zero and non-zero generations (e.g., commits '{}' and '{}')",
            zero,
            non_zero
        );
    }
    VERIFY_COMMIT_GRAPH_ERROR.load(Relaxed)
}

/// `commit_graph_verify()`: nonzero reports errors, which have been printed.
pub fn commit_graph_verify(g: Option<&Rc<CommitGraph>>, flags: u32) -> i32 {
    let Some(top) = g else {
        graph_report!("no commit-graph file loaded");
        return 1;
    };
    let shallow = flags & COMMIT_GRAPH_VERIFY_SHALLOW != 0;
    let mut progress = (flags & COMMIT_GRAPH_VERIFY_PROGRESS != 0).then(|| {
        let base = if shallow { 0 } else { top.num_commits_in_base };
        start_progress(top.repo, tr!("Verifying commits in commit graph"), u64::from(top.num_commits) + u64::from(base))
    });
    let mut seen = 0;
    let layers = layers(g).take(if shallow { 1 } else { usize::MAX });
    let error = layers.fold(0, |error, g| error | verify_one_commit_graph(g, &mut progress, &mut seen));
    stop(&mut progress);
    error as i32
}

/// Disable further use of the commit graph in this process when parsing a
/// commit.
pub fn disable_commit_graph(r: &'static Repository) {
    r.commit_graph_disabled.set(true);
}

#[cfg(kani)]
mod proofs {
    use super::*;
    use crate::proofs::{may_die, reporting};

    /// The smallest file has 1100 bytes; this one has room for chunks of any size up to its hash.
    const SIZE: usize = 1160;
    const RAW: usize = 20;

    /// What I03 shows for `read_table_of_contents()`: the chunks are in front of the hash of the file. Each is asked for once.
    fn any_chunk(_: &ChunkFile, _: u32) -> Option<Range<usize>> {
        let (start, end): (usize, usize) = (kani::any(), kani::any());
        kani::assume(start <= end && end <= SIZE - RAW);
        kani::any::<bool>().then_some(start..end)
    }

    fn any_contents(_: &[u8], _: HashAlgo, _: usize, _: usize, _: u64) -> Option<ChunkFile> {
        kani::any::<bool>().then(ChunkFile::default)
    }

    /// What `read_oid_fanout()` checks first; the values are those of I02.
    fn any_fanout(fanout: &[u8]) -> bool {
        fanout.len() == GRAPH_FANOUT_SIZE && kani::any()
    }

    // Only lengths and read positions matter. The zero-filled vectors supply real slices;
    // each read returns an independent arbitrary word after checking its entire range.
    fn chunk_bytes() -> Vec<u8> {
        let len: usize = kani::any_where(|&n| n <= isize::MAX as usize);
        vec![0; len]
    }

    fn word(chunk: &[u8], at: usize) -> u32 {
        assert!(at + 4 <= chunk.len(), "word in chunk");
        kani::any()
    }

    fn wide_word(chunk: &[u8], at: usize) -> u64 {
        assert!(at + 8 <= chunk.len(), "wide word in chunk");
        kani::cover!(at == 16 && chunk.len() == 24, "third overflow word");
        kani::any()
    }

    may_die! {
        #[kani::unwind(6)]
        #[kani::stub(crate::chunk_format::ChunkFile::chunk, any_chunk)]
        #[kani::stub(crate::chunk_format::ChunkFile::read_table_of_contents, any_contents)]
        #[kani::stub(read_oid_fanout, any_fanout)]
        fn i03_graph_layout() {
            let map: [u8; SIZE] = kani::any();
            let got = read_layout(&map, HashAlgo::Sha1, || (kani::any(), kani::any()));
            if let Some(g) = &got {
                let pos: u32 = kani::any();
                if pos < g.num_commits {
                    let at = pos as usize;
                    assert!((at + 1) * RAW <= g.chunk_oid_lookup.len(), "the name of the commit");
                    assert!((at + 1) * graph_data_width(HashAlgo::Sha1) <= g.chunk_commit_data.len(), "the data of the commit");
                    commit_fields(&map[g.chunk_commit_data.clone()], HashAlgo::Sha1, pos);
                    assert!(g.chunk_generation_data.as_ref().is_none_or(|c| 4 * (at + 1) <= c.len()), "its generation");
                    if let Some(bloom) = &g.bloom {
                        assert!(4 * (at + 1) <= bloom.indexes.len(), "its filter");
                    }
                }
                assert!(g.bloom.as_ref().is_none_or(|bloom| bloom.data.len() >= BLOOMDATA_CHUNK_HEADER_SIZE), "header of the filters");
                kani::cover!(pos == 2 && g.num_commits == 3 && g.bloom.is_some(), "a commit");
            }
            kani::cover!(got.is_none(), "refused");
            kani::cover!(true, "the end is reached");
        }

        /// Any chunks with a place for each of the commits, as the layout has them.
        #[kani::unwind(6)]
        #[kani::stub(get_be32, word)]
        #[kani::stub(get_be64, wide_word)]
        fn i03_graph_generation() {
            let pos: u32 = kani::any();
            let data = chunk_bytes();
            kani::assume((pos as usize) < data.len() / 4);
            let bytes = chunk_bytes();
            let overflow = kani::any::<bool>().then_some(bytes.as_slice());
            // A date has 34 bits in the file.
            let date: u64 = kani::any_where(|&date| date < 1 << 34);
            let got = corrected_date(date, &data, overflow, pos);
            kani::cover!(got > 1 << 40, "from the second chunk");
            kani::cover!(true, "the end is reached");
        }
    }

    #[kani::proof]
    fn i03_graph_position_in_layer() {
        let (pos, num, base): (u32, u32, u32) = (kani::any(), kani::any(), kani::any());
        // The search for the layer ends at the first one with this, and the lowest has no base.
        kani::assume(pos >= base);
        let got = position_in_layer(pos, num, base);
        assert!(got.is_none_or(|at| at < num && base + at == pos), "a commit of the layer");
        assert!(got.is_some() || pos - base >= num, "all of them");
        kani::cover!(got.is_some_and(|at| at > 0), "a position");
        kani::cover!(got.is_none(), "refused");
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::stub(get_be32, word)]
    #[kani::unwind(6)]
    fn i03_graph_extra_edges() {
        let edges = chunk_bytes();
        let len = edges.len();
        let pos: usize = kani::any();
        let got = extra_edge(&edges, pos);
        assert!(got.is_some() == (pos < len / 4), "exactly those that are there");
        kani::cover!(got.is_some() && pos == 2 && len == 12, "third edge");
        kani::cover!(got.is_some() && len == isize::MAX as usize, "largest slice");
        kani::cover!(true, "the end is reached");
    }

    /// What I02 shows for `objects_of_fanout()`.
    fn any_values(_: &[u8]) -> Result<u32, usize> {
        kani::any::<Option<u32>>().ok_or(kani::any_where(|&i| 0 < i && i < 256))
    }

    reporting! {
        #[kani::unwind(5)]
        #[kani::stub(crate::hash_lookup::objects_of_fanout, any_values)]
        fn i03_graph_fanout() {
            let bytes: [u8; 1028] = kani::any();
            let len: usize = kani::any_where(|&len| len <= 1028);
            let got = read_oid_fanout(&bytes[..len]);
            // Not in one expression each, since the compiler makes two of them, and one cannot be met.
            if got {
                assert!(len == 1024, "the size");
                kani::cover!(true, "accepted");
            } else {
                kani::cover!(len == 1024, "refused");
            }
            kani::cover!(true, "the end is reached");
        }
    }
}
