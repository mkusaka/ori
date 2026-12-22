//! Writing reachability bitmaps. Ported from pack-bitmap-write.c.

use crate::alloc::{CommitRef, TreeRef};
use crate::commit::{compare_commits_by_gen_then_commit_date, list_count, list_iter};
use crate::commit_slab::CommitSlab;
use crate::csum_file::{CSUM_CLOSE, CSUM_FSYNC, CSUM_HASH_IN_STREAM, Hashfile};
use crate::environment::FSYNC_COMPONENT_PACK_METADATA;
use crate::ewah::{Bitmap, EwahBitmap, ewah_pool_free, ewah_pool_new, ewah_xor};
use crate::hash::ObjectId;
use crate::hash_lookup::oid_pos;
use crate::midx::MultiPackIndex;
use crate::object::ObjectType;
use crate::oidset::OidMap;
use crate::pack_bitmap::{
    BITMAP_IDX_SIGNATURE, BITMAP_OPT_FULL_DAG, BITMAP_OPT_HASH_CACHE, BITMAP_OPT_LOOKUP_TABLE,
    BITMAP_OPT_PSEUDO_MERGES, BITMAP_PSEUDO_MERGE, BitmapIndex, NEEDS_BITMAP, prepare_bitmap_git, rebuild_bitmap,
};
use crate::pack_objects::PackingData;
use crate::path::adjust_shared_perm;
use crate::prio_queue::PrioQueue;
use crate::progress::{Progress, start_progress};
use crate::pseudo_merge::{PseudoMergeGroup, load_pseudo_merges_from_config, select_pseudo_merges};
use crate::repository::Repository;
use crate::string_list::StringList;
use crate::trace2;
use crate::tree::lookup_tree;
use crate::tree_walk::TreeDesc;
use crate::usage::b;
use crate::wrapper::rename;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

/// `struct bitmapped_commit`
struct BitmappedCommit {
    commit: CommitRef,
    bitmap: Option<EwahBitmap>,
    /// What to write instead of `bitmap` when it is smaller: the difference to the
    /// bitmap that is `xor_offset` entries before.
    write_as: Option<EwahBitmap>,
    pseudo_merge_parents: Option<EwahBitmap>,
    xor_offset: u8,
    commit_pos: u32,
    pseudo_merge: bool,
}

/// `struct bitmap_writer`. The list of objects is an argument of the functions
/// that need it.
pub struct BitmapWriter {
    pub(crate) repo: &'static Repository,
    /// Commits, trees, blobs and tags
    types: [EwahBitmap; 4],
    /// The position in `selected` of commits whose bitmap has been stored
    bitmaps: OidMap<Option<usize>>,
    /// if appending to a MIDX chain
    midx: Option<Rc<MultiPackIndex>>,
    pos_cache: Vec<(ObjectId, u32)>,
    pos_cache_hits: u64,
    pos_cache_misses: u64,
    selected: Vec<BitmappedCommit>,
    pub(crate) pseudo_merge_groups: StringList<PseudoMergeGroup>,
    /// oid -> pseudo merge(s)
    pub(crate) pseudo_merge_commits: OidMap<Vec<u32>>,
    pub(crate) pseudo_merges_nr: u32,
    progress: Option<Progress>,
    pub(crate) show_progress: bool,
    pack_checksum: ObjectId,
}

const BITMAP_POS_MIN_CACHE_SIZE: usize = 1 << 10;
const BITMAP_POS_MAX_CACHE_SIZE: usize = 1 << 21;
const BITMAP_POS_CACHE_VALID: u32 = 1 << 31;

static REUSED_BITMAPS_NR: AtomicU32 = AtomicU32::new(0);
static REUSED_PSEUDO_MERGE_BITMAPS_NR: AtomicU32 = AtomicU32::new(0);
static PSEUDO_MERGE_BITMAP_NR: AtomicU32 = AtomicU32::new(0);
static PSEUDO_MERGE_BITMAP_PARENTS: AtomicU32 = AtomicU32::new(0);
static FILL_BITMAP_COMMIT_CALLS_NR: AtomicU32 = AtomicU32::new(0);
static FILL_BITMAP_COMMIT_FOUND_ANCESTOR_NR: AtomicU32 = AtomicU32::new(0);

/// `struct bb_commit`
#[derive(Default)]
struct BbCommit {
    /// The first entry of the list in C is the last one here.
    reverse_edges: Vec<CommitRef>,
    commit_mask: Option<Bitmap>,
    bitmap: Option<Bitmap>,
    maximal: bool,
    /// The position within the selected array, if selected.
    idx: Option<usize>,
}

