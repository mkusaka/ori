//! An index in two files, most of it in a base that is shared between writes.
//! Ported from split-index.c.

use crate::ewah::EwahBitmap;
use crate::hash::{HashAlgo, ObjectId};
use crate::read_cache::*;
use crate::usage::{b, set_c_format};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// `struct split_index`
pub struct SplitIndex {
    pub base_oid: Cell<ObjectId>,
    pub base: RefCell<Option<Rc<IndexState>>>,
    pub delete_bitmap: RefCell<Option<EwahBitmap>>,
    pub replace_bitmap: RefCell<Option<EwahBitmap>>,
    /// The entries of the index while others are in their place.
    saved_cache: RefCell<Vec<CeRef>>,
}

/// The content of the "link" extension.
pub struct LinkExtension {
    base_oid: ObjectId,
    delete_bitmap: Option<EwahBitmap>,
    replace_bitmap: Option<EwahBitmap>,
}

/// Parses the "link" extension; may be called by any thread.
pub fn read_link_extension(data: &[u8], algo: HashAlgo) -> Option<LinkExtension> {
    let Some((oid, mut data)) = data.split_at_checked(algo.rawsz()) else {
        error!("corrupt link extension (too short)");
        return None;
    };
    let base_oid = ObjectId::from_raw(oid, algo);
    if data.is_empty() {
        return Some(LinkExtension { base_oid, delete_bitmap: None, replace_bitmap: None });
    }
    let mut read = |what: &str| {
        let mut bitmap = EwahBitmap::new();
        let Some(len) = bitmap.read_mmap(data) else {
            set_c_format(format_args!("corrupt {what} bitmap in link extension"));
            error!("corrupt {} bitmap in link extension", what);
            return None;
        };
        data = &data[len..];
        Some(bitmap)
    };
    let delete_bitmap = read("delete")?;
    let replace_bitmap = read("replace")?;
    if !data.is_empty() {
        error!("garbage at the end of link extension");
        return None;
    }
    Some(LinkExtension { base_oid, delete_bitmap: Some(delete_bitmap), replace_bitmap: Some(replace_bitmap) })
}

impl SplitIndex {
    pub fn write_link_extension(&self, sb: &mut Vec<u8>) {
        sb.extend_from_slice(self.base_oid.get().raw());
        for bitmap in [&self.delete_bitmap, &self.replace_bitmap] {
            if let Some(bitmap) = &*bitmap.borrow() {
                bitmap.serialize_strbuf(sb);
            }
        }
    }
}

/// To keep track of the shared entries between `istate->base->cache[]` and
/// `istate->cache[]`, base entry position is stored in each base entry. All
/// positions start from 1 instead of 0, which is reserved to say "this is a new
/// entry".
fn mark_base_index_entries(base: &IndexState) {
    for (i, ce) in base.entries().iter().enumerate() {
        ce.index.set(i as u32 + 1);
    }
}

/// `compare_ce_content()`: whether the stat data and the object name are the
/// same. As in C, the mode and the flags are not looked at.
fn same_ce_content(a: &CacheEntry, b: &CacheEntry) -> bool {
    a.stat_data.get() == b.stat_data.get() && a.oid() == b.oid()
}

impl IndexState {
    pub fn init_split_index(&self) -> Rc<SplitIndex> {
        let null_oid = self.repo.hash_algo().null_oid();
        let mut split_index = self.split_index.borrow_mut();
        split_index
            .get_or_insert_with(|| {
                if self.is_sparse() {
                    die!("cannot use split index with a sparse index");
                }
                Rc::new(SplitIndex {
                    base_oid: Cell::new(null_oid),
                    base: RefCell::default(),
                    delete_bitmap: RefCell::default(),
                    replace_bitmap: RefCell::default(),
                    saved_cache: RefCell::default(),
                })
            })
            .clone()
    }

    pub(crate) fn apply_link_extension(&self, link: LinkExtension) {
        let si = self.init_split_index();
        si.base_oid.set(link.base_oid);
        *si.delete_bitmap.borrow_mut() = link.delete_bitmap;
        *si.replace_bitmap.borrow_mut() = link.replace_bitmap;
    }

