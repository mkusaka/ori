//! Adding, removing and sorting the entries of an index. Ported from read-cache.c. compat/verify/index.rs proves what the
//! attributes for Verus say, which other compilers do not see.

use super::order::{cache_name_stage_compare, name_stage_search};
use std::cmp::Ordering;
#[cfg(verus_only)]
use {crate::*, vstd::prelude::*};

// Options of `add_entry()`
#[cfg_attr(verus_only, verus_verify)]
pub const ADD_CACHE_OK_TO_ADD: u32 = 1;
/// Ok to replace file/directory.
#[cfg_attr(verus_only, verus_verify)]
pub const ADD_CACHE_OK_TO_REPLACE: u32 = 2;
/// Ok to skip DF conflict checks.
#[cfg_attr(verus_only, verus_verify)]
pub const ADD_CACHE_SKIP_DFCHECK: u32 = 4;
/// Append only.
#[cfg_attr(verus_only, verus_verify)]
pub const ADD_CACHE_JUST_APPEND: u32 = 8;
/// Do not replace existing ones.
#[cfg_attr(verus_only, verus_verify)]
pub const ADD_CACHE_NEW_ONLY: u32 = 16;
/// Do not invalidate cache-tree.
#[cfg_attr(verus_only, verus_verify)]
pub const ADD_CACHE_KEEP_CACHE_TREE: u32 = 32;

#[cfg(verus_only)]
verus! {

broadcast use crate::index_order_laws;

pub trait IndexEntry: Sized {
    /// What the order of the index and the conflicts between entries depend on. It does not change here.
    spec fn item(&self) -> Item;

    /// The memory of the name.
    spec fn bytes<'a>(&self) -> &'a [u8];

    proof fn bytes_are_the_name(&self)
        ensures
            self.bytes()@ == self.item().name,
    ;

    fn name(&self) -> (ret: &[u8])
        ensures
            ret@ == self.item().name,
    ;

    fn stage(&self) -> (ret: u32)
        ensures
            ret == self.item().stage,
    ;

    fn is_removed(&self) -> (ret: bool)
        ensures
            ret == self.item().removed,
    ;

    fn is_sparse_dir(&self) -> (ret: bool)
        ensures
            ret == self.item().sparse_dir,
    ;
}

pub trait Entries: Sized {
    type Entry: IndexEntry;

    type Oid;

    /// The entries of the index.
    spec fn items(&self) -> Seq<Item>;

    spec fn sparse(&self) -> bool;

    /// The cache tree.
    spec fn tree(&self) -> Option<CacheTree<Self::Oid>>;

    /// The entries of the full index that a sparse one stands for.
    spec fn full(&self) -> Seq<Item>;

    fn nr(&self) -> (ret: usize)
        ensures
            ret == self.items().len(),
    ;

    fn get(&self, i: usize) -> (ret: Option<Self::Entry>)
        ensures
            self.items().len() <= usize::MAX,
            match ret {
                Some(ce) => i < self.items().len() && ce.item() == self.items()[i as int],
                None => i >= self.items().len(),
            },
    ;

    /// `find()` on the entries.
    fn find(&self, name: &[u8], stage: u32, expand_sparse: bool) -> (ret: Option<Result<usize, usize>>)
        requires
            increasing(self.items()),
        ensures
            finds(self.items(), name@, stage, expand_sparse && self.sparse(), ret),
    ;

    fn ensure_full(&mut self)
        ensures
            final(self).items() == old(self).full(),
            increasing(old(self).items()) ==> increasing(final(self).items()),
            !final(self).sparse(),
            final(self).tree() matches Some(it) ==> fits(it, Seq::empty(), final(self).items()),
    ;

    fn remove_entry_at(&mut self, pos: usize) -> (ret: bool)
        requires
            pos < old(self).items().len(),
        ensures
            final(self).items() == old(self).items().remove(pos as int),
            final(self).tree() == old(self).tree(),
            final(self).sparse() == old(self).sparse(),
            ret == (pos < final(self).items().len()),
    ;

    fn replace_entry_at(&mut self, pos: usize, ce: &Self::Entry)
        requires
            pos < old(self).items().len(),
        ensures
            final(self).items() == old(self).items().update(pos as int, ce.item()),
            final(self).tree() == old(self).tree(),
    ;

    fn insert_entry_at(&mut self, pos: usize, ce: &Self::Entry)
        requires
            pos <= old(self).items().len(),
        ensures
            final(self).items() == old(self).items().insert(pos as int, ce.item()),
            final(self).tree() == old(self).tree(),
    ;

    fn invalidate_cache_tree(&mut self, ce: &Self::Entry)
        ensures
            final(self).items() == old(self).items(),
            final(self).sparse() == old(self).sparse(),
            tree_invalidated(old(self).tree(), final(self).tree(), ce.item().name),
    ;

    fn finish_removal(&mut self, ce: &Self::Entry)
        ensures
            final(self).items() == old(self).items(),
            final(self).sparse() == old(self).sparse(),
            final(self).tree() == old(self).tree(),
    ;

    fn invalidate_untracked(&mut self, ce: &Self::Entry)
        ensures
            final(self).items() == old(self).items(),
            final(self).sparse() == old(self).sparse(),
            final(self).tree() == old(self).tree(),
    ;

    fn untracked_add(&mut self, ce: &Self::Entry)
        ensures
            final(self).items() == old(self).items(),
            final(self).sparse() == old(self).sparse(),
            final(self).tree() == old(self).tree(),
    ;

    fn is_valid_path(ce: &Self::Entry) -> (ret: bool)
        ensures
            ret ==> no_empty_component(ce.item().name),
    ;

    fn invalid_path(ce: &Self::Entry);

    fn both_file_and_directory(ce: &Self::Entry);

    fn renamed(&self, old: &Self::Entry, new_name: &[u8]) -> (ret: Self::Entry)
        ensures
            ret.item() == (Item { name: new_name@, ..old.item() }),
    ;

    fn refreshed(&mut self, ce: Self::Entry) -> (ret: Self::Entry)
        ensures
            final(self).items() == old(self).items(),
            final(self).sparse() == old(self).sparse(),
            final(self).tree() == old(self).tree(),
            ret.item() == ce.item(),
    ;
}

}