/// `struct bitmap_builder`
struct BitmapBuilder {
    data: CommitSlab<BbCommit>,
    commits: Vec<CommitRef>,
}

/// The existing bitmap and the mapping of its objects to the new pack.
type OldBitmap = Option<(Rc<BitmapIndex>, Vec<u32>)>;

/// All commits that are reached from the tips along first parents, each one before
/// its first parent. In C this is a revision walk with `topo_order` and
/// `first_parent_only`; which of these orders is taken does not affect the bitmaps.
fn first_parent_walk(r: &'static Repository, tips: impl Iterator<Item = CommitRef>) -> Vec<CommitRef> {
    let first_parent = |c: CommitRef| c.parents().map(|p| p.item.get());
    // 1 + the number of commits not yet shown whose first parent this is
    let mut indegree: CommitSlab<u32> = CommitSlab::new();
    let mut seen = Vec::new();
    for tip in tips {
        let (mut next, mut child) = (Some(tip), 0);
        while let Some(c) = next {
            let nr = indegree.at(c);
            if *nr != 0 {
                *nr += child;
                break;
            }
            *nr = 1 + child;
            if c.parse(r) != 0 {
                die!("revision walk setup failed");
            }
            seen.push(c);
            next = first_parent(c);
            child = 1;
        }
    }
    let mut ready: Vec<CommitRef> = seen.iter().copied().filter(|c| *indegree.at(*c) == 1).collect();
    let mut order = Vec::with_capacity(seen.len());
    while let Some(c) = ready.pop() {
        order.push(c);
        if let Some(p) = first_parent(c) {
            *indegree.at(p) -= 1;
            if *indegree.at(p) == 1 {
                ready.push(p);
            }
        }
    }
    order
}

impl BitmapWriter {
    /// `bitmap_writer_init()`
    pub fn new(r: &'static Repository, midx: Option<Rc<MultiPackIndex>>) -> BitmapWriter {
        BitmapWriter {
            repo: r,
            types: Default::default(),
            bitmaps: OidMap::default(),
            midx,
            pos_cache: Vec::new(),
            pos_cache_hits: 0,
            pos_cache_misses: 0,
            selected: Vec::new(),
            pseudo_merge_groups: load_pseudo_merges_from_config(r),
            pseudo_merge_commits: OidMap::default(),
            pseudo_merges_nr: 0,
            progress: None,
            show_progress: false,
            pack_checksum: r.hash_algo().null_oid(),
        }
    }

    pub fn show_progress(&mut self, show: bool) {
        self.show_progress = show;
    }

    fn nr_selected_commits(&self) -> usize {
        self.selected.len() - self.pseudo_merges_nr as usize
    }

    fn base_objects(&self) -> u32 {
        self.midx.as_ref().map_or(0, |m| m.total_objects())
    }

    fn display_progress(&mut self, n: u64) {
        if let Some(progress) = &mut self.progress {
            progress.display(n);
        }
    }

    /// `bitmap_writer_build_type_index()`: build the initial type index for the
    /// packfile or multi-pack-index. `index` has the positions of the objects of
    /// `to_pack` in pack order.
    pub fn build_type_index(&mut self, to_pack: &mut PackingData, index: &[usize]) {
        let base_objects = self.base_objects() as usize;
        self.types = Default::default();
        to_pack.in_pack_pos = vec![0; to_pack.objects.len()];
        for (i, &e) in index.iter().enumerate() {
            to_pack.in_pack_pos[e] = i as u32;
            let (oid, oe_type) = (to_pack.objects[e].idx.oid, to_pack.objects[e].type_);
            let real_type = match oe_type {
                Some(ty) if ty.is_object() => Some(ty),
                _ => to_pack.repo.objects().object_type(&oid),
            };
            let types = match real_type {
                Some(ObjectType::Commit) => &mut self.types[0],
                Some(ObjectType::Tree) => &mut self.types[1],
                Some(ObjectType::Blob) => &mut self.types[2],
                Some(ObjectType::Tag) => &mut self.types[3],
                _ => {
                    let nr = |ty: Option<ObjectType>| ty.map_or(-1, |ty| ty as i32);
                    die!("Missing type information for {} ({}/{})", oid, nr(real_type), nr(oe_type));
                }
            };
            types.set(i + base_objects);
        }
    }

    /// `bitmap_writer_has_bitmapped_object_id()`
    pub fn has_bitmapped_object_id(&self, oid: &ObjectId) -> bool {
        self.bitmaps.contains_key(oid)
    }

