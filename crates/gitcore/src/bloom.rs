//! Bloom filters of the paths that commits change. Ported from bloom.c.

use crate::alloc::{CommitRef, TreeRef};
use crate::bswap::get_be32;
use crate::commit_graph::{CommitGraph, repo_find_commit_pos_in_graph};
use crate::commit_slab::CommitSlab;
use crate::diff::{DiffOptions, diff_setup_done, diffcore_std};
use crate::object::s_isdir;
use crate::parse::git_env_bool;
use crate::repository::Repository;
use crate::tree::lookup_tree;
use crate::tree_diff::diff_tree_oid;
use crate::tree_walk::TreeDesc;
use crate::usage::b;
use std::cell::RefCell;
use std::collections::HashSet;
use std::ops::Range;
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BloomFilterSettings {
    /// The version of the hashing technique being used. The newest version is 2,
    /// which is the seeded murmur3 hashing technique implemented here. Bloom
    /// filters of version 1 were created with prior versions of Git, which had a
    /// bug in the implementation of the hash function.
    pub hash_version: u32,
    /// The number of times a path is hashed, i.e. the number of bit positions
    /// that cumulatively determine whether a path is present in the filter.
    pub num_hashes: u32,
    /// The minimum number of bits per entry in the Bloom filter. If the filter
    /// contains 'n' entries, then filter size is the minimum number of 8-bit
    /// words that contain n*b bits.
    pub bits_per_entry: u32,
    /// The maximum number of changed paths per commit before declaring a Bloom
    /// filter to be too-large. Not written to the commit-graph file.
    pub max_changed_paths: u32,
}

pub const DEFAULT_BLOOM_MAX_CHANGES: u32 = 512;

impl Default for BloomFilterSettings {
    fn default() -> Self {
        BloomFilterSettings {
            hash_version: 1,
            num_hashes: 7,
            bits_per_entry: 10,
            max_changed_paths: DEFAULT_BLOOM_MAX_CHANGES,
        }
    }
}

const BITS_PER_WORD: u64 = 8;
pub const BLOOMDATA_CHUNK_HEADER_SIZE: usize = 12;

#[derive(Clone)]
enum BloomData {
    Graph(Rc<CommitGraph>, Range<usize>),
    Owned(Rc<[u8]>),
}

/// `struct bloom_filter`: a data segment to use when testing hash values.
#[derive(Clone)]
pub struct BloomFilter {
    data: BloomData,
    pub version: u32,
}

impl BloomFilter {
    /// `filter->data` with its length, `filter->len`.
    pub fn data(&self) -> &[u8] {
        match &self.data {
            BloomData::Graph(g, range) => &g.data()[range.clone()],
            BloomData::Owned(data) => data,
        }
    }

    /// `bloom_filter_contains()`: `None` if the filter is empty, which tells
    /// nothing.
    pub fn contains(&self, key: &BloomKey) -> Option<bool> {
        let data = self.data();
        let bits = data.len() as u64 * BITS_PER_WORD;
        (bits != 0).then(|| {
            key.0.iter().all(|&hash| {
                let hash_mod = u64::from(hash) % bits;
                data[(hash_mod / BITS_PER_WORD) as usize] & get_bitmask(hash_mod) != 0
            })
        })
    }

    /// `bloom_filter_contains_vec()`: whether all keys are present.
    pub fn contains_vec(&self, keys: &[BloomKey]) -> Option<bool> {
        for key in keys {
            match self.contains(key) {
                Some(true) => {}
                other => return other,
            }
        }
        Some(true)
    }
}

/// `struct bloom_key`: the hash values for a given string, which can be reused to
/// test all filters with the same settings.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct BloomKey(pub Vec<u32>);

fn get_bitmask(pos: u64) -> u8 {
    1 << (pos & (BITS_PER_WORD - 1))
}

thread_local! {
    /// `None` unless initialized.
    static BLOOM_FILTERS: RefCell<Option<CommitSlab<Option<BloomFilter>>>> = const { RefCell::new(None) };
}

pub fn init_bloom_filters() {
    BLOOM_FILTERS.with_borrow_mut(|slab| _ = slab.get_or_insert_with(CommitSlab::new));
}

pub fn deinit_bloom_filters() {
    BLOOM_FILTERS.set(None);
}

