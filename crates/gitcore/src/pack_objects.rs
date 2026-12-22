//! The list of objects to be packed. Ported from pack-objects.c and
//! pack-objects.h.
//!
//! Entries are named by their position in [`PackingData::objects`].

use crate::ctype::isspace;
use crate::hash::ObjectId;
use crate::object::ObjectType;
use crate::odb::{obj_read_lock, obj_read_unlock};
use crate::pack_write::PackIdxEntry;
use crate::packfile::{PackedGit, repo_packs};
use crate::parse::{git_env_bool, git_env_ulong};
use crate::repository::Repository;

pub const DEFAULT_DELTA_CACHE_SIZE: usize = 256 * 1024 * 1024;

pub const OE_DEPTH_BITS: u32 = 12;
pub const OE_IN_PACK_BITS: u32 = 10;
pub const OE_Z_DELTA_BITS: u32 = 20;
/// Note that `oe_set_size()` becomes expensive when the given size is above this
/// limit. Don't lower it too much.
pub const OE_SIZE_BITS: u32 = 31;
pub const OE_DELTA_SIZE_BITS: u32 = 23;

/// State flags for depth-first search used for analyzing delta cycles.
///
/// The depth is measured in delta-links to the base (so if A is a delta against
/// B, then A has a depth of 1, and B a depth of 0).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum DfsState {
    #[default]
    None,
    Active,
    Done,
}

/// `struct object_entry`; see there for what is valid when.
pub struct ObjectEntry {
    /// The name is filled up before delta searching starts. The checksum is only
    /// valid after the object is written out. The offset will be both gradually
    /// set and used in the writing phase.
    pub idx: PackIdxEntry,
    /// Cached delta; compressed if `z_delta_size` is set.
    pub delta_data: Option<Box<[u8]>>,
    pub in_pack_offset: i64,
    /// Name hint hash
    pub hash: u32,
    /// The uncompressed size of the object, or of the delta when it is reused.
    /// `None` when it is above `oe_size_limit`.
    pub size: Option<u32>,
    /// 1 + the delta base object, or 0
    pub delta_idx: u32,
    /// 1 + the first deltified object that is based on this one, or 0
    pub delta_child_idx: u32,
    /// 1 + another deltified object that uses the same base, or 0
    pub delta_sibling_idx: u32,
    /// The uncompressed size of the delta. `None` when it is stored in
    /// [`PackingData::delta_size`].
    pub delta_size: Option<u32>,
    pub z_delta_size: u32,
    in_pack_idx: u16,
    pub depth: u16,
    pub in_pack_header_size: u8,
    /// `None` for `OBJ_BAD`
    pub type_: Option<ObjectType>,
    /// Could be a delta.
    pub in_pack_type: ObjectType,
    pub dfs_state: DfsState,
    pub no_try_delta: bool,
    /// We do not pack this, but it is available to be used as the base object to
    /// delta objects against.
    pub preferred_base: bool,
    /// Near the very tip of refs
    pub tagged: bool,
    /// Assigned write-order
    pub filled: bool,
    /// `delta_idx` points into [`PackingData::ext_bases`].
    pub ext_base: bool,
}

impl AsRef<PackIdxEntry> for ObjectEntry {
    fn as_ref(&self) -> &PackIdxEntry {
        &self.idx
    }
}

impl ObjectEntry {
    /// A zeroed entry.
    fn new(oid: &ObjectId) -> ObjectEntry {
        ObjectEntry {
            idx: PackIdxEntry { oid: *oid, crc32: 0, offset: 0 },
            delta_data: None,
            in_pack_offset: 0,
            hash: 0,
            size: None,
            delta_idx: 0,
            delta_child_idx: 0,
            delta_sibling_idx: 0,
            delta_size: None,
            z_delta_size: 0,
            in_pack_idx: 0,
            depth: 0,
            in_pack_header_size: 0,
            type_: None,
            in_pack_type: ObjectType::None,
            dfs_state: DfsState::None,
            no_try_delta: false,
            preferred_base: false,
            tagged: false,
            filled: false,
            ext_base: false,
        }
    }
}

/// `struct packing_region`: a section of the objects.
#[derive(Clone, Copy, Debug)]
pub struct PackingRegion {
    pub start: usize,
    pub nr: usize,
}