/// What the order of the index and the conflicts between entries depend on.
#[cfg(not(verus_only))]
pub trait IndexEntry: Sized {
    fn name(&self) -> &[u8];
    fn stage(&self) -> u32;
    /// Whether `CE_REMOVE` is set.
    fn is_removed(&self) -> bool;
    fn is_sparse_dir(&self) -> bool;
}

/// The index as it is seen here. Only the functions that say so change the list of its entries.
#[cfg(not(verus_only))]
pub trait Entries: Sized {
    type Entry: IndexEntry;
    /// `istate->cache_nr`
    fn nr(&self) -> usize;
    /// `istate->cache[i]`, or `None` past the end.
    fn get(&self, i: usize) -> Option<Self::Entry>;
    /// `find()` on the entries, with whether the index is sparse.
    fn find(&self, name: &[u8], stage: u32, expand_sparse: bool) -> Option<Result<usize, usize>>;
    /// `ensure_full_index()`: replaces the entries.
    fn ensure_full(&mut self);
    /// `remove_index_entry_at()`: returns whether there are more entries to go.
    fn remove_entry_at(&mut self, pos: usize) -> bool;
    /// `replace_index_entry()`
    fn replace_entry_at(&mut self, pos: usize, ce: &Self::Entry);
    /// Puts an entry in front of the one at `pos`.
    fn insert_entry_at(&mut self, pos: usize, ce: &Self::Entry);
    /// `cache_tree_invalidate_path()`
    fn invalidate_cache_tree(&mut self, ce: &Self::Entry);
    /// `remove_name_hash()` followed by `save_or_free_index_entry()`
    fn finish_removal(&mut self, ce: &Self::Entry);
    /// `untracked_cache_remove_from_index()`
    fn invalidate_untracked(&mut self, ce: &Self::Entry);
    /// `untracked_cache_add_to_index()`
    fn untracked_add(&mut self, ce: &Self::Entry);
    /// `verify_path_internal()`
    fn is_valid_path(ce: &Self::Entry) -> bool;
    /// Reports it.
    fn invalid_path(ce: &Self::Entry);
    /// Reports it.
    fn both_file_and_directory(ce: &Self::Entry);
    /// A copy with another name.
    fn renamed(&self, old: &Self::Entry, new_name: &[u8]) -> Self::Entry;
    /// The entry with the present stat information, if the file has not changed.
    fn refreshed(&mut self, ce: Self::Entry) -> Self::Entry;
}