fn check_bloom_offset(g: &CommitGraph, chunk_size: usize, pos: u32, offset: u32) -> bool {
    // Note that we allow offsets equal to the data size, which would set
    // our pointers at one past the end of the chunk memory. This is
    // necessary because the on-disk index points to the end of the
    // entries (so we can compute size by comparing adjacent ones). And
    // naturally the final entry's end is one-past-the-end of the chunk.
    if offset as usize <= chunk_size - BLOOMDATA_CHUNK_HEADER_SIZE {
        return true;
    }
    warning!(
        "ignoring out-of-range offset ({}) for changed-path filter at pos {} of {} (chunk size: {})",
        offset,
        pos,
        b(&g.filename),
        chunk_size
    );
    false
}

/// `load_bloom_filter_from_graph()`: the filter may be empty, which means that it
/// has not been computed.
pub fn load_bloom_filter_from_graph(g: &Rc<CommitGraph>, graph_pos: u32) -> Option<BloomFilter> {
    let mut g = g;
    while graph_pos < g.num_commits_in_base {
        g = g.base_graph.as_ref().expect("the graph has a base");
    }
    // The commit graph commit 'c' lives in doesn't carry Bloom filters.
    let bloom = g.bloom.borrow();
    let bloom = bloom.as_ref()?;
    let lex_pos = graph_pos - g.num_commits_in_base;
    let index = |pos: u32| get_be32(&g.data()[bloom.indexes.clone()], 4 * pos as usize);
    let end_index = index(lex_pos);
    let start_index = if lex_pos > 0 { index(lex_pos - 1) } else { 0 };
    let size = bloom.data.len();
    if !check_bloom_offset(g, size, lex_pos, end_index)
        || !check_bloom_offset(g, size, lex_pos.wrapping_sub(1), start_index)
    {
        return None;
    }
    if end_index < start_index {
        warning!(
            "ignoring decreasing changed-path index offsets ({} > {}) for positions {} and {} of {}",
            start_index,
            end_index,
            lex_pos - 1,
            lex_pos,
            b(&g.filename)
        );
        return None;
    }
    let start = bloom.data.start + BLOOMDATA_CHUNK_HEADER_SIZE;
    let range = start + start_index as usize..start + end_index as usize;
    Some(BloomFilter { data: BloomData::Graph(g.clone(), range), version: bloom.settings.hash_version })
}

/// Calculate the murmur3 32-bit hash value for the given data using the given
/// seed. Produces a uniformly distributed hash value. Not considered to be
/// cryptographically secure. Implemented as described in
/// <https://en.wikipedia.org/wiki/MurmurHash#Algorithm>. `widen` makes a word of a
/// byte.
fn murmur3_seeded(mut seed: u32, data: &[u8], widen: fn(u8) -> u32) -> u32 {
    const C1: u32 = 0xcc9e_2d51;
    const C2: u32 = 0x1b87_3593;
    const R1: u32 = 15;
    const R2: u32 = 13;
    const M: u32 = 5;
    const N: u32 = 0xe654_6b64;

    let (words, tail) = data.as_chunks::<4>();
    for word in words {
        let k = widen(word[0]) | widen(word[1]) << 8 | widen(word[2]) << 16 | widen(word[3]) << 24;
        let k = k.wrapping_mul(C1).rotate_left(R1).wrapping_mul(C2);
        seed = (seed ^ k).rotate_left(R2).wrapping_mul(M).wrapping_add(N);
    }
    if !tail.is_empty() {
        let k = tail.iter().enumerate().fold(0, |k, (i, &c)| k ^ widen(c) << (8 * i));
        seed ^= k.wrapping_mul(C1).rotate_left(R1).wrapping_mul(C2);
    }

    seed ^= data.len() as u32;
    seed ^= seed >> 16;
    seed = seed.wrapping_mul(0x85eb_ca6b);
    seed ^= seed >> 13;
    seed = seed.wrapping_mul(0xc2b2_ae35);
    seed ^ seed >> 16
}

fn murmur3_seeded_v2(seed: u32, data: &[u8]) -> u32 {
    murmur3_seeded(seed, data, u32::from)
}