/// `struct packing_data`
pub struct PackingData {
    pub repo: &'static Repository,
    pub objects: Vec<ObjectEntry>,
    pub regions: Vec<PackingRegion>,
    /// Open addressing; 1 + the position of the object, or 0.
    index: Vec<u32>,
    pub in_pack_pos: Vec<u32>,
    pub delta_size: Option<Vec<usize>>,
    /// Only one of these can be set. If it is this one, the pack of an object is
    /// given by its `in_pack_idx`.
    in_pack_by_idx: Option<Vec<Option<&'static PackedGit>>>,
    in_pack: Vec<Option<&'static PackedGit>>,
    /// Entries for bases which we know the other side has (e.g., via reachability
    /// bitmaps), but which aren't in our list of objects.
    pub ext_bases: Vec<ObjectEntry>,
    pub oe_size_limit: u64,
    pub oe_delta_size_limit: u64,
    /// Delta islands
    pub tree_depth: Option<Vec<u32>>,
    layer: Option<Vec<u8>>,
    /// Used when writing cruft packs.
    ///
    /// Object mtimes are stored in pack order when writing, but
    /// written out in lexicographic (index) order.
    cruft_mtime: Option<Vec<u32>>,
}

/// The hash function of the table; its low bits must be those of `oidhash()`.
fn oidhash(oid: &ObjectId) -> u32 {
    u32::from_ne_bytes(oid.raw()[..4].try_into().expect("a name has more than four bytes"))
}

