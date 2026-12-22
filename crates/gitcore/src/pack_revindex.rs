//! Reverse indices of packs and multi-pack indices. Ported from
//! pack-revindex.c.
//!
//! A revindex allows converting efficiently between three properties of an
//! object within a pack:
//!
//! - index position: the numeric position within the list of sorted object ids
//!   found in the .idx file
//! - pack position: the numeric position within the list of objects in their
//!   order within the actual .pack file (i.e., 0 is the first object in the
//!   .pack, 1 is the second, and so on)
//! - offset: the byte offset within the .pack file at which the object contents
//!   can be found
//!
//! With a multi-pack index, the pack position refers to an object's position
//! within a non-existent pack described by the MIDX: a concatenation of all
//! packs, the preferred one first, without duplicates.

use crate::bswap::{get_be32, get_be64};
use crate::csum_file::hashfile_checksum_valid;
use crate::hash::HashAlgo;
use crate::midx::{MIDX_EXT_REV, MultiPackIndex};
use crate::mmap::Mmap;
use crate::object_file::git_open;
use crate::packfile::PackedGit;
use crate::parse::git_env_bool;
use crate::usage::b;
use crate::wrapper::{close, fstat};
use std::cmp::Ordering;

pub const RIDX_SIGNATURE: u32 = 0x5249_4458; // "RIDX"
pub const RIDX_VERSION: u32 = 1;
pub(crate) const RIDX_HEADER_SIZE: usize = 12;

/// `struct revindex_entry`: an offset and the position in the index.
#[derive(Clone, Copy, Default)]
pub(crate) struct RevindexEntry {
    offset: i64,
    nr: u32,
}

/// This is a least-significant-digit radix sort.
///
/// It sorts the entries by their offset. `max` must be at least as large as the
/// largest offset, and lets us quit the sort early.
fn sort_revindex(entries: &mut Vec<RevindexEntry>, max: i64) {
    // We use a "digit" size of 16 bits. That keeps our memory
    // usage reasonable, and we can generally (for a 4G or smaller
    // packfile) quit after two rounds of radix-sorting.
    const DIGIT_SIZE: u32 = 16;
    const BUCKETS: usize = 1 << DIGIT_SIZE;
    let mut pos = vec![0u32; BUCKETS];
    let mut to = vec![RevindexEntry::default(); entries.len()];

    // If (max >> bits) is zero, then we know that the radix digit we are
    // on (and any higher) will be zero for all entries, and our loop will
    // be a no-op, as everybody lands in the same zero-th bucket.
    let mut bits = 0;
    while bits < i64::BITS && max >> bits != 0 {
        let bucket = |e: &RevindexEntry| (e.offset >> bits) as usize & (BUCKETS - 1);
        // We want pos[i] to store the index of the last element that
        // will go in bucket "i" (actually one past the last element).
        // To do this, we first count the items that will go in each
        // bucket, which gives us a relative offset from the last
        // bucket. We can then cumulatively add the index from the
        // previous bucket to get the true index.
        pos.fill(0);
        for e in entries.iter() {
            pos[bucket(e)] += 1;
        }
        for i in 1..BUCKETS {
            pos[i] += pos[i - 1];
        }
        // Now we can drop the elements into their correct buckets, going
        // backwards to keep the sort stable.
        for e in entries.iter().rev() {
            let p = &mut pos[bucket(e)];
            *p -= 1;
            to[*p as usize] = *e;
        }
        std::mem::swap(entries, &mut to);
        bits += DIGIT_SIZE;
    }
}

/// Maps a reverse index: `Ok(None)` if there is none.
fn load_revindex_from_disk(algo: HashAlgo, revindex_name: &[u8], num_objects: u32) -> Result<Option<Mmap>, i32> {
    if git_env_bool("GIT_TEST_REV_INDEX_DIE_ON_DISK", false) {
        die!("dying as requested by '{}'", "GIT_TEST_REV_INDEX_DIE_ON_DISK");
    }
    let name = b(revindex_name);
    let fd = git_open(revindex_name);
    if fd < 0 {
        return Ok(None);
    }
    let Some(st) = fstat(fd) else {
        let ret = error_errno!("failed to read {}", name);
        close(fd);
        return Err(ret);
    };
    let revindex_size = st.st_size as usize;
    let min_size = RIDX_HEADER_SIZE + 2 * algo.rawsz();
    if revindex_size < min_size {
        close(fd);
        return Err(error!("reverse-index file {} is too small", name));
    }
    if revindex_size - min_size != 4 * num_objects as usize {
        close(fd);
        return Err(error!("reverse-index file {} is corrupt", name));
    }
    let data = Mmap::map_or_die(fd, 0, revindex_size);
    close(fd);
    let [signature, version, hash_id] = [0, 4, 8].map(|pos| get_be32(&data, pos));
    if signature != RIDX_SIGNATURE {
        return Err(error!("reverse-index file {} has unknown signature", name));
    }
    if version != RIDX_VERSION {
        return Err(error!("reverse-index file {} has unsupported version {}", name, version));
    }
    if hash_id != 1 && hash_id != 2 {
        return Err(error!("reverse-index file {} has unsupported hash id {}", name, hash_id));
    }
    Ok(Some(data))
}