/// Like `strcmp_offset()`: the length of what two names have in common.
#[cfg_attr(verus_only, verus_spec(ret =>
    ensures
        ret <= a.len(),
        ret <= b.len(),
        a@.subrange(0, ret as int) == b@.subrange(0, ret as int),
        ret < a.len() && ret < b.len() ==> a@[ret as int] != b@[ret as int],
))]
fn common_len(a: &[u8], b: &[u8]) -> usize {
    let mut len = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            len <= a.len(),
            len <= b.len(),
            a@.subrange(0, len as int) =~= b@.subrange(0, len as int),
        decreases a.len() - len,
    ))]
    while len < a.len() && len < b.len() && a[len] == b[len] {
        len += 1;
    }
    len
}

/// Whether `name` begins with `dir`.
#[cfg_attr(verus_only, verus_spec(ret => ensures ret == begins_with(name@, dir@)))]
pub fn starts_with(name: &[u8], dir: &[u8]) -> bool {
    if name.len() < dir.len() {
        return false;
    }
    #[cfg(verus_only)]
    proof! { slice_order_equal(name@.subrange(0, dir.len() as int), dir@); }
    matches!(name[..dir.len()].cmp(dir), Ordering::Equal)
}

/// The search of `index_name_stage_pos()`: `Ok` holds the position of an exact match, and `Err` the position where the entry would be
/// inserted. `None` means that a sparse index has to be expanded first.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        increasing(items(cache@)),
    ensures
        finds(items(cache@), name@, stage, expand_sparse, ret),
))]
pub fn find<E: IndexEntry>(cache: &[E], name: &[u8], stage: u32, expand_sparse: bool) -> Option<Result<usize, usize>> {
    // An attribute can be on an element of a tuple.
    let (entry,) = (
        #[cfg_attr(verus_only, verus_spec(ret =>
            requires
                i < cache.len(),
            ensures
                ret.0@ == items(cache@)[i as int].name,
                ret.1 == items(cache@)[i as int].stage,
        ))]
        |i: usize| -> (&[u8], u32) { (cache[i].name(), cache[i].stage()) },
    );
    let found = name_stage_search(cache.len(), entry, name, stage);
    #[cfg(verus_only)]
    proof! {
        assert forall|i: usize| i < cache.len() implies #[trigger] entry.ensures((i,), answer(cache[i as int])) by {
            cache[i as int].bytes_are_the_name();
        }
        search_tells(cache@, entry, name@, stage, found);
        one_place(items(cache@), name@, stage, found);
    }
    // If we are in a sparse-index _and_ the entry before the insertion
    // position is a sparse-directory entry that is an ancestor of
    // 'name', then we need to expand the index and search again. This
    // will only trigger once, because thereafter the index is fully
    // expanded.
    if let Err(first) = found {
        if expand_sparse && first > 0 {
            let ce = &cache[first - 1];
            if ce.is_sparse_dir() && ce.name().len() < name.len() && starts_with(name, ce.name()) {
                return None;
            }
        }
    }
    Some(found)
}

/// `index_name_stage_pos()`
#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        increasing(old(index).items()),
    ensures
        increasing(final(index).items()),
        found_at(final(index).items(), name@, stage, ret),
        if directory_before(old(index).items(), name@, stage) && expand_sparse && old(index).sparse() {
            final(index).items() == old(index).full() && !final(index).sparse() && tree_fits(*final(index))
        } else {
            same_index(*old(index), *final(index))
        },
    decreases if old(index).sparse() { 1int } else { 0 },
))]
pub fn name_stage_pos<I: Entries>(index: &mut I, name: &[u8], stage: u32, expand_sparse: bool) -> Result<usize, usize> {
    if let Some(found) = index.find(name, stage, expand_sparse) {
        return found;
    }
    index.ensure_full();
    name_stage_pos(index, name, stage, expand_sparse)
}

/// `remove_index_entry_at()`: returns whether there are more entries to go.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        pos < old(cache).len(),
    ensures
        final(cache)@ == old(cache)@.remove(pos as int),
        ret == (pos < final(cache).len()),
        increasing(items(old(cache)@)) ==> increasing(items(final(cache)@)),
))]
pub fn remove_entry<E: IndexEntry>(cache: &mut Vec<E>, pos: usize) -> bool {
    cache.remove(pos);
    #[cfg(verus_only)]
    proof! {
        removed_one(items(old(cache)@), pos as int);
        assert(items(cache@) =~= items(old(cache)@).remove(pos as int));
    }
    pos < cache.len()
}