    /// `bitmap_writer_push_commit()`
    pub fn push_commit(&mut self, commit: CommitRef, pseudo_merge: bool) {
        if !pseudo_merge && self.bitmaps.insert(commit.object.oid, None).is_some() {
            die!("duplicate entry when writing bitmap index: {}", commit.object.oid);
        }
        self.selected.push(BitmappedCommit {
            commit,
            bitmap: None,
            write_as: None,
            pseudo_merge_parents: None,
            xor_offset: 0,
            commit_pos: 0,
            pseudo_merge,
        });
    }

    fn pos_cache_slot(&mut self, to_pack: &PackingData, oid: &ObjectId) -> usize {
        if self.pos_cache.is_empty() {
            let mut nr = BITMAP_POS_MIN_CACHE_SIZE;
            while nr < to_pack.objects.len() && nr < BITMAP_POS_MAX_CACHE_SIZE {
                nr <<= 1;
            }
            self.pos_cache = vec![(self.repo.hash_algo().null_oid(), 0); nr];
        }
        oid.bucket_hash() as usize & (self.pos_cache.len() - 1)
    }

    /// The bit position of an object; `None` after a warning.
    fn find_object_pos(&mut self, to_pack: &PackingData, oid: &ObjectId) -> Option<u32> {
        let slot = self.pos_cache_slot(to_pack, oid);
        let (cached, pos) = &self.pos_cache[slot];
        if pos & BITMAP_POS_CACHE_VALID != 0 && cached == oid {
            self.pos_cache_hits += 1;
            return Some(pos & !BITMAP_POS_CACHE_VALID);
        }
        self.pos_cache_misses += 1;

        let found = match to_pack.find(oid) {
            Some(e) => Some(to_pack.in_pack_pos[e] + self.base_objects()),
            None => self.midx.as_ref().and_then(|m| m.midx_to_pack_pos(m.bsearch(oid)?)),
        };
        let Some(pos) = found else {
            warning!("Failed to write bitmap index. Packfile doesn't have full closure (object {} is missing)", oid);
            return None;
        };
        // otherwise too large to cache
        if pos & BITMAP_POS_CACHE_VALID == 0 {
            self.pos_cache[slot] = (*oid, pos | BITMAP_POS_CACHE_VALID);
        }
        Some(pos)
    }

    fn compute_xor_offsets(&mut self) {
        const MAX_XOR_OFFSET_SEARCH: usize = 10;
        let nr = self.nr_selected_commits();

        if nr > 1 {
            self.selected[..nr].sort_by_key(|stored| stored.commit.date());
            for (i, stored) in self.selected[..nr].iter().enumerate() {
                let oid = &stored.commit.object.oid;
                let Some(at) = self.bitmaps.get_mut(oid) else {
                    BUG!("selected commit missing from bitmap map: {}", oid);
                };
                *at = Some(i);
            }
        }

        for next in 0..self.selected.len() {
            if self.selected[next].pseudo_merge {
                continue;
            }
            let bitmap = |i: usize| self.selected[i].bitmap.as_ref().unwrap_or_else(|| BUG!("a bitmap is missing"));
            let mut best_bitmap = None;
            let mut best_size = bitmap(next).buffer_size();
            let mut best_offset = 0;
            for i in 1..=MAX_XOR_OFFSET_SEARCH.min(next) {
                let mut test_xor = ewah_pool_new();
                ewah_xor(bitmap(next - i), bitmap(next), &mut test_xor);
                if test_xor.buffer_size() < best_size {
                    best_size = test_xor.buffer_size();
                    best_offset = i as u8;
                    if let Some(old) = best_bitmap.replace(test_xor) {
                        ewah_pool_free(old);
                    }
                } else {
                    ewah_pool_free(test_xor);
                }
            }
            self.selected[next].xor_offset = best_offset;
            self.selected[next].write_as = best_bitmap;
        }
    }

