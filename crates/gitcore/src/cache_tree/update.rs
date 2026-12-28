//! The counts of the entries below each directory. Ported from cache-tree.c. compat/verify/index.rs proves what the attributes for
//! Verus say, which other compilers do not see.

use std::cmp::Ordering;
#[cfg(not(verus_only))]
use {
    super::level::slash_from,
    crate::read_cache::entries::{IndexEntry, starts_with},
};
#[cfg(verus_only)]
use {
    crate::entries::{IndexEntry, starts_with},
    crate::*,
    vstd::prelude::*,
};

/// `struct cache_tree_sub`
#[cfg_attr(verus_only, verus_verify)]
pub struct CacheTreeSub<O> {
    pub cache_tree: CacheTree<O>,
    /// Internally used by `update_one()`.
    pub count: usize,
    pub used: bool,
    pub name: Box<[u8]>,
}

/// `struct cache_tree`
#[cfg_attr(verus_only, verus_verify)]
pub struct CacheTree<O> {
    /// Negative means "invalid".
    pub entry_count: i32,
    pub oid: O,
    /// Sorted by the length of the name, then by the name.
    pub down: Vec<CacheTreeSub<O>>,
}

#[cfg(verus_only)]
verus! {

pub trait WriteTree {
    type Oid: Copy;

    type Entry: IndexEntry;

    fn null_oid(&self) -> Self::Oid;

    fn oid(&self, ce: &Self::Entry) -> Self::Oid;

    fn intent_to_add(&self, ce: &Self::Entry) -> bool;

    fn has_tree(&self, oid: &Self::Oid) -> bool;

    fn is_there(&self, ce: &Self::Entry, tree: Option<&CacheTree<Self::Oid>>, end: usize) -> bool;

    fn is_empty_tree(&self, oid: &Self::Oid) -> bool;

    fn append(&self, buffer: &mut Vec<u8>, ce: &Self::Entry, tree: Option<&CacheTree<Self::Oid>>, name: &[u8]);

    fn write(&self, buffer: Vec<u8>, oid: &mut Self::Oid) -> Option<bool>;

    fn empty_subtree(&self);

    fn missing_subtree(&self, name: &[u8], path: &[u8]);
}

}

/// What `update_one()` needs from the index and the object database.
#[cfg(not(verus_only))]
pub trait WriteTree {
    type Oid: Copy;
    type Entry: IndexEntry;
    fn null_oid(&self) -> Self::Oid;
    fn oid(&self, ce: &Self::Entry) -> Self::Oid;
    fn intent_to_add(&self, ce: &Self::Entry) -> bool;
    /// Whether the tree of a valid part is there.
    fn has_tree(&self, oid: &Self::Oid) -> bool;
    /// Whether the object of an entry, or the one of the subtree that begins with it, may be put into a tree. Reports if not. The name
    /// of the entry up to `end` is the path of the object.
    fn is_there(&self, ce: &Self::Entry, tree: Option<&CacheTree<Self::Oid>>, end: usize) -> bool;
    fn is_empty_tree(&self, oid: &Self::Oid) -> bool;
    /// Appends an entry, or a subtree, to the contents of a tree.
    fn append(&self, buffer: &mut Vec<u8>, ce: &Self::Entry, tree: Option<&CacheTree<Self::Oid>>, name: &[u8]);
    /// Writes the tree and stores its name, or returns `None`. Returns false if the part is invalid because there is no such tree.
    fn write(&self, buffer: Vec<u8>, oid: &mut Self::Oid) -> Option<bool>;
    /// Dies.
    fn empty_subtree(&self);
    /// Dies.
    fn missing_subtree(&self, name: &[u8], path: &[u8]);
}

#[cfg_attr(verus_only, verus_spec(ret => ensures ret == sub_order(one@, two@)))]
pub fn subtree_name_cmp(one: &[u8], two: &[u8]) -> Ordering {
    match one.len().cmp(&two.len()) {
        Ordering::Equal => one.cmp(two),
        cmp => cmp,
    }
}

/// `cache_tree()`, with the null hash of the right kind.
#[cfg_attr(verus_only, verus_spec(ret => ensures ret.entry_count == -1, ret.down@.len() == 0))]
pub fn invalid_tree<O>(null: O) -> CacheTree<O> {
    CacheTree { entry_count: -1, oid: null, down: Vec::new() }
}