/// `remove_marked_cache_entries()`: takes the entries where `CE_REMOVE` is set out of the index and returns them.
#[cfg_attr(verus_only, verus_spec(ret =>
    ensures
        final(cache)@ == old(cache)@.filter(|ce: E| !ce.item().removed),
        ret@ == old(cache)@.filter(|ce: E| ce.item().removed),
        increasing(items(old(cache)@)) ==> increasing(items(final(cache)@)),
))]
pub fn take_marked<E: IndexEntry>(cache: &mut Vec<E>) -> Vec<E> {
    let mut entries = Vec::with_capacity(cache.len());
    std::mem::swap(cache, &mut entries);
    let mut removed = Vec::new();
    #[cfg_attr(verus_only, verus_spec(rest =>
        invariant
            rest.seq() == old(cache)@,
            cache@ == old(cache)@.take(rest.index@ as int).filter(|ce: E| !ce.item().removed),
            removed@ == old(cache)@.take(rest.index@ as int).filter(|ce: E| ce.item().removed),
    ))]
    for ce in entries {
        #[cfg(verus_only)]
        proof! { filter_next(old(cache)@, rest.index@ as int); }
        if ce.is_removed() {
            removed.push(ce);
        } else {
            cache.push(ce);
        }
    }
    #[cfg(verus_only)]
    proof! {
        assert(old(cache)@.take(old(cache)@.len() as int) =~= old(cache)@);
        marked_removed(old(cache)@);
    }
    removed
}

/// After compaction, visit the removed paths in their original order.
#[cfg_attr(verus_only, verus_spec(
    ensures
        final(index).items() == old(index).items(),
        !invalidate ==> final(index).tree() == old(index).tree(),
        invalidate && pending(*old(index), removed@) ==> tree_fits(*final(index)),
))]
pub fn finish_marked<I: Entries>(index: &mut I, removed: &[I::Entry], invalidate: bool) {
    #[cfg(verus_only)]
    proof! { assert(removed@.skip(0) =~= removed@); }
    let mut i = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            i <= removed.len(),
            index.items() == old(index).items(),
            !invalidate ==> index.tree() == old(index).tree(),
            invalidate && pending(*old(index), removed@) ==> pending(*index, removed@.skip(i as int)),
        decreases removed.len() - i,
    ))]
    while i < removed.len() {
        let ce = &removed[i];
        if invalidate {
            #[cfg(verus_only)]
            proof_decl! { let ghost before = *index; }
            index.invalidate_cache_tree(ce);
            #[cfg(verus_only)]
            proof! {
                if pending(*old(index), removed@) {
                    let rest = removed@.skip(i as int);
                    assert(rest[0] == *ce);
                    pending_step(before, *index, rest);
                    assert(rest.skip(1) =~= removed@.skip(i as int + 1));
                }
            }
            index.invalidate_untracked(ce);
        }
        index.finish_removal(ce);
        i += 1;
    }
    #[cfg(verus_only)]
    proof! {
        if invalidate && pending(*old(index), removed@) {
            assert(removed@.skip(i as int) =~= Seq::empty());
            pending_done(*index);
        }
    }
}

/// The order of the index.
#[cfg_attr(verus_only, verus_spec(ret => ensures ret == item_order(a.item(), b.item())))]
fn compare_entries<E: IndexEntry>(a: &E, b: &E) -> Ordering {
    cache_name_stage_compare(a.name(), a.stage(), b.name(), b.stage())
}

/// Brings entries that were added with `ADD_CACHE_JUST_APPEND` into order.
#[cfg_attr(verus_only, verus_spec(
    ensures
        final(cache)@.to_multiset() == old(cache)@.to_multiset(),
        in_order(items(final(cache)@)),
        all_different(items(old(cache)@)) ==> increasing(items(final(cache)@)),
))]
pub fn sort_entries<E: IndexEntry>(cache: &mut Vec<E>) {
    #[cfg(verus_only)]
    proof! {
        assert forall|x: Item, y: Item, z: Item| #![trigger item_order(x, y), item_order(y, z)]
            item_order(x, y) != Ordering::Greater && item_order(y, z) != Ordering::Greater implies item_order(x, z) != Ordering::Greater by {
            entries_have_an_order(x, y, z);
        }
        assert forall|x: Item, y: Item| #[trigger] item_order(x, y) == Ordering::Less <==> item_order(y, x) == Ordering::Greater by {
            entries_have_an_order(x, y, x);
        }
    }
    cache.as_mut_slice().sort_by(compare_entries);
    #[cfg(verus_only)]
    proof! {
        assert forall|i: int, j: int| 0 <= i < j < cache.len() implies item_order(#[trigger] items(cache@)[i], #[trigger] items(cache@)[j])
            != Ordering::Greater by {
            let (a, b) = (cache@[i], cache@[j]);
            assert(vstd::std_specs::slice::compare_le(compare_entries::<E>, a, b));
            assert(call_ensures(compare_entries::<E>, (&a, &b), item_order(a.item(), b.item())));
        }
        different_ones_increase(old(cache)@, cache@);
    }
}