    /// `bitmap_builder_init()`
    fn new_builder(&self, old_bitmap: &OldBitmap) -> BitmapBuilder {
        let mut bb = BitmapBuilder { data: CommitSlab::new(), commits: Vec::new() };
        let mut reusable = Vec::new();
        let mut num_maximal = 0;

        for (i, bc) in self.selected[..self.nr_selected_commits()].iter().enumerate() {
            if bc.pseudo_merge {
                BUG!("unexpected pseudo-merge at {}", i);
            }
            let ent = bb.data.at(bc.commit);
            ent.idx = Some(i);
            ent.maximal = true;
            ent.commit_mask.insert(Bitmap::new()).set(i);
        }

        let tips = self.selected[..self.nr_selected_commits()].iter().map(|bc| bc.commit);
        for commit in first_parent_walk(self.repo, tips) {
            let c_ent = bb.data.at(commit);
            // If there is no commit_mask, there is no reason to iterate
            // over this commit; it is not selected (if it were, it would
            // not have a blank commit mask) and all its children have
            // existing bitmaps (see the comment starting with "This commit
            // has an existing bitmap" below), so it does not contribute
            // anything to the final bitmap file or its descendants.
            let Some(commit_mask) = c_ent.commit_mask.take() else { continue };
            let maximal = c_ent.maximal;

            if old_bitmap.as_ref().is_some_and(|(old, _)| old.bitmap_for_commit(commit).is_some()) {
                // This commit has an existing bitmap, so we can
                // get its bits immediately without an object
                // walk. That is, it is reusable as-is and there is no
                // need to continue walking beyond it.
                //
                // Mark it as such and add it to bb.commits separately
                // to avoid allocating a position in the commit mask.
                reusable.push(commit);
                continue;
            }

            if maximal {
                num_maximal += 1;
                bb.commits.push(commit);
            }

            let Some(p) = commit.parents().map(|p| p.item.get()) else { continue };
            let reverse_edges =
                if maximal { vec![commit] } else { c_ent.reverse_edges.iter().rev().copied().collect() };
            let p_ent = bb.data.at(p);
            let (c_not_p, p_not_c) = match &p_ent.commit_mask {
                None => (true, false),
                Some(p_mask) => (commit_mask.is_not_subset(p_mask), p_mask.is_not_subset(&commit_mask)),
            };
            if !c_not_p {
                continue;
            }
            p_ent.commit_mask.get_or_insert_with(Bitmap::new).or(&commit_mask);

            if p_not_c {
                p_ent.maximal = true;
            } else {
                p_ent.maximal = false;
                p_ent.reverse_edges.clear();
            }
            for cc in reverse_edges {
                if maximal || !p_ent.reverse_edges.contains(&cc) {
                    p_ent.reverse_edges.push(cc);
                }
            }
        }

        bb.commits.extend(reusable.into_iter().rev());

        let repo = Some(self.repo);
        trace2::data_intmax("pack-bitmap-write", repo, "num_selected_commits", self.selected.len() as i64);
        trace2::data_intmax("pack-bitmap-write", repo, "num_maximal_commits", num_maximal);
        bb
    }

    fn fill_bitmap_tree(&mut self, to_pack: &PackingData, bitmap: &mut Bitmap, tree: TreeRef, pos: u32) -> bool {
        bitmap.set(pos as usize);

        let buffer = if tree.parse(self.repo) < 0 { None } else { tree.buffer() };
        let Some(buffer) = buffer else { die!("unable to load tree object {}", tree.object.oid) };
        let mut desc = TreeDesc::new(self.repo.hash_algo(), &buffer);
        while let Some(entry) = desc.next_entry() {
            match ObjectType::from_mode(entry.mode) {
                ObjectType::Tree => {
                    let Some(pos) = self.find_object_pos(to_pack, &entry.oid) else { return false };
                    if bitmap.get(pos as usize) {
                        // If our bit is already set, then there
                        // is nothing to do. Both this tree and
                        // all of its children will be set.
                        continue;
                    }
                    let Some(tree) = lookup_tree(self.repo, &entry.oid) else {
                        die!("unable to load tree object {}", entry.oid);
                    };
                    if !self.fill_bitmap_tree(to_pack, bitmap, tree, pos) {
                        return false;
                    }
                }
                ObjectType::Blob => {
                    let Some(pos) = self.find_object_pos(to_pack, &entry.oid) else { return false };
                    bitmap.set(pos as usize);
                }
                // Gitlink, etc; not reachable
                _ => {}
            }
        }
        tree.free_buffer();
        true
    }

