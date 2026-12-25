//! Which objects go into the pack, and from where they are taken.

use super::{Packer, WRITE_BITMAP_QUIET, in_same_island};
use crate::attr::{AttrValue, StaticAttrCheck};
use crate::hash::ObjectId;
use crate::midx::MidxFill;
use crate::object::{ObjectType, s_isdir, s_isgitlink};
use crate::odb::source::OdbSource;
use crate::odb::source_packed::{KEPT_PACK_IN_CORE, KEPT_PACK_IN_CORE_OPEN, KEPT_PACK_ON_DISK};
use crate::odb::{
    OBJECT_INFO_FOR_PREFETCH, OBJECT_INFO_LOOKUP_REPLACE, OBJECT_INFO_SKIP_FETCH_OBJECT, ObjectInfo, WANT_SIZE,
    WANT_TYPE,
};
use crate::pack_objects::{DfsState, ObjectEntry};
use crate::packfile::{
    BadOfsDelta, OBJ_OFS_DELTA, OBJ_REF_DELTA, PackCursor, PackedGit, full_object_type, has_object_kept_pack,
    parse_ofs_delta, unpack_object_header_buffer,
};
use crate::progress::start_progress;
use crate::promisor_remote::{promisor_remote_get_direct, repo_has_promisor_remote};
use crate::qsort::qsort_by;
use crate::tree_walk::TreeDesc;
use std::collections::HashSet;
use std::rc::Rc;