impl<O> CacheTree<O> {
    /// `cache_tree_subtree_pos()`
    #[cfg_attr(verus_only, verus_spec(ret =>
        requires
            names_increase(self.down@),
        ensures
            match ret {
                Ok(pos) => pos < self.down@.len() && self.down@[pos as int].name@ == path@,
                Err(pos) => sub_place(self.down@, path@, pos as int),
            },
    ))]
    pub fn subtree_pos(&self, path: &[u8]) -> Result<usize, usize> {
        let mut lo = 0;
        let mut hi = self.down.len();
        #[cfg_attr(verus_only, verus_spec(
            invariant
                lo <= hi <= self.down@.len(),
                names_increase(self.down@),
                forall|i: int| 0 <= i < lo ==> sub_order((#[trigger] self.down@[i]).name@, path@) == Ordering::Less,
                forall|i: int| hi <= i < self.down@.len() ==> sub_order(path@, (#[trigger] self.down@[i]).name@) == Ordering::Less,
            decreases hi - lo,
        ))]
        while lo < hi {
            let mi = lo + (hi - lo) / 2;
            #[cfg(verus_only)]
            proof! { halves(self.down@, path@, mi as int); }
            match subtree_name_cmp(path, &self.down[mi].name) {
                Ordering::Equal => return Ok(mi),
                Ordering::Less => hi = mi,
                Ordering::Greater => lo = mi + 1,
            }
        }
        Err(lo)
    }

    /// The position of the subtree `path`, which is made and invalid if there is none.
    #[cfg_attr(verus_only, verus_spec(ret =>
        requires
            names_increase(old(self).down@),
            no_slash(path@),
        ensures
            final(self).entry_count == old(self).entry_count,
            names_increase(final(self).down@),
            ret < final(self).down@.len(),
            final(self).down@[ret as int].name@ == path@,
            final(self).down@ == old(self).down@ || {
                &&& ret <= old(self).down@.len()
                &&& final(self).down@ == old(self).down@.insert(ret as int, final(self).down@[ret as int])
                &&& final(self).down@[ret as int].cache_tree.entry_count == -1
                &&& final(self).down@[ret as int].cache_tree.down@.len() == 0
                &&& !final(self).down@[ret as int].used
            },
    ))]
    pub fn sub_pos(&mut self, path: &[u8], null: O) -> usize {
        match self.subtree_pos(path) {
            Ok(pos) => pos,
            Err(pos) => {
                let cache_tree = invalid_tree(null);
                let mut name = Vec::with_capacity(path.len());
                name.extend_from_slice(path);
                let sub = CacheTreeSub { cache_tree, count: 0, used: false, name: name.into_boxed_slice() };
                #[cfg(verus_only)]
                proof! { assert(sub.name@ =~= path@); sub_inserted(self.down@, sub, pos as int); }
                self.down.insert(pos, sub);
                pos
            }
        }
    }

    /// `do_invalidate_path()`; `base` is the length of the path to this part.
    #[cfg_attr(verus_only, verus_spec(
        requires
            base <= path.len(),
            sound(*old(self)),
        ensures
            sound(*final(self)),
            forall|s: Seq<Item>, t: Seq<Item>|
                #![trigger fits(*old(self), path@.subrange(0, base as int), s), changed_at(s, t, path@)]
                fits(*old(self), path@.subrange(0, base as int), s) && changed_at(s, t, path@)
                    ==> fits(*final(self), path@.subrange(0, base as int), t),
        decreases path.len() - base,
    ))]
    pub fn invalidate(&mut self, path: &[u8], base: usize) {
        // a/b/c
        // ==> invalidate self
        // ==> find "a", have it invalidate "b/c"
        // a
        // ==> invalidate self
        // ==> if "a" exists as a subtree, remove it.
        let slash = slash_from(path, base);
        self.entry_count = -1;
        let end = match slash {
            Some(end) => end,
            None => path.len(),
        };
        let found = self.subtree_pos(&path[base..end]);
        if let Ok(pos) = found {
            match slash {
                None => {
                    self.down.remove(pos);
                }
                Some(end) => self.down[pos].cache_tree.invalidate(path, end + 1),
            }
        }
        #[cfg(verus_only)]
        proof! {
            let pos = match found {
                Ok(pos) => pos as int,
                Err(pos) => {
                    not_there(old(self).down@, path@.subrange(base as int, end as int), pos as int);
                    -1
                },
            };
            invalidated(*old(self), *self, path@, base as int, end as int, pos);
        }
    }

    /// `discard_unused_subtrees()`
    #[cfg_attr(verus_only, verus_spec(
        requires
            names_increase(old(self).down@),
        ensures
            final(self).entry_count == old(self).entry_count,
            names_increase(final(self).down@),
            forall|i: int| 0 <= i < final(self).down@.len() ==> (#[trigger] final(self).down@[i]).used && old(self).down@.contains(final(self).down@[i]),
    ))]
    fn discard_unused(&mut self) {
        let mut subs = Vec::new();
        std::mem::swap(&mut subs, &mut self.down);
        let mut down = Vec::with_capacity(subs.len());
        #[cfg_attr(verus_only, verus_spec(rest =>
            invariant
                rest.seq() == old(self).down@,
                names_increase(old(self).down@),
                names_increase(down@),
                forall|i: int| 0 <= i < down@.len() ==> (#[trigger] down@[i]).used && old(self).down@.contains(down@[i]),
                forall|i: int, j: int| 0 <= i < down@.len() && rest.index@ <= j < old(self).down@.len()
                    ==> sub_order((#[trigger] down@[i]).name@, (#[trigger] old(self).down@[j]).name@) == Ordering::Less,
        ))]
        for sub in subs {
            if sub.used {
                down.push(sub);
            }
        }
        self.down = down;
    }
}