    /// Makes a new base of all entries and returns it.
    pub(crate) fn move_cache_to_base_index(&self) -> Rc<IndexState> {
        let base = IndexState::new(self.repo);
        base.version.set(self.version.get());
        // zero timestamp disables racy test in ce_write_index()
        base.timestamp.set(self.timestamp.get());
        // The pool moves with the entries.
        base.pool.swap(&self.pool);
        *base.cache.borrow_mut() = self.entries().to_vec();
        mark_base_index_entries(&base);
        for ce in base.entries().iter() {
            ce.clear_flags(CE_UPDATE_IN_BASE);
        }
        let base = Rc::new(base);
        *self.init_split_index().base.borrow_mut() = Some(base.clone());
        base
    }

    /// `replace_entry()`
    fn replace_entry(&self, pos: usize, saved_cache: &[CeRef], nr_replacements: usize) {
        let cache = self.entries();
        let Some(dst) = cache.get(pos) else {
            die!("position for replacement {} exceeds base index size {}", pos as i32, cache.len());
        };
        let Some(src) = saved_cache.get(nr_replacements) else {
            die!("too many replacements ({} vs {})", nr_replacements, saved_cache.len());
        };
        if dst.has(CE_REMOVE) {
            die!("entry {} is marked as both replaced and deleted", pos as i32);
        }
        if src.namelen() != 0 {
            die!("corrupt link extension, entry {} should have zero length name", pos as i32);
        }
        src.index.set(pos as u32 + 1);
        src.set_flags(CE_UPDATE_IN_BASE);
        dst.copy_from(src);
    }

    /// Combines the entries that were read with those of the base.
    pub(crate) fn merge_base_index(&self) {
        let si = self.init_split_index();
        let base = si.base.borrow().clone().unwrap_or_else(|| BUG!("a split index without a base"));
        mark_base_index_entries(&base);
        let saved_cache = self.cache.replace(base.entries().to_vec());

        // Without bitmaps there is nothing to change, where C crashes.
        let (mut nr_deletions, mut nr_replacements) = (0, 0);
        if let Some(bitmap) = si.replace_bitmap.take() {
            bitmap.each_bit(|pos| {
                self.replace_entry(pos, &saved_cache, nr_replacements);
                nr_replacements += 1;
            });
        }
        if let Some(bitmap) = si.delete_bitmap.take() {
            bitmap.each_bit(|pos| {
                let cache = self.entries();
                let Some(ce) = cache.get(pos) else {
                    die!("position for delete {} exceeds base index size {}", pos as i32, cache.len());
                };
                ce.set_flags(CE_REMOVE);
                nr_deletions += 1;
            });
        }
        if nr_deletions != 0 {
            self.remove_marked_entries(false);
        }

        for (i, ce) in saved_cache.into_iter().enumerate().skip(nr_replacements) {
            if ce.namelen() == 0 {
                die!("corrupt link extension, entry {} should have non-zero length name", i);
            }
            // We may have to replay what merge-recursive.c:update_stages() does,
            // which has the last flag on.
            self.add_entry(ce, ADD_CACHE_OK_TO_ADD | ADD_CACHE_KEEP_CACHE_TREE | ADD_CACHE_SKIP_DFCHECK);
        }
    }

    /// Finds the position of a shared entry of the index in the base, or marks it
    /// as a new one. An entry of the base that has to be written to the split
    /// index gets `CE_UPDATE_IN_BASE`.
    fn mark_shared_entry(&self, ce: &CeRef, base_cache: &mut [CeRef]) {
        if ce.index.get() == 0 {
            // During simple update index operations this is a cache entry that is
            // not present in the shared index.  It will be added to the split
            // index.
            //
            // However, it might also represent a file that already has a cache
            // entry in the shared index, but a new index has just been
            // constructed by unpack_trees(), and this entry now refers to
            // different content than what was recorded in the original index, e.g.
            // during 'read-tree -m HEAD^' or 'checkout HEAD^'.  In this case the
            // original entry in the shared index will be marked as deleted, and
            // this entry will be added to the split index.
            return;
        }
        let nr = base_cache.len();
        let Some(base) = base_cache.get_mut(ce.index.get() as usize - 1) else {
            BUG!("ce refers to a shared ce at {}, which is beyond the shared index size {}", ce.index.get(), nr);
        };
        ce.set_flags(CE_MATCHED); // or "shared"
        let racy = || !ce.uptodate() && self.is_racy_timestamp(ce);
        if ce.is(base) {
            // The entry is present in the shared index.
            //
            // It may already be marked for inclusion in the split index, either
            // because the corresponding file was modified and the cached stat
            // data was refreshed, or because there is already a replacement entry
            // in the split index.
            //
            // A racily clean cache entry stored only in the shared index must be
            // added to the split index, so the subsequent do_write_index() can
            // smudge its stat data.
            //
            // Otherwise it was not refreshed. Just leave it there.
            if !ce.has(CE_UPDATE_IN_BASE) && racy() {
                ce.set_flags(CE_UPDATE_IN_BASE);
            }
            return;
        }
        if !ce.same_name(base) {
            ce.index.set(0);
            return;
        }
        // This is the copy of a cache entry that is present in the shared index,
        // created by unpack_trees() while it constructed a new index.
        //
        // Thoroughly compare the cached data to see whether it should be marked
        // for inclusion in the split index. This comparison might be unnecessary,
        // as code paths modifying the cached data do set CE_UPDATE_IN_BASE as well.
        if !ce.has(CE_UPDATE_IN_BASE) && (racy() || !same_ce_content(ce, base)) {
            ce.set_flags(CE_UPDATE_IN_BASE);
        }
        *base = ce.clone();
    }