/// Where an object is packed
type Found = Option<(&'static PackedGit, i64)>;

/// `struct pbase_tree_cache`
struct PbaseTreeCache {
    oid: ObjectId,
    tree_data: Vec<u8>,
}

/// Objects that the receiver of a thin pack has
#[derive(Default)]
pub(super) struct PreferredBase {
    num: i32,
    /// The newest one comes last.
    trees: Vec<Rc<PbaseTreeCache>>,
    /// `pbase_tree_cache`, a limited hash table
    cache: Vec<Option<Rc<PbaseTreeCache>>>,
    done_paths: HashSet<u32>,
}

const PBASE_TREE_CACHE_SIZE: usize = 256;

fn no_try_delta(p: &Packer, path: &[u8]) -> bool {
    thread_local! {
        static CHECK: StaticAttrCheck = const { StaticAttrCheck::new(&["delta"]) };
    }
    let index = p.r.index();
    let [delta] = CHECK.with(|check| check.check(Some(&index), path));
    delta == AttrValue::False
}

fn name_cmp_len(name: &[u8]) -> usize {
    name.iter().position(|c| matches!(c, b'\n' | b'/')).unwrap_or(name.len())
}

impl Packer {
    /// When adding an object, check whether we have already added it
    /// to our packing list. If so, we can skip. However, if we are
    /// being asked to exclude it, but the previous mention was to include
    /// it, make sure to adjust its flags and tweak our numbers accordingly.
    pub(super) fn have_duplicate_entry(&mut self, oid: &ObjectId, exclude: bool) -> bool {
        if self.is_reused(oid) {
            return true;
        }
        let Some(e) = self.to_pack.find(oid) else { return false };
        let entry = &mut self.to_pack.objects[e];
        if exclude {
            if !entry.preferred_base {
                self.nr_result -= 1;
            }
            entry.preferred_base = true;
        }
        true
    }

    /// Whether the object is copied along with others from an existing pack.
    pub(super) fn is_reused(&self, oid: &ObjectId) -> bool {
        match (&self.reuse, &self.bitmap_git) {
            (Some((_, bitmap)), Some(bitmap_git)) => bitmap_git.walk_contains(Some(bitmap), oid),
            _ => false,
        }
    }

    fn want_cruft_object_mtime(&self, oid: &ObjectId, flags: u32, mtime: u32) -> bool {
        for dir in self.r.objects().source().files().dirs() {
            for p in dir.packed.kept_pack_cache(flags).iter() {
                let Some(ofs) = p.find_pack_entry_one(oid) else { continue };

                // We have a copy of the object 'oid' in a non-cruft
                // pack. We can avoid packing an additional copy
                // regardless of what the existing copy's mtime is since
                // it is outside of a cruft pack.
                if !p.is_cruft.get() {
                    return false;
                }

                // If we have a copy of the object 'oid' in a cruft
                // pack, then either read the cruft pack's mtime for
                // that object, or, if that can't be loaded, assume the
                // pack's mtime itself.
                let candidate_mtime = if p.load_pack_mtimes() {
                    let Some(pos) = p.offset_to_pack_pos(ofs) else { continue };
                    p.nth_packed_mtime(pos)
                } else {
                    p.mtime.get() as u32
                };

                // We have a surviving copy of the object in a cruft
                // pack whose mtime is greater than or equal to the one
                // we are considering. We can thus avoid packing an
                // additional copy of that object.
                if mtime <= candidate_mtime {
                    return false;
                }
            }
        }
        true
    }

    /// `None` if other packs have to be considered.
    fn want_found_object(&self, oid: &ObjectId, exclude: bool, p: &'static PackedGit, mtime: u32) -> Option<bool> {
        let opt = &self.opt;
        if exclude {
            return Some(true);
        }
        if opt.incremental {
            return Some(false);
        }

        if !p.is_valid() {
            return None;
        }

        // When asked to do --local (do not include an object that appears in a
        // pack we borrow from elsewhere) or --honor-pack-keep (do not include
        // an object that appears in a pack marked with .keep), finding a pack
        // that matches the criteria is sufficient for us to decide to omit it.
        // However, even if this pack does not satisfy the criteria, we need to
        // make sure no copy of this object appears in _any_ pack that makes us
        // to omit the object, so we need to check all the packs.
        //
        // We can however first check whether these options can possibly matter;
        // if they do not matter we know we want the object in generated pack.
        // Otherwise, we signal None at the end to tell the caller that we do
        // not know either way, and it needs to check more packs.

        // Objects in packs borrowed from elsewhere are discarded regardless of
        // if they appear in other packs that weren't borrowed.
        if opt.local && !p.pack_local.get() {
            return Some(false);
        }

        // Then handle .keep first, as we have a fast(er) path there.
        if opt.ignore_packed_keep_on_disk || self.ignore_packed_keep_in_core || self.ignore_packed_keep_in_core_open {
            // Set the flags for the kept-pack cache to be the ones we want
            // to ignore.
            //
            // That is, if we are ignoring objects in on-disk keep packs,
            // then we want to search through the on-disk keep and ignore
            // the in-core ones.
            let mut flags = 0;
            let mut kept = false;
            for (ignore, flag, keep) in [
                (opt.ignore_packed_keep_on_disk, KEPT_PACK_ON_DISK, &p.pack_keep),
                (self.ignore_packed_keep_in_core, KEPT_PACK_IN_CORE, &p.pack_keep_in_core),
                (self.ignore_packed_keep_in_core_open, KEPT_PACK_IN_CORE_OPEN, &p.pack_keep_in_core_open),
            ] {
                if ignore {
                    flags |= flag;
                    kept |= keep.get();
                }
            }

            if !self.ignore_packed_keep_in_core_has_cruft {
                // If the object is in a pack that we want to ignore, *and* we
                // don't have any cruft packs that are being retained, we can
                // abort quickly.
                if kept || has_object_kept_pack(p.repo, oid, flags) {
                    return Some(false);
                }
            } else if !self.want_cruft_object_mtime(oid, flags, mtime) {
                // But if there is at least one cruft pack which
                // is being kept, we only want to include the
                // provided object if it has a strictly greater
                // mtime than any existing cruft copy.
                return Some(false);
            }
        }

        // At this point we know definitively that either we don't care about
        // keep-packs, or the object is not in one. Keep checking other
        // conditions...
        //
        // If there are packs borrowed from elsewhere,
        // we don't know yet; keep looking for more packs
        (!opt.local || !self.have_non_local_packs).then_some(true)
    }

    fn want_object_in_pack_one(
        &self,
        p: &'static PackedGit,
        oid: &ObjectId,
        exclude: bool,
        found: &mut Found,
        mtime: u32,
    ) -> Option<bool> {
        let offset = match found {
            Some((pack, offset)) if std::ptr::eq(*pack, p) => *offset,
            _ => p.find_pack_entry_one(oid)?,
        };
        if found.is_none() {
            if !p.is_valid() {
                return None;
            }
            *found = Some((p, offset));
        }
        self.want_found_object(oid, exclude, p, mtime)
    }

    /// Check whether we want the object in the pack (e.g., we do not want
    /// objects found in non-local stores if the "--local" option was used).
    ///
    /// If the caller already knows an existing pack it wants to take the object
    /// from, that is passed in `found`; otherwise this
    /// function finds if there is any pack that has the object and returns the pack
    /// and its offset in this variable.
    pub(super) fn want_object_in_pack(&mut self, oid: &ObjectId, exclude: bool, found: &mut Found, mtime: u32) -> bool {
        let dirs = self.r.objects().source().files().dirs();
        // Skip the local object directory.
        if !exclude
            && self.opt.local
            && dirs[1..].iter().any(|dir| dir.loose.read_object_info(oid, None, 0, None).is_ok())
        {
            return false;
        }

        // If we already know the pack object lives in, start checks from that
        // pack - in the usual case when neither --local was given nor .keep files
        // are present we will determine the answer right now.
        if let Some((p, _)) = *found {
            if let Some(want) = self.want_found_object(oid, exclude, p, mtime) {
                return want;
            }
            *found = None;
        }

        for dir in &dirs {
            if let Some(m) = dir.packed.get_multi_pack_index()
                && let MidxFill::Hit(entry) = m.fill_entry(oid, None)
                && let Some(want) = self.want_object_in_pack_one(entry.p, oid, exclude, found, mtime)
            {
                return want;
            }
        }

        for dir in &dirs {
            for p in dir.packed.loaded_packs() {
                if let Some(want) = self.want_object_in_pack_one(p, oid, exclude, found, mtime) {
                    if !exclude && want {
                        dir.packed.prepend_pack(p);
                    }
                    return want;
                }
            }
        }

        if !self.opt.uri_protocols.is_empty()
            && let Some((_, uri)) = self.opt.configured_exclusions.get(oid)
        {
            let excluded = |protocol: &[u8]| uri.strip_prefix(protocol).is_some_and(|rest| rest.starts_with(b":"));
            if self.opt.uri_protocols.iter().any(|item| excluded(&item.string)) {
                self.excluded_by_config.insert(*oid);
                return false;
            }
        }

        true
    }

    pub(super) fn create_object_entry(
        &mut self,
        oid: &ObjectId,
        ty: Option<ObjectType>,
        hash: u32,
        exclude: bool,
        no_try_delta: bool,
        found: Found,
    ) -> usize {
        let e = self.to_pack.alloc(oid);
        let entry = &mut self.to_pack.objects[e];
        entry.hash = hash;
        entry.type_ = ty;
        entry.no_try_delta = no_try_delta;
        if exclude {
            entry.preferred_base = true;
        } else {
            self.nr_result += 1;
        }
        if let Some((pack, offset)) = found {
            entry.in_pack_offset = offset;
            self.to_pack.set_in_pack(e, pack);
        }
        e
    }

    /// The hash of the path and whether it shall not be stored as a delta
    pub(super) fn path_hints(&self, name: Option<&[u8]>) -> (u32, bool) {
        (self.pack_name_hash(name.unwrap_or_default()), name.is_some_and(|name| no_try_delta(self, name)))
    }

    /// `ty` is `ObjectType::None` if it is not known.
    pub(super) fn add_object_entry(&mut self, oid: &ObjectId, ty: ObjectType, name: Option<&[u8]>, exclude: bool) {
        self.count_seen(1);

        if self.have_duplicate_entry(oid, exclude) {
            return;
        }

        let mut found = None;
        if !self.want_object_in_pack(oid, exclude, &mut found, 0) {
            // The pack is missing an object, so it will not have closure
            if self.opt.write_bitmap_index != 0 {
                if self.opt.write_bitmap_index != WRITE_BITMAP_QUIET {
                    warning!("disabling bitmap writing, as some objects are not being packed");
                }
                self.opt.write_bitmap_index = 0;
            }
            return;
        }

        let (hash, no_try_delta) = self.path_hints(name);
        self.create_object_entry(oid, Some(ty), hash, exclude, no_try_delta, found);
    }

    pub(super) fn add_object_entry_from_bitmap(
        &mut self,
        oid: &ObjectId,
        ty: ObjectType,
        name_hash: u32,
        mut found: Found,
    ) {
        self.count_seen(1);
        if !self.have_duplicate_entry(oid, false) && self.want_object_in_pack(oid, false, &mut found, 0) {
            self.create_object_entry(oid, Some(ty), name_hash, false, false, found);
        }
    }

    fn pbase_tree_get(&mut self, oid: &ObjectId) -> Option<Rc<PbaseTreeCache>> {
        let cache = &mut self.pbase.cache;
        cache.resize_with(PBASE_TREE_CACHE_SIZE, || None);
        let in_use = |ent: &Rc<PbaseTreeCache>| Rc::strong_count(ent) > 1;
        let mut my_ix = usize::from(oid.raw()[0]);
        let mut available_ix: Option<usize> = None;

        // pbase-tree-cache acts as a limited hashtable.
        // your object will be found at your index or within a few
        // slots after that slot if it is cached.
        for _ in 0..8 {
            let ent = &cache[my_ix];
            if let Some(ent) = ent.as_ref().filter(|ent| ent.oid == *oid) {
                return Some(Rc::clone(ent));
            }
            if match available_ix {
                None => ent.as_ref().is_none_or(|ent| !in_use(ent)),
                Some(ix) => ent.is_none() && Option::is_some(&cache[ix]),
            } {
                available_ix = Some(my_ix);
            }
            if ent.is_none() {
                break;
            }
            my_ix = (my_ix + 1) % PBASE_TREE_CACHE_SIZE;
        }

        // Did not find one.  Either we got a bogus request or
        // we need to read and perhaps cache.
        let (ty, tree_data) = self.r.objects().read_object(oid)?;
        if ty != ObjectType::Tree {
            return None;
        }

        // We need to either cache or return a throwaway copy
        let ent = Rc::new(PbaseTreeCache { oid: *oid, tree_data });
        if let Some(ix) = available_ix {
            self.pbase.cache[ix] = Some(Rc::clone(&ent));
        }
        Some(ent)
    }

    fn add_pbase_object(&mut self, tree: &PbaseTreeCache, name: &[u8], fullname: &[u8]) {
        let cmplen = name_cmp_len(name);
        let mut desc = TreeDesc::new(tree.oid.algo(), &tree.tree_data);
        while let Some(entry) = desc.next_entry() {
            if s_isgitlink(entry.mode) {
                continue;
            }
            // Longer or shorter names are skipped; the order of the others tells
            // whether the name can still come.
            if entry.path.len() != cmplen || name[..cmplen] > *entry.path {
                continue;
            }
            if name[..cmplen] < *entry.path {
                return;
            }
            if name.get(cmplen) != Some(&b'/') {
                self.add_object_entry(&entry.oid, ObjectType::from_mode(entry.mode), Some(fullname), true);
                return;
            }
            if s_isdir(entry.mode) {
                let Some(tree) = self.pbase_tree_get(&entry.oid) else { return };
                self.add_pbase_object(&tree, &name[cmplen + 1..], fullname);
            }
        }
    }

    pub(super) fn add_preferred_base_object(&mut self, name: &[u8]) {
        let hash = self.pack_name_hash(name);
        if self.pbase.num == 0 || !self.pbase.done_paths.insert(hash) {
            return;
        }
        for i in (0..self.pbase.trees.len()).rev() {
            let tree = Rc::clone(&self.pbase.trees[i]);
            if name_cmp_len(name) == 0 {
                self.add_object_entry(&tree.oid, ObjectType::Tree, None, true);
            } else {
                self.add_pbase_object(&tree, name, name);
            }
        }
    }

    pub(super) fn add_preferred_base(&mut self, oid: &ObjectId) {
        self.pbase.num += 1;
        if self.opt.window < self.pbase.num {
            return;
        }
        let Some((oid, tree_data)) = self.r.objects().read_object_peeled(oid, ObjectType::Tree) else { return };
        if self.pbase.trees.iter().all(|tree| tree.oid != oid) {
            self.pbase.trees.push(Rc::new(PbaseTreeCache { oid, tree_data }));
        }
    }

    pub(super) fn cleanup_preferred_base(&mut self) {
        self.pbase.trees = Vec::new();
        self.pbase.cache = Vec::new();
        self.pbase.done_paths = HashSet::new();
    }

    /// Returns whether the object specified by "delta" can be sent
    /// literally as a delta against the base in "base_oid". If
    /// so, then it returns the entry in our packing
    /// list, or None if we must use the external-base list.
    ///
    /// Depth value does not matter - find_deltas() will
    /// never consider reused delta as the base object to
    /// deltify other objects against, in order to avoid
    /// circular deltas.
    fn can_reuse_delta(&self, base_oid: &ObjectId, delta: usize) -> Option<Option<usize>> {
        let same_island = || in_same_island(self.islands.as_ref(), &self.to_pack.objects[delta].idx.oid, base_oid);

        // First see if we're already sending the base (or it's explicitly in
        // our "excluded" list).
        if let Some(base) = self.to_pack.find(base_oid) {
            return same_island().then_some(Some(base));
        }

        // Otherwise, reachability bitmaps may tell us if the receiver has it,
        // even if it was buried too deep in history to make it into the
        // packing list.
        let receiver_has = self.opt.thin
            && self.bitmap_git.as_ref().is_some_and(|bitmap_git| bitmap_git.has_oid_in_uninteresting(base_oid));
        (receiver_has && same_island()).then_some(None)
    }

    fn prefetch_to_pack(&self, object_index_start: usize) {
        let missing = |oid: &ObjectId| self.r.objects().read_object_info(oid, None, OBJECT_INFO_FOR_PREFETCH).is_err();
        let objects = self.to_pack.objects[object_index_start..].iter().map(|entry| entry.idx.oid);
        promisor_remote_get_direct(self.r, &objects.filter(missing).collect::<Vec<_>>());
    }

    /// The part of `check_object()` for an object that is in a pack. Returns false
    /// if this did not help.
    fn check_packed_object(&mut self, e: usize, p: &'static PackedGit) -> bool {
        let mut cursor = PackCursor::default();
        let entry = &self.to_pack.objects[e];
        let (oid, in_pack_offset) = (entry.idx.oid, entry.in_pack_offset);
        let reuse = self.opt.reuse_delta && !entry.preferred_base;

        // We want in_pack_type even if we do not reuse delta
        // since non-delta representations could still be reused.
        let (ty, in_pack_size, used) = unpack_object_header_buffer(p.use_pack(&mut cursor, in_pack_offset));
        if used == 0 {
            return false;
        }

        // Determine if this is a delta and if so whether we can
        // reuse it or not.  Otherwise let's find out as cheaply as
        // possible what the actual type and size for this object is.
        let mut base_ref = None;
        let in_pack_type;
        let header_size = match ty {
            OBJ_REF_DELTA => {
                in_pack_type = ObjectType::RefDelta;
                let algo = self.r.hash_algo();
                if reuse {
                    let base = p.use_pack(&mut cursor, in_pack_offset + used as i64);
                    base_ref = Some(ObjectId::from_raw(base, algo));
                }
                used + algo.rawsz()
            }
            OBJ_OFS_DELTA => {
                in_pack_type = ObjectType::OfsDelta;
                self.to_pack.objects[e].in_pack_type = in_pack_type;
                let buf = p.use_pack(&mut cursor, in_pack_offset + used as i64);
                let mut used_0 = 0;
                let ofs = parse_ofs_delta(in_pack_offset, || {
                    used_0 += 1;
                    buf[used_0 - 1]
                });
                let ofs = match ofs {
                    Ok(ofs) => ofs,
                    Err(BadOfsDelta::Overflow) => {
                        error!("delta base offset overflow in pack for {}", oid);
                        return false;
                    }
                    Err(BadOfsDelta::OutOfBound) => {
                        error!("delta base offset out of bound for {}", oid);
                        return false;
                    }
                };
                if reuse {
                    let Some(pos) = p.offset_to_pack_pos(ofs) else { return false };
                    base_ref = p.nth_packed_object_id(p.pack_pos_to_index(pos));
                }
                used + used_0
            }
            _ => {
                // Not a delta hence we've already got all we need.
                let full = full_object_type(ty);
                self.to_pack.objects[e].in_pack_type = full.unwrap_or_default();
                let Some(full) = full else { return false };
                self.to_pack.objects[e].type_ = Some(full);
                self.to_pack.objects[e].in_pack_header_size = used as u8;
                self.to_pack.set_size(e, in_pack_size);
                return true;
            }
        };
        self.to_pack.objects[e].in_pack_type = in_pack_type;
        self.to_pack.objects[e].in_pack_header_size = header_size as u8;

        if let Some(base_ref) = base_ref
            && let Some(base_entry) = self.can_reuse_delta(&base_ref, e)
        {
            self.to_pack.objects[e].type_ = Some(in_pack_type);
            self.to_pack.set_size(e, in_pack_size); // delta size
            self.to_pack.set_delta_size(e, in_pack_size);
            match base_entry {
                Some(base) => {
                    self.to_pack.set_delta(e, Some(base));
                    self.to_pack.make_first_child(base, e);
                }
                None => self.to_pack.set_delta_ext(e, &base_ref),
            }
            return true;
        }

        if self.to_pack.objects[e].type_ != Some(ObjectType::None) {
            // This must be a delta and we already know what the
            // final object type is.  Let's extract the actual
            // object size from the delta header.
            let Some(size) = p.get_size_from_delta(&mut cursor, in_pack_offset + header_size as i64) else {
                return false;
            };
            self.to_pack.set_size(e, size);
            return true;
        }

        // No choice but to fall back to the recursive delta walk
        // to find about the object type at this point...
        false
    }

    fn check_object(&mut self, e: usize, object_index: usize) {
        if let Some(p) = self.to_pack.in_pack(e)
            && self.check_packed_object(e, p)
        {
            return;
        }

        let oid = self.to_pack.objects[e].idx.oid;
        let read = || {
            let mut oi = ObjectInfo::new(WANT_TYPE | WANT_SIZE);
            let flags = OBJECT_INFO_SKIP_FETCH_OBJECT | OBJECT_INFO_LOOKUP_REPLACE;
            self.r.objects().read_object_info(&oid, Some(&mut oi), flags).ok().map(|()| (oi.type_, oi.size))
        };
        let mut info = read();
        if info.is_none() && repo_has_promisor_remote(self.r) {
            self.prefetch_to_pack(object_index);
            info = read();
        }
        // Bad object type is checked in prepare_pack().  This is
        // to permit a missing preferred base object to be ignored
        // as a preferred base.  Doing so can result in a larger
        // pack file, but the transfer will still take place.
        self.to_pack.objects[e].type_ = info.map(|(ty, _)| ty);
        if let Some((_, size)) = info {
            self.to_pack.set_size(e, size);
        }
    }

    /// Drop an on-disk delta we were planning to reuse. Naively, this would
    /// just involve blanking out the "delta" field, but we have to deal
    /// with some extra book-keeping:
    ///
    ///   1. Removing ourselves from the delta_sibling linked list.
    ///
    ///   2. Updating our size/type to the non-delta representation. These were
    ///      either not recorded initially (size) or overwritten with the delta type
    ///      (type) when check_object() decided to reuse the delta.
    ///
    ///   3. Resetting our delta depth, as we are now a base object.
    fn drop_reused_delta(&mut self, e: usize) {
        self.to_pack.remove_child(e);
        self.to_pack.set_delta(e, None);
        self.to_pack.objects[e].depth = 0;

        let entry = &self.to_pack.objects[e];
        let mut oi = ObjectInfo::new(WANT_TYPE | WANT_SIZE);
        let p = self.to_pack.in_pack(e).expect("a reused delta is in a pack");
        let info = if p.packed_object_info(None, entry.in_pack_offset, None, &mut oi) {
            Some((oi.type_, oi.size))
        } else {
            // We failed to get the info from this pack for some reason;
            // fall back to the object database, which may find another copy.
            // And if that fails, the error will be recorded in the type
            // and dealt with in prepare_pack().
            self.r.objects().object_info(&entry.idx.oid)
        };
        self.to_pack.objects[e].type_ = info.map(|(ty, _)| ty);
        if let Some((_, size)) = info {
            self.to_pack.set_size(e, size);
        }
    }

    /// Follow the chain of deltas from this entry onward, throwing away any links
    /// that cause us to hit a cycle (as determined by the DFS state flags in
    /// the entries).
    ///
    /// We also detect too-long reused chains that would violate our --depth
    /// limit.
    fn break_delta_chains(&mut self, entry: usize) {
        // The actual depth of each object we will write is stored as an int,
        // as it cannot exceed our int "depth" limit. But before we break
        // changes based no that limit, we may potentially go as deep as the
        // number of objects, which is elsewhere bounded to a uint32_t.
        let mut total_depth = 0;
        let mut cur = Some(entry);
        while let Some(e) = cur {
            let node = self.to_pack.node(e);
            if node.dfs_state == DfsState::Done {
                // We've already seen this object and know it isn't
                // part of a cycle. We do need to append its depth
                // to our count.
                total_depth += u32::from(node.depth);
                break;
            }

            // We break cycles before looping, so an ACTIVE state (or any
            // other cruft which made its way into the state variable)
            // is a bug.
            if node.dfs_state != DfsState::None {
                BUG!("confusing delta dfs state in first pass: {}", node.dfs_state as i32);
            }

            // Now we know this is the first time we've seen the object. If
            // it's not a delta, we're done traversing, but we'll mark it
            // done to save time on future traversals.
            let base = self.to_pack.delta(e);
            let Some(base) = base else {
                self.to_pack.node_mut(e).dfs_state = DfsState::Done;
                break;
            };

            // Mark ourselves as active and see if the next step causes
            // us to cycle to another active object. It's important to do
            // this _before_ we loop, because it impacts where we make the
            // cut, and thus how our total_depth counter works.
            // E.g., We may see a partial loop like:
            //
            //   A -> B -> C -> D -> B
            //
            // Cutting B->C breaks the cycle. But now the depth of A is
            // only 1, and our total_depth counter is at 3. The size of the
            // error is always one less than the size of the cycle we
            // broke. Commits C and D were "lost" from A's chain.
            //
            // If we instead cut D->B, then the depth of A is correct at 3.
            // We keep all commits in the chain that we examined.
            self.to_pack.node_mut(e).dfs_state = DfsState::Active;
            if self.to_pack.node(base).dfs_state == DfsState::Active {
                self.drop_reused_delta(e);
                self.to_pack.node_mut(e).dfs_state = DfsState::Done;
                break;
            }
            cur = Some(base);
            total_depth += 1;
        }

        // And now that we've gone all the way to the bottom of the chain, we
        // need to clear the active flags and set the depth fields as
        // appropriate. Unlike the loop above, which can quit when it drops a
        // delta, we need to keep going to look for more depth cuts. So we need
        // an extra "next" variable to keep going after we reset the delta.
        let mut cur = Some(entry);
        while let Some(e) = cur {
            let next = self.to_pack.delta(e);

            // We should have a chain of zero or more ACTIVE states down to
            // a final DONE. We can quit after the DONE, because either it
            // has no bases, or we've already handled them in a previous
            // call.
            match self.to_pack.node(e).dfs_state {
                DfsState::Done => break,
                DfsState::Active => {}
                state => BUG!("confusing delta dfs state in second pass: {}", state as i32),
            }

            // If the total_depth is more than depth, then we need to snip
            // the chain into two or more smaller chains that don't exceed
            // the maximum depth. Most of the resulting chains will contain
            // (depth + 1) entries (i.e., depth deltas plus one base), and
            // the last chain (i.e., the one containing entry) will contain
            // whatever entries are left over, namely
            // (total_depth % (depth + 1)) of them.
            //
            // Since we are iterating towards decreasing depth, we need to
            // decrement total_depth as we go, and we need to write to the
            // entry what its final depth will be after all of the
            // snipping. Since we're snipping into chains of length (depth
            // + 1) entries, the final depth of an entry will be its
            // original depth modulo (depth + 1). Any time we encounter an
            // entry whose final depth is supposed to be zero, we snip it
            // from its delta base, thereby making it so.
            let depth = total_depth % (self.opt.depth as u32 + 1);
            total_depth = total_depth.wrapping_sub(1);
            self.to_pack.node_mut(e).depth = depth as u16;
            if depth == 0 {
                self.drop_reused_delta(e);
            }

            self.to_pack.node_mut(e).dfs_state = DfsState::Done;
            cur = next;
        }
    }

    pub(super) fn get_object_details(&mut self) {
        let nr = self.to_pack.objects.len();
        if self.opt.progress != 0 {
            self.progress.replace(Some(start_progress(self.r, tr!("Counting objects"), nr as u64)));
        }

        // avoid filesystem trashing with loose objects
        let key = |(e, entry): (usize, &ObjectEntry)| match self.to_pack.in_pack(e) {
            None => (0, 0, Some(entry.idx.oid)),
            Some(p) => (std::ptr::from_ref(p).addr(), entry.in_pack_offset, None),
        };
        let keys: Vec<_> = self.to_pack.objects.iter().enumerate().map(key).collect();
        let mut sorted_by_offset: Vec<usize> = (0..nr).collect();
        qsort_by(&mut sorted_by_offset, |&a, &b| keys[a].cmp(&keys[b]));
        drop(keys);

        let threshold = self.r.big_file_threshold() as usize;
        for (i, e) in sorted_by_offset.into_iter().enumerate() {
            self.check_object(e, i);
            if self.to_pack.objects[e].type_.is_some() && self.to_pack.size_greater_than(e, threshold) {
                self.to_pack.objects[e].no_try_delta = true;
            }
            self.display_progress(i as u32 + 1);
        }
        self.stop_progress();

        // This must happen in a second pass, since we rely on the delta
        // information for the whole list being completed.
        for e in 0..nr {
            self.break_delta_chains(e);
        }
    }
}