/// Do we have another file that has the beginning components being a proper
/// superset of the name we're trying to add?
#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        increasing(old(index).items()),
        !ce.item().removed,
    ensures
        without_conflicts(old(index).items(), final(index).items(), ce.item(), ok_to_replace),
        final(index).sparse() == old(index).sparse(),
        final(index).tree() == old(index).tree(),
        pos >= old(index).items().len() ==> !ret,
        !ret ==> final(index).items() == old(index).items(),
))]
fn has_file_name<I: Entries>(index: &mut I, ce: &I::Entry, mut pos: usize, ok_to_replace: bool) -> bool {
    #[cfg(verus_only)]
    proof_decl! { let ghost start = pos; }
    let mut found = false;
    let name = ce.name();
    #[cfg_attr(verus_only, verus_spec(
        invariant
            name@ == ce.item().name,
            !ce.item().removed,
            without_conflicts(old(index).items(), index.items(), ce.item(), ok_to_replace),
            index.sparse() == old(index).sparse(),
            index.tree() == old(index).tree(),
            !found ==> index.items() == old(index).items(),
            found ==> start < old(index).items().len(),
            start <= pos,
        decreases index.items().len() - pos,
    ))]
    while let Some(p) = index.get(pos) {
        if name.len() >= p.name().len() || !starts_with(p.name(), name) {
            break;
        }
        pos += 1;
        if p.stage() != ce.stage() || p.name()[name.len()] != b'/' || p.is_removed() {
            continue;
        }
        found = true;
        if !ok_to_replace {
            break;
        }
        pos -= 1;
        #[cfg(verus_only)]
        proof! { conflict_removed(old(index).items(), index.items(), ce.item(), pos as int); }
        index.remove_entry_at(pos);
    }
    found
}

/// The last slash in front of `end`.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        end <= name.len(),
    ensures
        ret matches Some(i) ==> i < end && name@[i as int] == 0x2f,
))]
fn slash_before(name: &[u8], end: usize) -> Option<usize> {
    let mut i = end;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            i <= end <= name.len(),
        decreases i,
    ))]
    while i > 0 {
        i -= 1;
        if name[i] == b'/' {
            return Some(i);
        }
    }
    None
}