    /// Puts only the entries that are not shared into the index, for writing.
    pub(crate) fn prepare_to_write_split_index(&self) {
        let si = self.init_split_index();
        let mut entries: Vec<CeRef> = Vec::new();
        let (mut delete, mut replace) = (EwahBitmap::new(), EwahBitmap::new());
        let base = si.base.borrow().clone();
        if let Some(base) = &base {
            // Go through istate->cache[] and mark CE_MATCHED to entry with
            // positive index. We'll go through base->cache[] later to delete all
            // entries in base that are not marked with either CE_MATCHED or
            // CE_UPDATE_IN_BASE. If istate->cache[i] is a duplicate, deduplicate
            // it.
            let mut base_cache = base.cache.borrow_mut();
            for ce in self.entries().iter() {
                self.mark_shared_entry(ce, &mut base_cache);
            }
            for (i, ce) in base_cache.iter().enumerate() {
                if ce.has(CE_REMOVE) || !ce.has(CE_MATCHED) {
                    delete.set(i);
                } else if ce.has(CE_UPDATE_IN_BASE) {
                    replace.set(i);
                    ce.set_flags(CE_STRIP_NAME);
                    entries.push(ce.clone());
                }
                if ce.oid().is_null() {
                    self.drop_cache_tree.set(true);
                }
            }
        }
        *si.delete_bitmap.borrow_mut() = Some(delete);
        *si.replace_bitmap.borrow_mut() = Some(replace);

        for ce in self.entries().iter() {
            if (base.is_none() || ce.index.get() == 0) && !ce.has(CE_REMOVE) {
                assert!(!ce.has(CE_STRIP_NAME), "'{}' is written without its name", b(ce.name()));
                entries.push(ce.clone());
            }
            ce.clear_flags(CE_MATCHED);
        }
        *si.saved_cache.borrow_mut() = self.cache.replace(entries);
    }

    pub(crate) fn finish_writing_split_index(&self) {
        let si = self.init_split_index();
        *si.delete_bitmap.borrow_mut() = None;
        *si.replace_bitmap.borrow_mut() = None;
        *self.cache.borrow_mut() = si.saved_cache.take();
    }

    /// The base index, if `ce` once was at a position that it has.
    fn base_of(&self, ce: &CacheEntry) -> Option<(Rc<IndexState>, usize)> {
        let pos = (ce.index.get() as usize).checked_sub(1)?;
        let base = self.split_index.borrow().as_ref()?.base.borrow().clone()?;
        (pos < base.nr()).then_some((base, pos))
    }

    /// An entry that is still in the base index is marked as removed.
    pub(crate) fn save_or_free_index_entry(&self, ce: &CeRef) {
        if self.base_of(ce).is_some_and(|(base, pos)| ce.is(&base.entries()[pos])) {
            ce.set_flags(CE_REMOVE);
        }
    }

    pub(crate) fn replace_index_entry_in_base(&self, old: &CacheEntry, new: &CeRef) {
        if let Some((base, pos)) = self.base_of(old) {
            new.index.set(old.index.get());
            base.cache.borrow_mut()[pos] = new.clone();
        }
    }

    pub fn add_split_index(&self) {
        if self.split_index.borrow().is_none() {
            self.init_split_index();
            self.mark_changed(SPLIT_INDEX_ORDERED);
        }
    }

    pub fn remove_split_index(&self) {
        if self.split_index.take().is_some() {
            self.mark_changed(SOMETHING_CHANGED);
        }
    }
}