    /// Adds everything that is reachable from the commit to the bitmap. False if the
    /// objects are not closed under reachability.
    fn fill_bitmap_commit(
        &mut self,
        to_pack: &PackingData,
        bitmap: &mut Bitmap,
        commit: CommitRef,
        queue: &mut PrioQueue<'_, CommitRef>,
        tree_queue: &mut PrioQueue<'_, TreeRef>,
        old_bitmap: &OldBitmap,
    ) -> bool {
        FILL_BITMAP_COMMIT_CALLS_NR.fetch_add(1, Relaxed);

        queue.put(commit);
        while let Some(c) = queue.get() {
            // If this commit has an old bitmap, then translate that
            // bitmap and add its bits to this one. No need to walk
            // parents or the tree for this commit.
            if let Some((old_bitmap, mapping)) = old_bitmap
                && let Some(old) = old_bitmap.bitmap_for_commit(c)
            {
                let mut remapped = Bitmap::new();
                if rebuild_bitmap(mapping, &old, &mut remapped) {
                    bitmap.or(&remapped);
                    REUSED_BITMAPS_NR.fetch_add(1, Relaxed);
                    continue;
                }
            }

            // If we encounter an ancestor for which we have already
            // computed a bitmap during this build (i.e. a regular
            // selected commit processed earlier in topo order), we can
            // short-circuit the walk: its stored bitmap already covers
            // the commit itself, its tree, and all of its ancestors.
            if c != commit
                && let Some(&Some(at)) = self.bitmaps.get(&c.object.oid)
                && let Some(stored) = &self.selected[at].bitmap
            {
                FILL_BITMAP_COMMIT_FOUND_ANCESTOR_NR.fetch_add(1, Relaxed);
                bitmap.or_ewah(stored);
                continue;
            }

            // Mark ourselves and queue our tree. The commit
            // walk ensures we cover all parents.
            if !c.object.has(BITMAP_PSEUDO_MERGE) {
                // In C, the revision walk of the regular build has parsed
                // what is reachable from the selected commits, and only
                // pseudo-merges reach others.
                if c.parse(self.repo) != 0 {
                    return false;
                }
                let Some(pos) = self.find_object_pos(to_pack, &c.object.oid) else { return false };
                bitmap.set(pos as usize);
                let Some(tree) = c.tree(self.repo) else { return false };
                tree_queue.put(tree);
            }

            for p in list_iter(c.parents()) {
                let Some(pos) = self.find_object_pos(to_pack, &p.object.oid) else { return false };
                if !bitmap.get(pos as usize) {
                    bitmap.set(pos as usize);
                    queue.put(p);
                }
            }
        }

        while let Some(t) = tree_queue.get() {
            let Some(pos) = self.find_object_pos(to_pack, &t.object.oid) else { return false };
            // If our bit is already set, then there is
            // nothing to do. Both this tree and all of its
            // children will be set.
            if !bitmap.get(pos as usize) && !self.fill_bitmap_tree(to_pack, bitmap, t, pos) {
                return false;
            }
        }
        true
    }

    fn build_pseudo_merge_bitmap(
        &mut self,
        to_pack: &PackingData,
        old_bitmap: &OldBitmap,
        merge: CommitRef,
    ) -> Option<EwahBitmap> {
        PSEUDO_MERGE_BITMAP_NR.fetch_add(1, Relaxed);
        PSEUDO_MERGE_BITMAP_PARENTS.fetch_add(list_count(merge.parents()) as u32, Relaxed);

        // reuse_pseudo_merge_bitmap()
        if let Some((old_bitmap, mapping)) = old_bitmap
            && let Some(old) = old_bitmap.pseudo_merge_bitmap_for_commit(merge)
        {
            let mut remapped = Bitmap::new();
            if rebuild_bitmap(mapping, &old, &mut remapped) {
                REUSED_PSEUDO_MERGE_BITMAPS_NR.fetch_add(1, Relaxed);
                return Some(remapped.to_ewah());
            }
        }

        let mut bitmap = Bitmap::new();
        let (mut queue, mut tree_queue) = (PrioQueue::new_lifo(), PrioQueue::new_lifo());
        self.fill_bitmap_commit(to_pack, &mut bitmap, merge, &mut queue, &mut tree_queue, old_bitmap)
            .then(|| bitmap.to_ewah())
    }

    fn build_pseudo_merge_bitmaps(
        &mut self,
        to_pack: &PackingData,
        old_bitmap: &OldBitmap,
        nr_stored: &mut u64,
    ) -> bool {
        if self.pseudo_merges_nr == 0 {
            return true;
        }
        let repo = Some(self.repo);
        trace2::region_enter("pack-bitmap-write", "building_pseudo_merge_bitmaps", repo);
        let ok = (self.nr_selected_commits()..self.selected.len()).all(|i| {
            if !self.selected[i].pseudo_merge {
                BUG!("found non-pseudo merge commit at {}", i);
            }
            let merge = self.selected[i].commit;
            let mut parents = Bitmap::new();
            for p in list_iter(merge.parents()) {
                let Some(pos) = self.find_object_pos(to_pack, &p.object.oid) else { return false };
                parents.set(pos as usize);
            }
            self.selected[i].pseudo_merge_parents = Some(parents.to_ewah());
            self.selected[i].bitmap = self.build_pseudo_merge_bitmap(to_pack, old_bitmap, merge);
            if self.selected[i].bitmap.is_none() {
                return false;
            }
            *nr_stored += 1;
            self.display_progress(*nr_stored);
            true
        });
        trace2::region_leave("pack-bitmap-write", "building_pseudo_merge_bitmaps", repo);
        for (key, nr) in [
            ("pseudo_merge_bitmap_nr", &PSEUDO_MERGE_BITMAP_NR),
            ("building_bitmaps_pseudo_merge_reused", &REUSED_PSEUDO_MERGE_BITMAPS_NR),
            ("pseudo_merge_bitmap_parents", &PSEUDO_MERGE_BITMAP_PARENTS),
        ] {
            trace2::data_intmax("pack-bitmap-write", repo, key, i64::from(nr.load(Relaxed)));
        }
        ok
    }