/// Do we have another file with a pathname that is a proper subset of the
/// name we're trying to add?
///
/// That is, is there another file in the index with a path that matches a
/// sub-directory in the given entry?
#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        increasing(old(index).items()),
        old(index).sparse() ==> outside(old(index).items(), ce.item().name)
            || last_is_directory_of(old(index).items(), ce.item().name),
        no_empty_component(ce.item().name),
        !ce.item().removed,
    ensures
        without_conflicts(old(index).items(), final(index).items(), ce.item(), ok_to_replace),
        final(index).sparse() == old(index).sparse(),
        final(index).tree() == old(index).tree(),
        !ret ==> final(index).items() == old(index).items(),
        ret && final(index).sparse() ==> outside(final(index).items(), ce.item().name),
))]
fn has_dir_name<I: Entries>(index: &mut I, ce: &I::Entry, ok_to_replace: bool) -> bool {
    let name = ce.name();
    let mut found = false;

    // We are frequently called during an iteration on a sorted list of
    // pathnames and while building a new index.  Therefore, there is a high
    // probability that this entry will eventually be appended to the index,
    // rather than inserted in the middle. If we can confirm that, we can
    // avoid binary searches on the components of the pathname.
    //
    // Compare the entry's full path with the last path in the index.
    let nr = index.nr();
    if nr == 0 {
        return false;
    }
    if let Some(last) = index.get(nr - 1) {
        let len_eq_last = common_len(name, last.name());
        #[cfg(verus_only)]
        proof! { longer_if_greater(name@, last.item().name, len_eq_last as int); }
        if matches!(name.cmp(last.name()), Ordering::Greater) && name[len_eq_last] != b'/' {
            // The entry sorts AFTER the last one in the index and their
            // paths have no common prefix, so there cannot be a F/D
            // conflict.
            return false;
        }
    }

    let mut end = name.len();
    #[cfg_attr(verus_only, verus_spec(
        invariant
            name@ == ce.item().name,
            !ce.item().removed,
            end <= name.len(),
            without_conflicts(old(index).items(), index.items(), ce.item(), ok_to_replace),
            index.sparse() == old(index).sparse(),
            index.tree() == old(index).tree(),
            index.sparse() ==> outside(index.items(), name@),
            !found ==> index.items() == old(index).items(),
        decreases end,
    ))]
    while let Some(len) = slash_before(name, end) {
        end = len;
        let dir = &name[..len];
        #[cfg(verus_only)]
        proof! { not_expanded(index.items(), name@, len as int, ce.item().stage); }
        let mut pos = match name_stage_pos(index, dir, ce.stage(), true) {
            Ok(pos) => {
                let p = index.get(pos);
                // Found one, but not so fast.  This could be a marker that says
                // "I was here, but I am being removed".  Such an entry is not a
                // part of the resulting tree, and it is Ok to have a directory
                // at the same path.
                if matches!(p, Some(p) if !p.is_removed()) {
                    found = true;
                    if !ok_to_replace {
                        break;
                    }
                    #[cfg(verus_only)]
                    proof! { conflict_removed(old(index).items(), index.items(), ce.item(), pos as int); }
                    index.remove_entry_at(pos);
                    continue;
                }
                pos
            }
            Err(pos) => pos,
        };

        // Trivial optimization: if we find an entry that already matches the
        // sub-directory, then we know we're ok, and we can exit.
        #[cfg_attr(verus_only, verus_spec(
            invariant
                name@ == ce.item().name,
                !ce.item().removed,
            !ce.item().removed,
                len < name.len(),
                dir@ == name@.subrange(0, len as int),
                without_conflicts(old(index).items(), index.items(), ce.item(), ok_to_replace),
                index.sparse() == old(index).sparse(),
                index.tree() == old(index).tree(),
            index.tree() == old(index).tree(),
                index.sparse() ==> outside(index.items(), name@),
                !found ==> index.items() == old(index).items(),
            decreases index.items().len() - pos,
        ))]
        while let Some(p) = index.get(pos) {
            if p.name().len() <= len || p.name()[len] != b'/' || !starts_with(p.name(), dir) {
                break; // not our subdirectory
            }
            if p.stage() == ce.stage() && !p.is_removed() {
                // p is at the same stage as our entry, and is a subdirectory
                // of what we are looking at, so we cannot have conflicts at
                // our level or anything shorter.
                return found;
            }
            pos += 1;
        }
    }
    found
}

/// We may be in a situation where we already have path/file and path is being
/// added, or we already have path and path/file is being added.  Either one
/// would result in a nonsense tree that has path twice when git-write-tree
/// tries to write it out.  Prevent it.
///
/// If ok-to-replace is specified, we remove the conflicting entries from the
/// cache so the caller should recompute the insert position. When this
/// happens, we return true.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        increasing(old(index).items()),
        old(index).sparse() ==> outside(old(index).items(), ce.item().name)
            || last_is_directory_of(old(index).items(), ce.item().name) && pos == old(index).items().len(),
        no_empty_component(ce.item().name),
    ensures
        without_conflicts(old(index).items(), final(index).items(), ce.item(), ok_to_replace),
        final(index).sparse() == old(index).sparse(),
        final(index).tree() == old(index).tree(),
        !ret ==> final(index).items() == old(index).items(),
        ret && final(index).sparse() ==> outside(final(index).items(), ce.item().name),
))]
fn check_file_directory_conflict<I: Entries>(index: &mut I, ce: &I::Entry, pos: usize, ok_to_replace: bool) -> bool {
    // When ce is an "I am going away" entry, we allow it to be added
    if ce.is_removed() {
        return false;
    }
    // We check if the path is a sub-path of a subsequent pathname first,
    // since removing those will not change the position in the array. Then
    // check if the path might have a clashing sub-directory before it.
    let file = has_file_name(index, ce, pos, ok_to_replace);
    let dir = has_dir_name(index, ce, ok_to_replace);
    file || dir
}