impl PackedGit {
    /// Ordered list of offsets of objects in the pack.
    fn create_pack_revindex(&self) {
        let num = self.num_objects.get() as usize;
        let hashsz = self.repo.hash_algo().rawsz();
        let mut entries = Vec::with_capacity(num + 1);
        self.with_index(|index| {
            if self.index_version() > 1 {
                let off_32 = 4 * 256 + 8 + num * (hashsz + 4);
                let mut off_64 = off_32 + 4 * num;
                for i in 0..num {
                    let off = get_be32(index, off_32 + 4 * i);
                    let offset = if off & 0x8000_0000 == 0 {
                        i64::from(off)
                    } else {
                        // C does not notice when the table is too short.
                        if off_64 + 8 > index.len() {
                            die!("offset beyond end of pack index for {} (truncated index?)", b(&self.pack_name));
                        }
                        off_64 += 8;
                        get_be64(index, off_64 - 8) as i64
                    };
                    entries.push(RevindexEntry { offset, nr: i as u32 });
                }
            } else {
                for i in 0..num {
                    let offset = i64::from(get_be32(index, 4 * 256 + (hashsz + 4) * i));
                    entries.push(RevindexEntry { offset, nr: i as u32 });
                }
            }
        });
        sort_revindex(&mut entries, self.pack_size.get());
        // This knows the pack format -- the hash trailer
        // follows immediately after the last object data.
        entries.push(RevindexEntry { offset: self.pack_size.get() - hashsz as i64, nr: u32::MAX });
        *self.revindex.borrow_mut() = Some(entries);
    }

    fn create_pack_revindex_in_memory(&self) -> bool {
        if git_env_bool("GIT_TEST_REV_INDEX_DIE_IN_MEMORY", false) {
            die!("dying as requested by '{}'", "GIT_TEST_REV_INDEX_DIE_IN_MEMORY");
        }
        if !self.open_pack_index() {
            return false;
        }
        self.create_pack_revindex();
        true
    }

    /// `load_pack_revindex_from_disk()`: `Ok(false)` if there is no .rev file.
    pub fn load_pack_revindex_from_disk(&self) -> Result<bool, i32> {
        if self.revindex_map.borrow().is_some() {
            return Ok(true);
        }
        if !self.open_pack_index() {
            return Err(-1);
        }
        let map = load_revindex_from_disk(self.repo.hash_algo(), &self.sibling_path(".rev"), self.num_objects.get())?;
        let found = map.is_some();
        *self.revindex_map.borrow_mut() = map;
        Ok(found)
    }

    /// `load_pack_revindex()`: prefers a .rev file. False on failure.
    pub fn load_pack_revindex(&self) -> bool {
        if self.revindex.borrow().is_some() || self.revindex_map.borrow().is_some() {
            return true;
        }
        let read = self.repo.settings().pack_read_reverse_index;
        (read && self.load_pack_revindex_from_disk() == Ok(true)) || self.create_pack_revindex_in_memory()
    }

    /// `verify_pack_revindex()`: verifies that the on-disk rev-index, if it has
    /// been loaded, is the same that would be created if written from scratch.
    pub fn verify_pack_revindex(&self) -> bool {
        let mut ok = true;
        match self.revindex_map.borrow().as_deref() {
            None => return ok,
            Some(map) => {
                if !hashfile_checksum_valid(self.repo.hash_algo(), map) {
                    error!("invalid checksum");
                    ok = false;
                }
            }
        }
        // This may fail due to a broken .idx.
        if !self.create_pack_revindex_in_memory() {
            return ok;
        }
        let (revindex, map) = (self.revindex.borrow(), self.revindex_map.borrow());
        let (Some(revindex), Some(map)) = (revindex.as_ref(), map.as_deref()) else { return ok };
        for (i, entry) in revindex[..self.num_objects.get() as usize].iter().enumerate() {
            let rev_val = get_be32(map, RIDX_HEADER_SIZE + 4 * i);
            if entry.nr != rev_val {
                error!("invalid rev-index position at {}: {} != {}", i, entry.nr, rev_val);
                ok = false;
            }
        }
        ok
    }