/// Returns the number of entries, or `None` if the tree cannot be written.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        can_update(items(cache@), base@),
        fits(*old(it), base@, items(cache@)),
        cache.len() <= i32::MAX,
    ensures
        fits(*final(it), base@, items(cache@)),
        ret matches Some(n) ==> n == count(items(cache@), base@),
        *final(skip_count) == 0,
    decreases longest(items(cache@)) - base.len(),
))]
pub fn update_one<W: WriteTree>(
    w: &W,
    it: &mut CacheTree<W::Oid>,
    cache: &[W::Entry],
    base: &[u8],
    skip_count: &mut i32,
) -> Option<usize> {
    let mut to_invalidate = false;
    *skip_count = 0;

    // If the first entry of this region is a sparse directory entry
    // corresponding exactly to 'base', then this cache_tree struct is a "leaf" in
    // the data structure, pointing to the tree OID specified in the entry.
    if !cache.is_empty() {
        let ce = &cache[0];
        if ce.is_sparse_dir() && matches!(ce.name().cmp(base), Ordering::Equal) {
            #[cfg(verus_only)]
            proof! { slice_order_equal(ce.item().name, base@); one_sparse_directory(items(cache@), base@); }
            it.entry_count = 1;
            it.oid = w.oid(ce);
            return Some(1);
        }
    }
    #[cfg(verus_only)]
    proof_decl! { let ghost s = items(cache@); }
    #[cfg(verus_only)]
    proof! {
        assert(s.len() > 0 && s[0].sparse_dir ==> s[0].name != base@) by {
            if s.len() > 0 {
                slice_order_equal(s[0].name, base@);
            }
        }
        count_is_bounded(s, base@);
        assert forall|name: Seq<u8>| #[trigger] name.subrange(0, 0) == Seq::<u8>::empty() by {
            assert(name.subrange(0, 0) =~= Seq::<u8>::empty());
        }
    }
    if it.entry_count >= 0 && w.has_tree(&it.oid) {
        return Some(it.entry_count as usize);
    }

    // We first scan for subtrees and update them; we start by marking existing
    // subtrees -- the ones that are unmarked should not be in the result.
    let mut i = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            i <= it.down@.len(),
            fits(*it, base@, s),
            forall|k: int| 0 <= k < i ==> !(#[trigger] it.down@[k]).used,
        ensures
            i == it.down@.len(),
        decreases it.down@.len() - i,
    ))]
    while i < it.down.len() {
        #[cfg(verus_only)]
        proof_decl! { let ghost before = *it; }
        it.down[i].used = false;
        #[cfg(verus_only)]
        proof! { sub_changed(before, *it, base@, s, i as int); }
        i += 1;
    }

    // Find the subtrees and update them.
    i = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            s == items(cache@),
            cache.len() <= i32::MAX,
            can_update(s, base@),
            passed(s, base@, i as int),
            fits(*it, base@, s),
            used_are_counted(it.down@, base@, s),
            *skip_count == 0,
        decreases cache.len() - i,
    ))]
    while i < cache.len() {
        let path = cache[i].name();
        if path.len() <= base.len() || !starts_with(path, base) {
            break; // at the end of this level
        }
        let Some(slash) = slash_from(path, base.len()) else {
            #[cfg(verus_only)]
            proof! { one_file(s, base@, i as int); }
            i += 1;
            continue;
        };
        // a/bbb/c (base = a/, slash = /c)
        // ==>
        // path+baselen = bbb/c, sublen = 3
        #[cfg(verus_only)]
        proof_decl! { let ghost before = *it; let ghost dir = s[i as int].name.subrange(0, slash + 1); }
        #[cfg(verus_only)]
        proof! { one_directory(s, base@, i as int, slash as int); }
        let pos = it.sub_pos(&path[base.len()..slash], w.null_oid());
        #[cfg(verus_only)]
        proof_decl! { let ghost middle = *it; }
        #[cfg(verus_only)]
        proof! {
            sub_added(before, middle, base@, s, pos as int);
            assert(items(cache@.subrange(i as int, cache.len() as int)) =~= s.skip(i as int));
            same_below(middle.down@[pos as int].cache_tree, dir, s, s.skip(i as int));
        }
        let mut subskip = 0;
        let subcnt = update_one(w, &mut it.down[pos].cache_tree, &cache[i..], &path[..slash + 1], &mut subskip);
        #[cfg(verus_only)]
        proof! {
            same_below(it.down@[pos as int].cache_tree, dir, s.skip(i as int), s);
            sub_updated(middle, *it, base@, s, pos as int);
        }
        let subcnt = subcnt?;
        if subcnt == 0 {
            w.empty_subtree();
        }
        i += subcnt;
        it.down[pos].count = subcnt; // to be used in the next loop
        *skip_count += subskip;
        it.down[pos].used = true;
        #[cfg(verus_only)]
        proof! { sub_updated(middle, *it, base@, s, pos as int); }
    }

    #[cfg(verus_only)]
    proof_decl! { let ghost before = *it; }
    it.discard_unused();
    #[cfg(verus_only)]
    proof! { subs_left(before, *it, base@, s); }

    // Then write out the tree object for this level.
    let mut buffer = Vec::with_capacity(8192);
    i = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            s == items(cache@),
            cache.len() <= i32::MAX,
            can_update(s, base@),
            passed(s, base@, i as int),
            fits(*it, base@, s),
            used_are_counted(it.down@, base@, s),
            forall|k: int| 0 <= k < it.down@.len() ==> (#[trigger] it.down@[k]).used,
            *skip_count == 0,
        ensures
            i < s.len() ==> s[i as int].name.len() <= base.len() || !begins_with(s[i as int].name, base@),
        decreases cache.len() - i,
    ))]
    while i < cache.len() {
        let ce = &cache[i];
        let path = ce.name();
        if path.len() <= base.len() || !starts_with(path, base) {
            break; // at the end of this level
        }
        let slash = slash_from(path, base.len());
        let (tree, end) = match slash {
            Some(slash) => {
                let name = &path[base.len()..slash];
                let Ok(pos) = it.subtree_pos(name) else {
                    w.missing_subtree(name, path);
                    return None;
                };
                let sub = &it.down[pos];
                #[cfg(verus_only)]
                proof! { one_directory(s, base@, i as int, slash as int); }
                i += sub.count;
                to_invalidate |= sub.cache_tree.entry_count < 0;
                (Some(&sub.cache_tree), slash)
            }
            None => {
                #[cfg(verus_only)]
                proof! { one_file(s, base@, i as int); }
                i += 1;
                (None, path.len())
            }
        };

        if !w.is_there(ce, tree, end) {
            return None;
        }

        // CE_REMOVE entries are removed before the index is written to disk. Skip
        // them to remain consistent with the future on-disk index.
        if ce.is_removed() {
            *skip_count += 1;
            continue;
        }
        match tree {
            // CE_INTENT_TO_ADD entries exist in on-disk index but they are not part
            // of generated trees. Invalidate up to root to force cache-tree users to
            // read elsewhere.
            None if w.intent_to_add(ce) => {
                to_invalidate = true;
                continue;
            }
            // "sub" can be an empty tree if all subentries are i-t-a.
            Some(tree) if tree.entry_count < 0 && w.is_empty_tree(&tree.oid) => continue,
            _ => {}
        }
        w.append(&mut buffer, ce, tree, &path[base.len()..end]);
    }

    #[cfg(verus_only)]
    proof! { all_passed(s, base@, i as int); }
    if !w.write(buffer, &mut it.oid)? {
        to_invalidate = true;
    }
    it.entry_count = if to_invalidate { -1 } else { i as i32 - *skip_count };
    Some(i)
}