/// Returns where the entry is to be inserted, or whether nothing is left to
/// do.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        is_index(*old(index)),
    ensures
        match ret {
            Ok(pos) => {
                let before = searched(*old(index), ce.item());
                &&& without(before, final(index).items(), ce.item(), option)
                &&& is_place_for(final(index).items(), ce.item(), pos as int)
            },
            Err(done) => added(searched(*old(index), ce.item()), final(index).items(), ce.item(), option, done),
        },
        increasing(searched(*old(index), ce.item())),
        option & 32 == 0 && tree_fits(*old(index)) ==> tree_follows(final(index).tree(), searched(*old(index), ce.item()), ce.item().name),
))]
fn add_index_entry_with_check<I: Entries>(index: &mut I, ce: &I::Entry, option: u32) -> Result<usize, bool> {
    let mut ok_to_add = option & ADD_CACHE_OK_TO_ADD != 0;
    let ok_to_replace = option & ADD_CACHE_OK_TO_REPLACE != 0;
    let keep_cache_tree = option & ADD_CACHE_KEEP_CACHE_TREE != 0;

    // If this entry's path sorts after the last entry in the index, we can
    // avoid searching for it.
    let nr = index.nr();
    let last = if nr > 0 { index.get(nr - 1) } else { None };
    let pos = match last {
        Some(last) if matches!(ce.name().cmp(last.name()), Ordering::Greater) => {
            #[cfg(verus_only)]
            proof! { place_at_end(index.items(), ce.item()); }
            Err(nr)
        }
        _ => name_stage_pos(index, ce.name(), ce.stage(), true),
    };
    #[cfg(verus_only)]
    proof_decl! { let ghost entries = index.items(); }

    #[cfg(verus_only)]
    proof! { assert(tree_fits(*old(index)) ==> tree_fits(*index)); }
    // Cache tree path should be invalidated only after index_name_stage_pos,
    // in case it expands a sparse index.
    #[cfg(verus_only)]
    proof_decl! { let ghost was = index.tree(); }
    if !keep_cache_tree {
        index.invalidate_cache_tree(ce);
        #[cfg(verus_only)]
        proof! {
            if tree_fits(*old(index)) {
                follows_when_invalidated(was, index.tree(), index.items(), ce.item().name);
            }
        }
    }

    #[cfg(verus_only)]
    proof_decl! { let ghost tree = index.tree(); }
    #[cfg(verus_only)]
    proof! {
        assert(entries == searched(*old(index), ce.item()));
        match pos {
            Ok(pos) => was_there(entries, ce.item(), option, pos as int),
            Err(pos) => if index.sparse() { no_directory_has_it(entries, ce.item(), pos as int) },
        }
    }
    // existing match? Just replace it.
    let pos = match pos {
        Ok(pos) => {
            if option & ADD_CACHE_NEW_ONLY == 0 {
                index.replace_entry_at(pos, ce);
            }
            return Err(true);
        }
        Err(pos) => pos,
    };

    if !keep_cache_tree {
        index.untracked_add(ce);
    }

    // Inserting a merged entry ("stage 0") into the index will always
    // replace all non-merged entries..
    if ce.stage() == 0 {
        #[cfg_attr(verus_only, verus_spec(
            invariant
                index.tree() == tree,
                ce.item().stage == 0,
                without(entries, index.items(), ce.item(), option),
                is_place(index.items(), ce.item().name, ce.item().stage, pos as int),
                index.sparse() ==> outside(index.items(), ce.item().name)
                    || last_is_directory_of(index.items(), ce.item().name) && pos == index.items().len(),
            ensures
                pos < index.items().len() ==> index.items()[pos as int].name != ce.item().name,
            decreases index.items().len(),
        ))]
        while let Some(other) = index.get(pos) {
            #[cfg(verus_only)]
            proof! { slice_order_equal(other.item().name, ce.item().name); }
            if !matches!(other.name().cmp(ce.name()), Ordering::Equal) {
                break;
            }
            ok_to_add = true;
            #[cfg(verus_only)]
            proof! { other_stage_removed(entries, index.items(), ce.item(), option, pos as int); }
            if !index.remove_entry_at(pos) {
                break;
            }
        }
        #[cfg(verus_only)]
        proof! { no_other_stage(index.items(), ce.item(), pos as int); }
    }

    #[cfg(verus_only)]
    proof_decl! { let ghost merged = index.items(); }
    #[cfg(verus_only)]
    proof! { not_added(entries, merged, ce.item(), option); }
    if !ok_to_add {
        return Err(false);
    }
    if !I::is_valid_path(ce) {
        I::invalid_path(ce);
        return Err(false);
    }

    if option & ADD_CACHE_SKIP_DFCHECK == 0 && check_file_directory_conflict(index, ce, pos, ok_to_replace) {
        #[cfg(verus_only)]
        proof! {
            both_steps(entries, merged, index.items(), ce.item(), option, pos as int);
            not_added(entries, index.items(), ce.item(), option);
            not_expanded(index.items(), ce.item().name, ce.item().name.len() as int, ce.item().stage);
            assert(ce.item().name.subrange(0, ce.item().name.len() as int) =~= ce.item().name);
        }
        if !ok_to_replace {
            I::both_file_and_directory(ce);
            return Err(false);
        }
        return match name_stage_pos(index, ce.name(), ce.stage(), true) {
            Ok(pos) | Err(pos) => Ok(pos),
        };
    }
    Ok(pos)
}