    /// `offset_to_pack_pos()`: `None` after reporting an error if no object, and
    /// not the trailer, starts there.
    pub fn offset_to_pack_pos(&self, ofs: i64) -> Option<u32> {
        if !self.load_pack_revindex() {
            return None;
        }
        let (mut lo, mut hi) = (0, self.num_objects.get() + 1);
        while lo < hi {
            let mi = lo + (hi - lo) / 2;
            match ofs.cmp(&self.pack_pos_to_offset(mi)) {
                Ordering::Equal => return Some(mi),
                Ordering::Less => hi = mi,
                Ordering::Greater => lo = mi + 1,
            }
        }
        error!("bad offset for revindex");
        None
    }

    /// `pack_pos_to_index()`: the reverse index must have been loaded.
    pub fn pack_pos_to_index(&self, pos: u32) -> u32 {
        if self.num_objects.get() <= pos {
            BUG!("pack_pos_to_index: out-of-bounds object at {}", pos);
        }
        if let Some(revindex) = self.revindex.borrow().as_ref() {
            return revindex[pos as usize].nr;
        }
        match self.revindex_map.borrow().as_deref() {
            Some(map) => get_be32(map, RIDX_HEADER_SIZE + 4 * pos as usize),
            None => BUG!("pack_pos_to_index: reverse index not yet loaded"),
        }
    }

    /// `pack_pos_to_offset()`: `pos` may be the number of objects, for the end of
    /// the last one.
    pub fn pack_pos_to_offset(&self, pos: u32) -> i64 {
        if self.num_objects.get() < pos {
            BUG!("pack_pos_to_offset: out-of-bounds object at {}", pos);
        }
        if let Some(revindex) = self.revindex.borrow().as_ref() {
            return revindex[pos as usize].offset;
        }
        if self.revindex_map.borrow().is_none() {
            BUG!("pack_pos_to_index: reverse index not yet loaded");
        }
        if pos == self.num_objects.get() {
            self.pack_size.get() - self.repo.hash_algo().rawsz() as i64
        } else {
            self.nth_packed_object_offset(self.pack_pos_to_index(pos))
        }
    }
}

impl MultiPackIndex {
    fn can_use_midx_ridx_chunk(&self) -> bool {
        let Some(chunk) = &self.chunk_revindex else { return false };
        if chunk.len() != 4 * self.num_objects as usize {
            error!("multi-pack-index reverse-index chunk is the wrong size");
            return false;
        }
        true
    }

    /// `load_midx_revindex()`: for this layer only. False if there is no valid
    /// reverse index.
    pub fn load_midx_revindex(&self) -> bool {
        if self.revindex_loaded.get() {
            return true;
        }
        let repo = self.repo();
        if self.can_use_midx_ridx_chunk() {
            // If the MIDX has a `RIDX` chunk, then use its contents for
            // the reverse index instead of trying to load a separate `.rev`
            // file.
            crate::trace2::data_string("load_midx_revindex", Some(self.repo()), "source", b"midx");
            self.revindex_loaded.set(true);
            return true;
        }
        crate::trace2::data_string("load_midx_revindex", Some(self.repo()), "source", b"rev");
        let name = self.sibling_path(MIDX_EXT_REV);
        let Ok(Some(map)) = load_revindex_from_disk(repo.hash_algo(), &name, self.num_objects) else { return false };
        *self.revindex_map.borrow_mut() = Some(map);
        self.revindex_loaded.set(true);
        true
    }

    /// `close_midx_revindex()`
    pub fn close_midx_revindex(&self) {
        if self.revindex_map.take().is_some() {
            self.revindex_loaded.set(false);
        }
    }