    fn store_selected(&mut self, idx: usize, bitmap: &Bitmap, commit: CommitRef) {
        self.selected[idx].bitmap = Some(bitmap.to_ewah());
        let Some(at) = self.bitmaps.get_mut(&commit.object.oid) else {
            die!("attempted to store non-selected commit: '{}'", commit.object.oid);
        };
        *at = Some(idx);
    }

    /// `bitmap_writer_build()`: compute the actual bitmaps. False if the objects are
    /// not closed under reachability.
    pub fn build(&mut self, to_pack: &mut PackingData) -> bool {
        let repo = Some(self.repo);
        let mut nr_stored = 0; // for progress
        let mut queue = PrioQueue::new(|a: &CommitRef, b: &CommitRef| compare_commits_by_gen_then_commit_date(*a, *b));
        let mut tree_queue = PrioQueue::new_lifo();
        let mut closed = true; // until proven otherwise

        if self.show_progress {
            self.progress = Some(start_progress(self.repo, "Building bitmaps", self.selected.len() as u64));
        }
        self.pos_cache_hits = 0;
        self.pos_cache_misses = 0;

        trace2::region_enter("pack-bitmap-write", "building_bitmaps_total", repo);

        let old_bitmap: OldBitmap = prepare_bitmap_git(to_pack.repo).map(|old| {
            let mapping = old.create_bitmap_mapping(to_pack);
            (old, mapping)
        });

        let mut bb = self.new_builder(&old_bitmap);
        for commit in std::mem::take(&mut bb.commits).into_iter().rev() {
            let ent = bb.data.at(commit);
            let mut bitmap = ent.bitmap.take().unwrap_or_default();
            let (idx, reverse_edges) = (ent.idx, std::mem::take(&mut ent.reverse_edges));

            if !self.fill_bitmap_commit(to_pack, &mut bitmap, commit, &mut queue, &mut tree_queue, &old_bitmap) {
                closed = false;
                break;
            }

            if let Some(idx) = idx {
                self.store_selected(idx, &bitmap, commit);
                nr_stored += 1;
                self.display_progress(nr_stored);
            }

            // The first child without a bitmap takes this one over.
            let mut reused = None;
            for child in reverse_edges.into_iter().rev() {
                match &mut bb.data.at(child).bitmap {
                    Some(child_bitmap) => child_bitmap.or(&bitmap),
                    None if reused.is_some() => bb.data.at(child).bitmap = Some(bitmap.clone()),
                    None => reused = Some(child),
                }
            }
            if let Some(child) = reused {
                bb.data.at(child).bitmap = Some(bitmap);
            }
        }
        if closed && !self.build_pseudo_merge_bitmaps(to_pack, &old_bitmap, &mut nr_stored) {
            closed = false;
        }
        drop(old_bitmap);

        trace2::region_leave("pack-bitmap-write", "building_bitmaps_total", repo);
        for (key, nr) in [
            ("building_bitmaps_reused", u64::from(REUSED_BITMAPS_NR.load(Relaxed))),
            ("fill_bitmap_commit_calls_nr", u64::from(FILL_BITMAP_COMMIT_CALLS_NR.load(Relaxed))),
            ("fill_bitmap_commit_found_ancestor_nr", u64::from(FILL_BITMAP_COMMIT_FOUND_ANCESTOR_NR.load(Relaxed))),
            ("bitmap_pos_cache_hits", self.pos_cache_hits),
            ("bitmap_pos_cache_misses", self.pos_cache_misses),
        ] {
            trace2::data_intmax("pack-bitmap-write", repo, key, nr as i64);
        }

        if let Some(progress) = self.progress.take() {
            progress.stop();
        }
        if closed {
            self.compute_xor_offsets();
        }
        closed
    }