/// `add_index_entry()`: returns whether it succeeded.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        option & 8 == 0 ==> is_index(*old(index)),
    ensures
        if option & 8 != 0 {
            ret && final(index).items() == old(index).items().push(ce.item())
        } else {
            added(searched(*old(index), ce.item()), final(index).items(), ce.item(), option, ret)
        },
        option & 8 == 0 && option & 32 == 0 && tree_fits(*old(index)) ==> tree_fits(*final(index)),
))]
pub fn add_entry<I: Entries>(index: &mut I, ce: &I::Entry, option: u32) -> bool {
    let pos = if option & ADD_CACHE_JUST_APPEND != 0 {
        index.nr()
    } else {
        match add_index_entry_with_check(index, ce, option) {
            Ok(pos) => pos,
            Err(done) => {
                #[cfg(verus_only)]
                proof! {
                    let s = searched(*old(index), ce.item());
                    adding_is_at_the_path(s, index.items(), ce.item(), option, done);
                    if option & 32 == 0 && tree_fits(*old(index)) {
                        fits_after_the_change(index.tree(), s, index.items(), ce.item().name);
                    }
                }
                return done;
            }
        }
    };
    #[cfg(verus_only)]
    proof! {
        if option & 8 == 0 {
            inserted(searched(*old(index), ce.item()), index.items(), ce.item(), option, pos as int);
        }
    }
    index.insert_entry_at(pos, ce);
    #[cfg(verus_only)]
    proof! {
        if option & 8 == 0 {
            let s = searched(*old(index), ce.item());
            adding_is_at_the_path(s, index.items(), ce.item(), option, true);
            if option & 32 == 0 && tree_fits(*old(index)) {
                fits_after_the_change(index.tree(), s, index.items(), ce.item().name);
            }
        }
    }
    true
}

/// `rename_index_entry_at()`
#[cfg_attr(verus_only, verus_spec(
    requires
        is_index(*old(index)),
        nr < old(index).items().len(),
    ensures
        renames(*old(index), final(index).items(), nr as int, new_name@),
        tree_fits(*old(index)) ==> tree_fits(*final(index)),
))]
pub fn rename_entry_at<I: Entries>(index: &mut I, nr: usize, new_name: &[u8]) {
    let Some(old) = index.get(nr) else { return };
    let new = index.renamed(&old, new_name);

    #[cfg(verus_only)]
    proof_decl! { let ghost was = *index; }
    index.invalidate_cache_tree(&old);
    index.invalidate_untracked(&old);
    #[cfg(verus_only)]
    proof! { removed_one(index.items(), nr as int); removing_is_at_the_path(index.items(), nr as int); }
    index.remove_entry_at(nr);
    #[cfg(verus_only)]
    proof! {
        if tree_fits(was) {
            follows_when_invalidated(was.tree(), index.tree(), was.items(), old.item().name);
            fits_after_the_change(index.tree(), was.items(), index.items(), old.item().name);
        }
    }

    // Refresh the new index entry. Using 'refresh_cache_entry' ensures we
    // only update stat info if the entry is otherwise up-to-date (i.e., the
    // contents/mode haven't changed). This ensures that we reflect the
    // 'ctime' of the rename in the index without (incorrectly) updating the
    // cached stat info to reflect unstaged changes on disk.
    let refreshed = index.refreshed(new);
    #[cfg(verus_only)]
    proof_decl! { let ghost mid = *index; }
    let _added = add_entry(index, &refreshed, ADD_CACHE_OK_TO_ADD | ADD_CACHE_OK_TO_REPLACE);
    #[cfg(verus_only)]
    proof! {
        assert(1u32 | 2 == 3 && 3u32 & 8 == 0 && 3u32 & 32 == 0) by (bit_vector);
        assert(added(searched(mid, refreshed.item()), index.items(), refreshed.item(), 3, _added));
    }
}