    /// Element `i` of this layer's reverse index.
    fn revindex_data(&self, i: u32) -> u32 {
        let i = 4 * i as usize;
        match (self.revindex_map.borrow().as_deref(), &self.chunk_revindex) {
            (Some(map), _) => get_be32(map, RIDX_HEADER_SIZE + i),
            (None, Some(chunk)) => get_be32(&self.data()[chunk.clone()], i),
            (None, None) => BUG!("the reverse index has been loaded from nowhere"),
        }
    }

    /// `pack_pos_to_midx()`: the reverse index of the layer must be loaded.
    pub fn pack_pos_to_midx(&self, pos: u32) -> u32 {
        let mut m = self;
        while pos < m.num_objects_in_base {
            m = m.base_midx.as_deref().unwrap_or_else(|| {
                BUG!("NULL multi-pack-index for object position: {}", pos);
            });
        }
        if !m.revindex_loaded.get() {
            BUG!("pack_pos_to_midx: reverse index not yet loaded");
        }
        if m.num_objects + m.num_objects_in_base <= pos {
            BUG!("pack_pos_to_midx: out-of-bounds object at {}", pos);
        }
        m.revindex_data(pos - m.num_objects_in_base)
    }

    /// `midx_key_to_pack_pos()`: looks for an object, given by its pack and
    /// offset, in the order of the pseudo-pack.
    fn key_to_pack_pos(&self, pack: u32, offset: i64) -> Option<u32> {
        if pack >= self.total_packs() {
            BUG!("MIDX pack lookup out of bounds ({} >= {})", pack, self.total_packs());
        }
        // The preferred pack sorts first, so determine its identifier by
        // looking at the first object in pseudo-pack order.
        //
        // Note that if no --preferred-pack is explicitly given when writing a
        // multi-pack index, then whichever pack has the lowest identifier
        // implicitly is preferred (and includes all its objects, since ties are
        // broken first by pack identifier).
        let Some(preferred_pack) = self.midx_preferred_pack() else {
            error!("could not determine preferred pack");
            return None;
        };
        let (mut lo, mut hi) = (0, self.num_objects);
        while lo < hi {
            let mi = lo + (hi - lo) / 2;
            let versus = self.pack_pos_to_midx(mi + self.num_objects_in_base);
            let versus_pack = self.nth_midxed_pack_int_id(versus);
            // First, compare the preferred-ness, noting that the preferred pack
            // comes first; then the pack IDs; finally, the offsets.
            let order = (pack != preferred_pack)
                .cmp(&(versus_pack != preferred_pack))
                .then(pack.cmp(&versus_pack))
                .then_with(|| offset.cmp(&self.nth_midxed_offset(versus)));
            match order {
                Ordering::Equal => return Some(mi + self.num_objects_in_base),
                Ordering::Less => hi = mi,
                Ordering::Greater => lo = mi + 1,
            }
        }
        None
    }

    /// `midx_to_pack_pos()`: the pseudo-pack position of the object at an index
    /// position.
    pub fn midx_to_pack_pos(&self, at: u32) -> Option<u32> {
        let mut m = self;
        while at < m.num_objects_in_base {
            m = m.base_midx.as_deref().unwrap_or_else(|| {
                BUG!("NULL multi-pack-index for object position: {}", at);
            });
        }
        if !m.revindex_loaded.get() {
            BUG!("midx_to_pack_pos: reverse index not yet loaded");
        }
        if m.num_objects + m.num_objects_in_base <= at {
            BUG!("midx_to_pack_pos: out-of-bounds object at {}", at);
        }
        m.key_to_pack_pos(m.nth_midxed_pack_int_id(at), m.nth_midxed_offset(at))
    }

    /// `midx_pair_to_pack_pos()`
    pub fn midx_pair_to_pack_pos(&self, pack_int_id: u32, ofs: i64) -> Option<u32> {
        self.key_to_pack_pos(pack_int_id, ofs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn radix_sort() {
        let offsets = [5i64, 1 << 33, 0x1_0000, 12, 0xffff, (1 << 33) + 1, 13];
        let mut entries: Vec<_> =
            offsets.iter().enumerate().map(|(i, &offset)| RevindexEntry { offset, nr: i as u32 }).collect();
        sort_revindex(&mut entries, 1 << 34);
        let mut want = offsets;
        want.sort();
        assert_eq!(entries.iter().map(|e| e.offset).collect::<Vec<_>>(), want);
        assert_eq!(entries.iter().map(|e| e.nr).collect::<Vec<_>>(), [0, 3, 6, 4, 2, 1, 5]);
    }
}