    /// `bitmap_writer_select_commits()`: select the commits that will be bitmapped.
    pub fn select_commits(&mut self, to_pack: &PackingData, mut indexed_commits: Vec<CommitRef>) {
        indexed_commits.sort_by_key(|c| std::cmp::Reverse(c.date()));

        if indexed_commits.len() < 100 {
            for commit in indexed_commits {
                self.push_commit(commit, false);
            }
            select_pseudo_merges(self, to_pack);
            return;
        }

        if self.show_progress {
            self.progress = Some(start_progress(self.repo, "Selecting bitmap commits", 0));
        }
        let mut i = 0;
        loop {
            let next = next_commit_index(i);
            if i + next >= indexed_commits.len() {
                break;
            }
            let mut chosen = indexed_commits[i + next];
            if next > 0 {
                for &cm in &indexed_commits[i..=i + next] {
                    if cm.object.has(NEEDS_BITMAP) {
                        chosen = cm;
                        break;
                    }
                    if cm.parents().is_some_and(|p| p.next.get().is_some()) {
                        chosen = cm;
                    }
                }
            }
            self.push_commit(chosen, false);
            i += next + 1;
            self.display_progress(i as u64);
        }
        if let Some(progress) = self.progress.take() {
            progress.stop();
        }
        select_pseudo_merges(self, to_pack);
    }

    fn write_selected_commits_v1(&self, f: &mut Hashfile) -> Vec<u64> {
        let write = |stored: &BitmappedCommit| {
            if stored.pseudo_merge {
                BUG!("unexpected pseudo-merge among selected: {}", stored.commit.object.oid);
            }
            let offset = f.total();
            f.write_be32(stored.commit_pos);
            f.write_u8(stored.xor_offset);
            f.write_u8(0); // flags
            dump_bitmap(f, stored.write_as.as_ref().or(stored.bitmap.as_ref()));
            offset
        };
        self.selected[..self.nr_selected_commits()].iter().map(write).collect()
    }

    fn write_pseudo_merges(&mut self, to_pack: &PackingData, f: &mut Hashfile) {
        const EXTENDED: u64 = 1 << 63;
        let start = f.total();
        let mut pseudo_merge_ofs = Vec::new();
        for (i, merge) in self.selected[self.nr_selected_commits()..].iter().enumerate() {
            if !merge.pseudo_merge {
                BUG!("found non-pseudo merge commit at {}", i);
            }
            if merge.pseudo_merge_parents.is_none() || merge.bitmap.is_none() {
                BUG!("missing pseudo-merge bitmap for commit {}", merge.commit.object.oid);
            }
            pseudo_merge_ofs.push(f.total());
            dump_bitmap(f, merge.pseudo_merge_parents.as_ref());
            dump_bitmap(f, merge.bitmap.as_ref());
        }

        let table_start = f.total();
        let commits = std::mem::take(&mut self.pseudo_merge_commits);
        let mut next_ext = table_start + commits.len() as u64 * 12;

        // Sort the commits by their bit position so that the lookup
        // table can be binary searched by the reader (see
        // find_pseudo_merge()).
        let mut table: Vec<(u32, &Vec<u32>)> =
            commits.iter().map(|(oid, merges)| (self.find_object_pos(to_pack, oid).unwrap_or(0), merges)).collect();
        table.sort();

        // write lookup table (non-extended)
        for (pos, merges) in &table {
            f.write_be32(*pos);
            if let [merge] = merges[..] {
                f.write_be64(pseudo_merge_ofs[merge as usize]);
            } else {
                if next_ext & EXTENDED != 0 {
                    die!("too many pseudo-merges");
                }
                f.write_be64(next_ext | EXTENDED);
                next_ext += 4 + 8 * merges.len() as u64;
            }
        }

        // write lookup table (extended)
        for (_, merges) in table.iter().filter(|(_, merges)| merges.len() > 1) {
            f.write_be32(merges.len() as u32);
            for &merge in merges.iter() {
                f.write_be64(pseudo_merge_ofs[merge as usize]);
            }
        }

        // write positions for all pseudo merges
        for ofs in &pseudo_merge_ofs {
            f.write_be64(*ofs);
        }
        f.write_be32(self.pseudo_merges_nr);
        f.write_be32(commits.len() as u32);
        f.write_be64(table_start - start);
        f.write_be64(f.total() - start + 8);
        self.pseudo_merge_commits = commits;
    }