fn prepare_in_pack_by_idx(r: &'static Repository) -> Option<Vec<Option<&'static PackedGit>>> {
    // oe_in_pack() on a zeroed entry
    // (i.e. in_pack_idx also zero) should return NULL.
    let mut mapping = vec![None];
    for p in repo_packs(r) {
        if mapping.len() == 1 << OE_IN_PACK_BITS {
            return None;
        }
        p.index.set(mapping.len() as i32);
        mapping.push(Some(p));
    }
    Some(mapping)
}

impl PackingData {
    /// `prepare_packing_data()`
    pub fn new(r: &'static Repository) -> PackingData {
        PackingData {
            repo: r,
            objects: Vec::new(),
            regions: Vec::new(),
            index: Vec::new(),
            in_pack_pos: Vec::new(),
            delta_size: None,
            in_pack_by_idx: if git_env_bool("GIT_TEST_FULL_IN_PACK_ARRAY", false) {
                // do not initialize in_pack_by_idx[] to force the
                // slow path in oe_in_pack()
                None
            } else {
                prepare_in_pack_by_idx(r)
            },
            in_pack: Vec::new(),
            ext_bases: Vec::new(),
            oe_size_limit: git_env_ulong("GIT_TEST_OE_SIZE", 1 << OE_SIZE_BITS),
            oe_delta_size_limit: git_env_ulong("GIT_TEST_OE_DELTA_SIZE", 1 << OE_DELTA_SIZE_BITS),
            tree_depth: None,
            layer: None,
            cruft_mtime: None,
        }
    }

    /// Where the object is in the table, or the free place where it would be.
    fn locate_object_entry_hash(&self, oid: &ObjectId) -> Result<usize, usize> {
        let mask = self.index.len() - 1;
        let mut i = oidhash(oid) as usize & mask;
        while self.index[i] > 0 {
            if self.objects[self.index[i] as usize - 1].idx.oid == *oid {
                return Ok(i);
            }
            i = (i + 1) & mask;
        }
        Err(i)
    }

    fn rehash_objects(&mut self) {
        self.index = vec![0; (self.objects.len() * 3).next_power_of_two().max(1024)];
        for i in 0..self.objects.len() {
            match self.locate_object_entry_hash(&self.objects[i].idx.oid) {
                Ok(_) => BUG!("Duplicate object in hash"),
                Err(ix) => self.index[ix] = i as u32 + 1,
            }
        }
    }

    /// `packlist_find()`: the position of the object.
    pub fn find(&self, oid: &ObjectId) -> Option<usize> {
        if self.index.is_empty() {
            return None;
        }
        self.locate_object_entry_hash(oid).ok().map(|i| self.index[i] as usize - 1)
    }

    /// `packlist_alloc()`: adds an object that is not in the list yet and returns
    /// its position.
    pub fn alloc(&mut self, oid: &ObjectId) -> usize {
        let pos = self.objects.len();
        self.objects.push(ObjectEntry::new(oid));
        if self.index.len() * 3 <= self.objects.len() * 4 {
            self.rehash_objects();
        } else {
            match self.locate_object_entry_hash(oid) {
                Ok(_) => BUG!("duplicate object inserted into hash"),
                Err(ix) => self.index[ix] = pos as u32 + 1,
            }
        }
        if self.in_pack_by_idx.is_none() {
            self.in_pack.push(None);
        }
        if let Some(delta_size) = &mut self.delta_size {
            delta_size.push(0);
        }
        if let Some(tree_depth) = &mut self.tree_depth {
            tree_depth.push(0);
        }
        if let Some(layer) = &mut self.layer {
            layer.push(0);
        }
        if let Some(cruft_mtime) = &mut self.cruft_mtime {
            cruft_mtime.push(0);
        }
        pos
    }

    /// `packing_data_lock()`: protects the in-core object database from concurrent
    /// accesses while packing with multiple threads. It is the lock of the object
    /// database, which is recursive as well, so `enable_obj_read_lock()` must be
    /// called before threads are started.
    pub fn lock(&self) {
        obj_read_lock();
    }

    pub fn unlock(&self) {
        obj_read_unlock();
    }

    /// `oe_in_pack()`
    pub fn in_pack(&self, e: usize) -> Option<&'static PackedGit> {
        match &self.in_pack_by_idx {
            Some(mapping) => mapping[usize::from(self.objects[e].in_pack_idx)],
            None => self.in_pack[e],
        }
    }

    /// `oe_map_new_pack()`: a new pack appears after `prepare_in_pack_by_idx()` has
    /// been run. This is likely a race.
    ///
    /// We could map this new pack to `in_pack_by_idx`, but then we have to deal
    /// with a full array anyway. And since it's hard to test this fall back code,
    /// just stay simple and fall back to using the `in_pack` array.
    fn map_new_pack(&mut self) {
        self.in_pack = (0..self.objects.len()).map(|e| self.in_pack(e)).collect();
        self.in_pack_by_idx = None;
    }

    /// `oe_set_in_pack()`
    pub fn set_in_pack(&mut self, e: usize, p: &'static PackedGit) {
        if self.in_pack_by_idx.is_some() {
            if p.index.get() != 0 {
                self.objects[e].in_pack_idx = p.index.get() as u16;
                return;
            }
            // We're accessing packs by index, but this pack doesn't have
            // an index (e.g., because it was added since we created the
            // in_pack_by_idx array).
            self.map_new_pack();
        }
        self.in_pack[e] = Some(p);
    }

    /// `oe_set_delta_ext()`
    pub fn set_delta_ext(&mut self, delta: usize, oid: &ObjectId) {
        // These flags mark that we are not part of the actual pack output.
        self.ext_bases.push(ObjectEntry { preferred_base: true, filled: true, ..ObjectEntry::new(oid) });
        self.objects[delta].ext_base = true;
        self.objects[delta].delta_idx = self.ext_bases.len() as u32;
    }

    /// `oe_tree_depth()`
    pub fn tree_depth(&self, e: usize) -> u32 {
        self.tree_depth.as_ref().map_or(0, |depth| depth[e])
    }

    /// `oe_layer()`
    pub fn layer(&self, e: usize) -> u8 {
        self.layer.as_ref().map_or(0, |layer| layer[e])
    }

    /// `oe_set_layer()`
    pub fn set_layer(&mut self, e: usize, layer: u8) {
        let nr = self.objects.len();
        self.layer.get_or_insert_with(|| vec![0; nr])[e] = layer;
    }

    /// `oe_cruft_mtime()`
    pub fn cruft_mtime(&self, e: usize) -> u32 {
        self.cruft_mtime.as_ref().map_or(0, |mtime| mtime[e])
    }

    /// `oe_set_cruft_mtime()`
    pub fn set_cruft_mtime(&mut self, e: usize, mtime: u32) {
        let nr = self.objects.len();
        self.cruft_mtime.get_or_insert_with(|| vec![0; nr])[e] = mtime;
    }
}

/// `pack_name_hash()`: this effectively just creates a sortable number from the
/// last sixteen non-whitespace characters. Last characters count "most", so
/// things that end in ".c" sort together.
pub fn pack_name_hash(name: &[u8]) -> u32 {
    // C has a signed char here on most platforms, but only shifts it into the
    // top byte.
    name.iter().filter(|&&c| !isspace(c)).fold(0, |hash: u32, &c| (hash >> 2).wrapping_add(u32::from(c) << 24))
}

/// `pack_name_hash_v2()`
pub fn pack_name_hash_v2(name: &[u8]) -> u32 {
    let (mut hash, mut base) = (0u32, 0u32);
    for &c in name.iter().filter(|&&c| !isspace(c)) {
        if c == b'/' {
            base = (base >> 6) ^ hash;
            hash = 0;
        } else {
            // 'c' is only a single byte. Reverse it and move
            // it to the top of the hash, moving the rest to
            // less-significant bits.
            hash = (hash >> 2).wrapping_add(u32::from(c.reverse_bits()) << 24);
        }
    }
    (base >> 6) ^ hash
}