/// The characters of version 1 are signed or not, depending on the platform,
/// which was not intended.
fn murmur3_seeded_v1(seed: u32, data: &[u8]) -> u32 {
    murmur3_seeded(seed, data, |c| i32::from(c as libc::c_char) as u32)
}

pub fn test_bloom_murmur3_seeded(seed: u32, data: &[u8], version: i32) -> u32 {
    match version {
        2 => murmur3_seeded_v2(seed, data),
        1 => murmur3_seeded_v1(seed, data),
        _ => BUG!("unexpected bloom version: {}", version),
    }
}

impl BloomKey {
    /// `bloom_key_fill()`
    pub fn new(data: &[u8], settings: &BloomFilterSettings) -> BloomKey {
        const SEED0: u32 = 0x293a_e76f;
        const SEED1: u32 = 0x7e64_6e2c;
        let murmur3 = if settings.hash_version == 2 { murmur3_seeded_v2 } else { murmur3_seeded_v1 };
        let (hash0, hash1) = (murmur3(SEED0, data), murmur3(SEED1, data));
        BloomKey((0..settings.num_hashes).map(|i| hash0.wrapping_add(i.wrapping_mul(hash1))).collect())
    }
}

/// `add_key_to_filter()`
pub fn add_key_to_filter(key: &BloomKey, data: &mut [u8]) {
    let bits = data.len() as u64 * BITS_PER_WORD;
    for &hash in &key.0 {
        let hash_mod = u64::from(hash) % bits;
        data[(hash_mod / BITS_PER_WORD) as usize] |= get_bitmask(hash_mod);
    }
}

/// `bloom_keyvec_new()`: keys for the path and its leading directories, in
/// reverse order of specificity: for "a/b/c" those of "a/b/c", "a/b" and "a".
pub fn bloom_keyvec_new(path: &[u8], settings: &BloomFilterSettings) -> Vec<BloomKey> {
    let ends = (1..path.len()).rev().filter(|&i| path[i] == b'/');
    std::iter::once(path.len()).chain(ends).map(|end| BloomKey::new(&path[..end], settings)).collect()
}

const VISITED: u32 = 1 << 21;
const HIGH_BITS: u32 = 1 << 22;

fn has_entries_with_high_bit(r: &'static Repository, t: TreeRef) -> bool {
    if t.parse(r) != 0 {
        return true;
    }
    if !t.object.has(VISITED) {
        let buffer = t.buffer().expect("the tree is parsed");
        let mut desc = TreeDesc::new(t.object.oid.algo(), &buffer);
        while let Some(entry) = desc.next_entry() {
            if !entry.path.is_ascii()
                || s_isdir(entry.mode)
                    && lookup_tree(r, &entry.oid).is_some_and(|sub| has_entries_with_high_bit(r, sub))
            {
                t.object.set_flags(HIGH_BITS);
                break;
            }
        }
        t.object.set_flags(VISITED);
    }
    t.object.has(HIGH_BITS)
}

fn commit_tree_has_high_bit_paths(r: &'static Repository, c: CommitRef) -> bool {
    c.parse(r) != 0 || c.tree(r).is_none_or(|t| has_entries_with_high_bit(r, t))
}

/// `upgrade_filter()`: whether the filter is the same with another version.
fn can_upgrade_filter(r: &'static Repository, c: CommitRef) -> bool {
    let parent = c.parents().map(|p| p.item.get());
    !commit_tree_has_high_bit_paths(r, c) && !parent.is_some_and(|p| commit_tree_has_high_bit_paths(r, p))
}

/// Find the Bloom filter associated with the given commit "c".
///
/// If any of the following are true
///
///   - the repository does not have a commit-graph, or
///   - the repository disables reading from the commit-graph, or
///   - the given commit does not have a Bloom filter computed, or
///   - there is a Bloom filter for commit "c", but it cannot be read
///     because the filter uses an incompatible version of murmur3
///
/// , then `get_bloom_filter()` will return `None`.
///
/// For callers who wish to inspect Bloom filters with incompatible hash
/// versions, use [`get_or_compute_bloom_filter`].
pub fn get_bloom_filter(r: &'static Repository, c: CommitRef) -> Option<BloomFilter> {
    let filter = get_or_compute_bloom_filter(r, c, false, None, &mut 0)?;
    let hash_version = r.settings().commit_graph_changed_paths_version;
    (hash_version == -1 || hash_version as u32 == filter.version).then_some(filter)
}