    fn write_lookup_table(&self, f: &mut Hashfile, offsets: &[u64]) {
        let nr = self.nr_selected_commits();
        // At the end of this sort table[j] = i means that the i'th
        // bitmap corresponds to j'th bitmapped commit (among the selected
        // commits) in lex order of OIDs.
        let mut table: Vec<usize> = (0..nr).collect();
        table.sort_by_key(|&i| self.selected[i].commit_pos);

        // table_inv helps us discover that relationship (i'th bitmap
        // to j'th commit by j = table_inv[i])
        let mut table_inv = vec![0; nr];
        for (j, &i) in table.iter().enumerate() {
            table_inv[i] = j as u32;
        }

        trace2::region_enter("pack-bitmap-write", "writing_lookup_table", Some(self.repo));
        for &i in &table {
            let selected = &self.selected[i];
            // The index (in the bitmap entries) of the corresponding xor
            // bitmap needs to be converted into lookup table's index.
            let xor_row = match selected.xor_offset {
                0 => u32::MAX,
                xor_offset => table_inv[i - usize::from(xor_offset)],
            };
            f.write_be32(selected.commit_pos);
            f.write_be64(offsets[i]);
            f.write_be32(xor_row);
        }
        trace2::region_leave("pack-bitmap-write", "writing_lookup_table", Some(self.repo));
    }

    /// `bitmap_writer_set_checksum()`
    pub fn set_checksum(&mut self, checksum: &ObjectId) {
        self.pack_checksum = *checksum;
    }

    /// `bitmap_writer_finish()`: write the bitmap index to disk. `index` has the
    /// positions of the objects of `to_pack` sorted by name.
    pub fn finish(&mut self, to_pack: &PackingData, index: &[usize], filename: &[u8], mut options: u16) {
        let (fd, tmp_file) = self.repo.objects().mkstemp("pack/tmp_bitmap_XXXXXX");
        if self.pseudo_merges_nr != 0 {
            options |= BITMAP_OPT_PSEUDO_MERGES;
        }
        let nr = self.nr_selected_commits();
        let mut f = Hashfile::new(self.repo.hash_algo(), fd, &tmp_file);
        f.write(BITMAP_IDX_SIGNATURE);
        f.write(&1u16.to_be_bytes()); // version
        f.write(&(BITMAP_OPT_FULL_DAG | options).to_be_bytes());
        f.write_be32(nr as u32);
        f.write(self.pack_checksum.raw());
        for bitmap in &self.types {
            dump_bitmap(&mut f, Some(bitmap));
        }

        let base_objects = self.base_objects();
        for stored in &mut self.selected[..nr] {
            let pos = oid_pos(&stored.commit.object.oid, index.len(), |i| to_pack.objects[index[i]].idx.oid);
            stored.commit_pos =
                pos.unwrap_or_else(|_| BUG!("trying to write commit not in index")) as u32 + base_objects;
        }

        let offsets = self.write_selected_commits_v1(&mut f);
        if options & BITMAP_OPT_PSEUDO_MERGES != 0 {
            self.write_pseudo_merges(to_pack, &mut f);
        }
        if options & BITMAP_OPT_LOOKUP_TABLE != 0 {
            self.write_lookup_table(&mut f, &offsets);
        }
        if options & BITMAP_OPT_HASH_CACHE != 0 {
            for &e in index {
                f.write_be32(to_pack.objects[e].hash);
            }
        }

        f.finalize(FSYNC_COMPONENT_PACK_METADATA, CSUM_HASH_IN_STREAM | CSUM_FSYNC | CSUM_CLOSE);

        if adjust_shared_perm(self.repo, &tmp_file) != 0 {
            die_errno!("unable to make temporary bitmap file readable");
        }
        if rename(&tmp_file, filename) != 0 {
            die_errno!("unable to rename temporary bitmap file to '{}'", b(filename));
        }
    }
}

fn next_commit_index(idx: usize) -> usize {
    const MIN_COMMITS: usize = 100;
    const MAX_COMMITS: usize = 5000;
    const MUST_REGION: usize = 100;
    const MIN_REGION: usize = 20000;

    if idx <= MUST_REGION {
        return 0;
    }
    if idx <= MIN_REGION {
        return (idx - MUST_REGION).min(MIN_COMMITS);
    }
    (idx - MIN_REGION).clamp(MIN_COMMITS, MAX_COMMITS)
}

fn dump_bitmap(f: &mut Hashfile, bitmap: Option<&EwahBitmap>) {
    let write = |data: &[u8]| {
        // this will die on error
        f.write(data);
        true
    };
    if bitmap.and_then(|bitmap| bitmap.serialize_to(write)).is_none() {
        die!("Failed to write bitmap index");
    }
}