pub const BLOOM_NOT_COMPUTED: u32 = 1 << 0;
pub const BLOOM_COMPUTED: u32 = 1 << 1;
pub const BLOOM_TRUNC_LARGE: u32 = 1 << 2;
pub const BLOOM_TRUNC_EMPTY: u32 = 1 << 3;
pub const BLOOM_UPGRADED: u32 = 1 << 4;

/// `get_or_compute_bloom_filter()`: with `settings`, filters of another version
/// are upgraded, computed again or ignored. `compute_if_not_present` requires
/// settings. `computed` receives the `BLOOM_*` flags.
pub fn get_or_compute_bloom_filter(
    r: &'static Repository,
    c: CommitRef,
    compute_if_not_present: bool,
    settings: Option<&BloomFilterSettings>,
    computed: &mut u32,
) -> Option<BloomFilter> {
    *computed = BLOOM_NOT_COMPUTED;
    let mut filter = BLOOM_FILTERS.with_borrow_mut(|slab| slab.as_mut().map(|slab| slab.at(c).clone()))?;
    let store = |filter: &BloomFilter| {
        BLOOM_FILTERS.with_borrow_mut(|slab| *slab.as_mut().expect("checked above").at(c) = Some(filter.clone()));
    };

    if filter.is_none()
        && let Some((g, graph_pos)) = repo_find_commit_pos_in_graph(r, c)
    {
        filter = load_bloom_filter_from_graph(&g, graph_pos);
        filter.iter().for_each(store);
    }
    if let Some(mut filter) = filter.filter(|f| !f.data().is_empty()) {
        let Some(settings) = settings.filter(|s| s.hash_version != filter.version) else { return Some(filter) };
        // version mismatch, see if we can upgrade
        if compute_if_not_present && git_env_bool("GIT_TEST_UPGRADE_BLOOM_FILTERS", true) && can_upgrade_filter(r, c) {
            filter.version = settings.hash_version;
            store(&filter);
            *computed |= BLOOM_UPGRADED;
            return Some(filter);
        }
    }
    let settings = settings.filter(|_| compute_if_not_present)?;

    let mut diffopt = DiffOptions::new(r);
    diffopt.flags.recursive = true;
    diffopt.detect_rename = 0;
    diffopt.max_changes = settings.max_changed_paths as i32;
    diff_setup_done(&mut diffopt);

    // ensure commit is parsed so we have parent information
    c.parse(r);
    let parent = c.parents().map(|p| p.item.get().object.oid);
    diff_tree_oid(parent.as_ref(), Some(&c.object.oid), b"", &mut diffopt);
    diffcore_std(&mut diffopt);

    let max_changed_paths = settings.max_changed_paths as usize;
    let changes: Vec<Rc<[u8]>> = diffopt.queue.iter().map(|p| p.two.path()).collect();
    let mut paths: HashSet<&[u8]> = HashSet::new();
    if changes.len() <= max_changed_paths {
        for path in &changes {
            // Add each leading directory of the changed file, i.e. for
            // 'dir/subdir/file' add 'dir' and 'dir/subdir' as well, so
            // the Bloom filter could be used to speed up commands like
            // 'git log dir/subdir', too.
            //
            // Note that directories are added without the trailing '/'.
            let mut path = &path[..];
            while !path.is_empty() {
                paths.insert(path);
                path = &path[..path.iter().rposition(|&c| c == b'/').unwrap_or(0)];
            }
        }
    }
    let data = if changes.len() > max_changed_paths || paths.len() > max_changed_paths {
        *computed |= BLOOM_TRUNC_LARGE;
        vec![0xff]
    } else {
        let mut len = (paths.len() as u64 * u64::from(settings.bits_per_entry)).div_ceil(BITS_PER_WORD);
        if len == 0 {
            *computed |= BLOOM_TRUNC_EMPTY;
            len = 1;
        }
        let mut data = vec![0; len as usize];
        for path in paths {
            add_key_to_filter(&BloomKey::new(path, settings), &mut data);
        }
        data
    };
    *computed |= BLOOM_COMPUTED;
    let filter = BloomFilter { data: BloomData::Owned(data.into()), version: settings.hash_version };
    store(&filter);
    Some(filter)
}
