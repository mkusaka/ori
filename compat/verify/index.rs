//! O03, O04 and I04 of docs/verification.md, for Verus; run by run.py. The functions are those of gitcore, compiled from their source files.

#![feature(allocator_ext, proc_macro_hygiene)]

use std::cmp::Ordering;
use vstd::prelude::*;

mod index_laws;
#[path = "../../crates/gitcore/src/read_cache/entries.rs"]
mod entries;
#[path = "../../crates/gitcore/src/read_cache/order.rs"]
mod order;
#[path = "../../crates/gitcore/src/cache_tree/update.rs"]
mod cache_tree;
#[path = "../../crates/gitcore/src/cache_tree/level.rs"]
mod cache_tree_level;
mod slices;
mod tree_laws;

pub use cache_tree::CacheTree;
pub use cache_tree_level::{no_slash, slash_from};
use entries::{Entries, IndexEntry};
pub use index_laws::*;
pub use slices::*;
pub use tree_laws::*;

verus! {

/// What the order of the index and the conflicts between entries depend on.
pub struct Item {
    pub name: Seq<u8>,
    pub stage: u32,
    /// Marked with `CE_REMOVE`.
    pub removed: bool,
    pub sparse_dir: bool,
}

pub open spec fn items<E: IndexEntry>(s: Seq<E>) -> Seq<Item> {
    Seq::new(s.len(), |i: int| s[i].item())
}

pub open spec fn item_order(a: Item, b: Item) -> Ordering {
    index_order(a.name, a.stage, b.name, b.stage)
}

pub open spec fn less(a: Item, b: Item) -> bool {
    item_order(a, b) == Ordering::Less
}

/// Strictly sorted.
pub open spec fn increasing(s: Seq<Item>) -> bool {
    forall|i: int, j: int| 0 <= i < j < s.len() ==> less(#[trigger] s[i], #[trigger] s[j])
}

pub open spec fn in_order(s: Seq<Item>) -> bool {
    forall|i: int, j: int| 0 <= i < j < s.len() ==> item_order(#[trigger] s[i], #[trigger] s[j]) != Ordering::Greater
}

pub open spec fn all_different(s: Seq<Item>) -> bool {
    forall|i: int, j: int| 0 <= i < j < s.len() ==> item_order(#[trigger] s[i], #[trigger] s[j]) != Ordering::Equal
}

// Names

pub open spec fn begins_with(name: Seq<u8>, dir: Seq<u8>) -> bool {
    dir.len() <= name.len() && name.subrange(0, dir.len() as int) == dir
}

/// `dir` ends in a slash here.
pub open spec fn inside(name: Seq<u8>, dir: Seq<u8>) -> bool {
    dir.len() < name.len() && begins_with(name, dir)
}

/// `path` is a file or directory below `dir`, which has no slash at its end.
pub open spec fn below(path: Seq<u8>, dir: Seq<u8>) -> bool {
    inside(path, dir) && path[dir.len() as int] == 0x2f
}

pub open spec fn no_empty_component(name: Seq<u8>) -> bool {
    forall|i: int| 0 < i < name.len() && #[trigger] name[i] == 0x2f ==> name[i - 1] != 0x2f
}

// Searching

/// `ret` is the position of the entry, or the only one where it can be inserted.
pub open spec fn found_at(s: Seq<Item>, name: Seq<u8>, stage: u32, ret: Result<usize, usize>) -> bool {
    match ret {
        Ok(pos) => pos < s.len() && s[pos as int].name == name && s[pos as int].stage == stage,
        Err(pos) => is_place(s, name, stage, pos as int),
    }
}

pub open spec fn is_place(s: Seq<Item>, name: Seq<u8>, stage: u32, pos: int) -> bool {
    &&& 0 <= pos <= s.len()
    &&& forall|i: int| 0 <= i < pos ==> index_order((#[trigger] s[i]).name, s[i].stage, name, stage) == Ordering::Less
    &&& forall|i: int| pos <= i < s.len() ==> index_order(name, stage, (#[trigger] s[i]).name, s[i].stage) == Ordering::Less
}

/// The entry in front of the place for this one is a sparse directory that has it.
pub open spec fn directory_before(s: Seq<Item>, name: Seq<u8>, stage: u32) -> bool {
    exists|pos: int| 0 < pos && #[trigger] is_place(s, name, stage, pos) && s[pos - 1].sparse_dir && inside(name, s[pos - 1].name)
}

pub open spec fn finds(s: Seq<Item>, name: Seq<u8>, stage: u32, expand: bool, ret: Option<Result<usize, usize>>) -> bool {
    match ret {
        Some(found) => found_at(s, name, stage, found) && !(expand && directory_before(s, name, stage)),
        None => expand && directory_before(s, name, stage),
    }
}

// Sparse directories

/// Sparse directories end in a slash, and nothing else in the index has their name or is below them.
pub open spec fn directories_are_sparse(s: Seq<Item>) -> bool {
    &&& forall|i: int| 0 <= i < s.len() && (#[trigger] s[i]).sparse_dir ==> s[i].name.len() > 0 && s[i].name.last() == 0x2f
    &&& forall|i: int, j: int|
        0 <= i < s.len() && 0 <= j < s.len() && i != j && (#[trigger] s[i]).sparse_dir ==> !begins_with((#[trigger] s[j]).name, s[i].name)
}

/// No sparse directory has it.
pub open spec fn outside(s: Seq<Item>, name: Seq<u8>) -> bool {
    forall|i: int| 0 <= i < s.len() && (#[trigger] s[i]).sparse_dir ==> !inside(name, s[i].name)
}

pub open spec fn last_is_directory_of(s: Seq<Item>, name: Seq<u8>) -> bool {
    &&& s.len() > 0
    &&& s.last().name.len() > 0
    &&& s.last().name.last() == 0x2f
    &&& inside(name, s.last().name)
}

pub open spec fn is_index<I: Entries>(index: I) -> bool {
    increasing(index.items()) && (index.sparse() ==> directories_are_sparse(index.items()))
}

pub open spec fn same_index<I: Entries>(a: I, b: I) -> bool {
    a.items() == b.items() && a.sparse() == b.sparse() && a.tree() == b.tree()
}

/// The counts of the cache tree are those of the entries, if there is a cache tree.
pub open spec fn tree_fits<I: Entries>(index: I) -> bool {
    index.tree() matches Some(it) ==> fits(it, Seq::empty(), index.items())
}

/// What `CacheTree::invalidate()` does for a path.
#[verifier::opaque]
pub open spec fn tree_invalidated<O>(old: Option<CacheTree<O>>, new: Option<CacheTree<O>>, path: Seq<u8>) -> bool {
    match (old, new) {
        (Some(old), Some(new)) => forall|s: Seq<Item>, t: Seq<Item>|
            #![trigger fits(old, Seq::empty(), s), changed_at(s, t, path)]
            fits(old, Seq::empty(), s) && changed_at(s, t, path) ==> fits(new, Seq::empty(), t),
        (None, None) => true,
        _ => false,
    }
}

/// The cache tree fits each index that `s` is after a change at `path`.
#[verifier::opaque]
pub open spec fn tree_follows<O>(tree: Option<CacheTree<O>>, s: Seq<Item>, path: Seq<u8>) -> bool {
    tree matches Some(it) ==> forall|t: Seq<Item>| #[trigger] changed_at(s, t, path) ==> fits(it, Seq::empty(), t)
}

pub proof fn follows_when_invalidated<O>(old: Option<CacheTree<O>>, new: Option<CacheTree<O>>, s: Seq<Item>, path: Seq<u8>)
    requires
        tree_invalidated(old, new, path),
        old matches Some(it) ==> fits(it, Seq::empty(), s),
    ensures
        tree_follows(new, s, path),
{
    reveal(tree_invalidated);
    reveal(tree_follows);
}

pub proof fn fits_after_the_change<O>(tree: Option<CacheTree<O>>, s: Seq<Item>, t: Seq<Item>, path: Seq<u8>)
    requires
        tree_follows(tree, s, path),
        changed_at(s, t, path),
    ensures
        tree matches Some(it) ==> fits(it, Seq::empty(), t),
{
    reveal(tree_follows);
}

// Adding

/// An entry of the same stage that is a file where the other one needs a directory.
pub open spec fn conflicts(a: Item, ce: Item) -> bool {
    a.stage == ce.stage && !a.removed && !ce.removed && (below(a.name, ce.name) || below(ce.name, a.name))
}

/// `t` has the entries of `s`, except for some that conflict with `ce` if they may be replaced.
pub open spec fn without_conflicts(s: Seq<Item>, t: Seq<Item>, ce: Item, replace: bool) -> bool {
    &&& increasing(t)
    &&& forall|i: int| 0 <= i < t.len() ==> s.contains(#[trigger] t[i])
    &&& forall|i: int| 0 <= i < s.len() ==> t.contains(#[trigger] s[i]) || replace && conflicts(s[i], ce)
}

/// The entries that an added one takes the place of.
pub open spec fn gives_way(a: Item, ce: Item, option: u32) -> bool {
    ||| a.name == ce.name && (a.stage == ce.stage || ce.stage == 0)
    ||| option & 2 != 0 && option & 4 == 0 && conflicts(a, ce)
}

/// `t` has the entries of `s`, except for some that give way to `ce`.
pub open spec fn without(s: Seq<Item>, t: Seq<Item>, ce: Item, option: u32) -> bool {
    &&& increasing(t)
    &&& forall|i: int| 0 <= i < t.len() ==> s.contains(#[trigger] t[i])
    &&& forall|i: int| 0 <= i < s.len() ==> t.contains(#[trigger] s[i]) || gives_way(s[i], ce, option)
}

pub open spec fn is_place_for(s: Seq<Item>, ce: Item, pos: int) -> bool {
    &&& is_place(s, ce.name, ce.stage, pos)
    &&& ce.stage == 0 ==> forall|i: int| 0 <= i < s.len() ==> (#[trigger] s[i]).name != ce.name
}

/// The entries among which `ce` is searched for: a sparse index is expanded if a sparse directory has it.
pub open spec fn searched<I: Entries>(index: I, ce: Item) -> Seq<Item> {
    let s = index.items();
    if index.sparse() && !(s.len() > 0 && slice_order(ce.name, s.last().name) == Ordering::Greater) && directory_before(s, ce.name, ce.stage) {
        index.full()
    } else {
        s
    }
}

/// The name has stage 0 and a higher one.
pub open spec fn mixed(s: Seq<Item>, name: Seq<u8>) -> bool {
    exists|i: int, j: int|
        0 <= i < s.len() && 0 <= j < s.len() && (#[trigger] s[i]).name == name && (#[trigger] s[j]).name == name && s[i].stage == 0 && s[j].stage != 0
}

/// `t` is the index `s` after `ce` was added to it, or was refused.
#[verifier::opaque]
pub open spec fn added(s: Seq<Item>, t: Seq<Item>, ce: Item, option: u32, ret: bool) -> bool {
    &&& increasing(t)
    // Where the entry added has a higher stage and its name stage 0, both are there.
    &&& forall|name: Seq<u8>| #[trigger] mixed(t, name) ==> mixed(s, name) || name == ce.name && ce.stage != 0 && ret && has_stage_0(s, name)
    &&& forall|i: int| 0 <= i < t.len() ==> s.contains(#[trigger] t[i]) || ret && t[i] == ce
    &&& forall|i: int| 0 <= i < s.len() ==> t.contains(#[trigger] s[i]) || gives_way(s[i], ce, option)
    &&& ret ==> exists|i: int| 0 <= i < t.len() && (#[trigger] t[i]).name == ce.name && t[i].stage == ce.stage && (option & 16 == 0 ==> t[i] == ce)
}

pub open spec fn has_stage_0(s: Seq<Item>, name: Seq<u8>) -> bool {
    exists|i: int| 0 <= i < s.len() && (#[trigger] s[i]).name == name && s[i].stage == 0
}

/// `t` is the index after the entry at `nr` was renamed: it is removed, and added again with the new name.
pub open spec fn renames<I: Entries>(index: I, t: Seq<Item>, nr: int, name: Seq<u8>) -> bool {
    let ce = Item { name, ..index.items()[nr] };
    exists|mid: I, ret: bool|
        mid.items() == index.items().remove(nr) && mid.sparse() == index.sparse() && #[trigger] added(searched(mid, ce), t, ce, 3, ret)
}

// Sorting

/// The comparisons of any three entries fit together.
pub proof fn entries_have_an_order(x: Item, y: Item, z: Item)
    ensures
        item_order(x, y) == Ordering::Less <==> item_order(y, x) == Ordering::Greater,
        item_order(x, y) != Ordering::Greater && item_order(y, z) != Ordering::Greater ==> item_order(x, z) != Ordering::Greater,
{
    index_order_reversed(x.name, x.stage, y.name, y.stage);
    index_order_equal(x.name, x.stage, y.name, y.stage);
    index_order_equal(y.name, y.stage, z.name, z.stage);
    if less(x, y) && less(y, z) {
        index_order_transitive(x.name, x.stage, y.name, y.stage, z.name, z.stage);
    }
}

pub proof fn different_ones_increase<E: IndexEntry>(s: Seq<E>, t: Seq<E>)
    requires
        s.to_multiset() == t.to_multiset(),
        in_order(items(t)),
    ensures
        all_different(items(s)) ==> increasing(items(t)),
{
    broadcast use vstd::seq_lib::group_to_multiset_ensures;

    if all_different(items(s)) {
        assert forall|i: int, j: int| 0 <= i < s.len() && 0 <= j < s.len() && i != j implies s[i] != s[j] by {
            let (x, y) = if i < j { (items(s)[i], items(s)[j]) } else { (items(s)[j], items(s)[i]) };
            index_order_equal(x.name, x.stage, y.name, y.stage);
            assert(item_order(x, y) != Ordering::Equal);
        }
        s.lemma_multiset_has_no_duplicates();
        t.lemma_multiset_has_no_duplicates_conv();
        assert forall|i: int, j: int| 0 <= i < j < t.len() implies less(#[trigger] items(t)[i], #[trigger] items(t)[j]) by {
            assert(t.to_multiset().count(t[i]) > 0 && t.to_multiset().count(t[j]) > 0);
            assert(s.contains(t[i]) && s.contains(t[j]));
            let (a, b) = (s.index_of(t[i]), s.index_of(t[j]));
            assert(a != b);
            let (x, y) = (items(s)[a], items(s)[b]);
            index_order_equal(x.name, x.stage, y.name, y.stage);
            index_order_equal(y.name, y.stage, x.name, x.stage);
            assert(item_order(x, y) != Ordering::Equal);
        }
    }
}

/// One more entry is taken from the list or left in it.
pub proof fn filter_next<E: IndexEntry>(s: Seq<E>, n: int)
    ensures
        0 <= n < s.len() ==> {
            let (marked, kept) = (|ce: E| ce.item().removed, |ce: E| !ce.item().removed);
            &&& s.take(n + 1).filter(marked) == if s[n].item().removed { s.take(n).filter(marked).push(s[n]) } else { s.take(n).filter(marked) }
            &&& s.take(n + 1).filter(kept) == if s[n].item().removed { s.take(n).filter(kept) } else { s.take(n).filter(kept).push(s[n]) }
        },
{
    if 0 <= n < s.len() {
        reveal(Seq::filter);
        assert(s.take(n + 1).drop_last() =~= s.take(n));
    }
}

/// One step through the two filters used by take_marked. A negative result means no marks remain.
proof fn first_marked<E: IndexEntry>(s: Seq<E>) -> (pos: int)
    ensures
        ({
            let (mark, keep) = (|e: E| e.item().removed, |e: E| !e.item().removed);
            if s.filter(mark).len() == 0 {
                pos == -1 && s.filter(keep) == s
            } else {
                &&& 0 <= pos < s.len()
                &&& s[pos] == s.filter(mark)[0]
                &&& s.remove(pos).filter(keep) == s.filter(keep)
                &&& s.remove(pos).filter(mark) == s.filter(mark).skip(1)
            }
        }),
    decreases s.len(),
{
    reveal(Seq::filter);
    if s.len() == 0 { return -1; }
    let t = s.drop_last();
    let pos = first_marked(t);
    let mark = |e: E| e.item().removed;
    if t.filter(mark).len() == 0 {
        if s.last().item().removed {
            assert(s.remove(s.len() - 1) =~= t);
            assert(s.filter(mark).skip(1) =~= t.filter(mark));
            s.len() - 1
        } else {
            assert(t.push(s.last()) =~= s);
            -1
        }
    } else {
        assert(s.remove(pos).drop_last() =~= t.remove(pos));
        assert(s.remove(pos).last() == s.last());
        assert(s.filter(mark)[0] == t.filter(mark)[0]);
        if s.last().item().removed {
            assert(s.filter(mark).skip(1) =~= t.filter(mark).skip(1).push(s.last()));
        }
        pos
    }
}

/// The physical list has already been compacted. The tree fits a ghost list with precisely the pending paths still in it.
pub open spec fn pending<I: Entries>(index: I, rest: Seq<I::Entry>) -> bool {
    exists|s: Seq<I::Entry>| {
        &&& increasing(#[trigger] items(s))
        &&& items(s.filter(|e: I::Entry| !e.item().removed)) == index.items()
        &&& s.filter(|e: I::Entry| e.item().removed) == rest
        &&& (index.tree() matches Some(it) ==> fits(it, Seq::empty(), items(s)))
    }
}

/// Connect the two postconditions of take_marked to the initial traversal invariant.
pub proof fn after_compaction<I: Entries>(index: I, s: Seq<I::Entry>, rest: Seq<I::Entry>)
    requires
        increasing(items(s)),
        index.tree() matches Some(it) ==> fits(it, Seq::empty(), items(s)),
        index.items() == items(s.filter(|e: I::Entry| !e.item().removed)),
        rest == s.filter(|e: I::Entry| e.item().removed),
    ensures pending(index, rest),
{
    assert(increasing(items(s)));
}

pub proof fn pending_step<I: Entries>(a: I, b: I, rest: Seq<I::Entry>)
    requires
        pending(a, rest), rest.len() > 0, a.items() == b.items(),
        tree_invalidated(a.tree(), b.tree(), rest[0].item().name),
    ensures pending(b, rest.skip(1)),
{
    let s = choose|s: Seq<I::Entry>| {
        &&& increasing(#[trigger] items(s))
        &&& items(s.filter(|e: I::Entry| !e.item().removed)) == a.items()
        &&& s.filter(|e: I::Entry| e.item().removed) == rest
        &&& (a.tree() matches Some(it) ==> fits(it, Seq::empty(), items(s)))
    };
    let pos = first_marked(s);
    let t = s.remove(pos);
    assert(items(t) =~= items(s).remove(pos));
    assert(items(s)[pos] == rest[0].item());
    removed_one(items(s), pos);
    removing_is_at_the_path(items(s), pos);
    follows_when_invalidated(a.tree(), b.tree(), items(s), rest[0].item().name);
    fits_after_the_change(b.tree(), items(s), items(t), rest[0].item().name);
    assert(increasing(items(t)));
}

pub proof fn pending_done<I: Entries>(index: I)
    requires pending(index, Seq::empty()),
    ensures tree_fits(index),
{
    let s = choose|s: Seq<I::Entry>| {
        &&& increasing(#[trigger] items(s))
        &&& items(s.filter(|e: I::Entry| !e.item().removed)) == index.items()
        &&& s.filter(|e: I::Entry| e.item().removed) == Seq::empty()
        &&& (index.tree() matches Some(it) ==> fits(it, Seq::empty(), items(s)))
    };
    first_marked(s);
}

/// Those that are left stay sorted.
pub proof fn marked_removed<E: IndexEntry>(s: Seq<E>)
    ensures
        increasing(items(s)) ==> increasing(items(s.filter(|ce: E| !ce.item().removed))),
    decreases s.len(),
{
    let kept = |ce: E| !ce.item().removed;
    reveal(Seq::filter);
    if s.len() > 0 && increasing(items(s)) {
        let t = s.drop_last();
        assert forall|i: int, j: int| 0 <= i < j < t.len() implies less(#[trigger] items(t)[i], #[trigger] items(t)[j]) by {
            assert(items(t)[i] == items(s)[i] && items(t)[j] == items(s)[j]);
        }
        marked_removed(t);
        assert forall|i: int| 0 <= i < t.filter(kept).len() implies less(#[trigger] items(t.filter(kept))[i], s.last().item()) by {
            let e = t.filter(kept)[i];
            assert(t.filter(kept).contains(e));
            t.lemma_filter_contains_rev(kept, e);
            let a = t.index_of(e);
            assert(items(s)[a] == t[a].item());
            assert(items(s)[s.len() - 1] == s.last().item());
        }
        let all = s.filter(kept);
        assert forall|i: int, j: int| 0 <= i < j < all.len() implies less(#[trigger] items(all)[i], #[trigger] items(all)[j]) by {
            if kept(s.last()) {
                assert(all == t.filter(kept).push(s.last()));
                assert(items(all)[i] == items(t.filter(kept))[i]);
                if j < all.len() - 1 {
                    assert(items(all)[j] == items(t.filter(kept))[j]);
                }
            }
        }
    }
}

// Names

/// What lies between a directory and something in it is in it, too.
pub proof fn between(dir: Seq<u8>, name: Seq<u8>, last: Seq<u8>)
    requires
        begins_with(last, dir),
        slice_order(dir, name) != Ordering::Greater,
        slice_order(name, last) != Ordering::Greater,
    ensures
        begins_with(name, dir),
    decreases dir.len(),
{
    if dir.len() == 0 {
        assert(name.subrange(0, 0) =~= dir);
    } else {
        assert(last[0] == last.subrange(0, dir.len() as int)[0]);
        assert(name.len() > 0 && name[0] == dir[0]);
        assert(last.drop_first().subrange(0, dir.len() - 1) =~= last.subrange(0, dir.len() as int).drop_first());
        between(dir.drop_first(), name.drop_first(), last.drop_first());
        assert(name.subrange(0, dir.len() as int) =~= seq![name[0]] + name.drop_first().subrange(0, dir.len() - 1));
        assert(dir =~= seq![dir[0]] + dir.drop_first());
    }
}

/// A directory comes before what is in it.
pub proof fn directory_first(dir: Seq<u8>, name: Seq<u8>)
    requires
        begins_with(name, dir),
    ensures
        slice_order(dir, name) == if dir.len() == name.len() { Ordering::Equal } else { Ordering::Less },
    decreases dir.len(),
{
    if dir.len() > 0 {
        assert(name[0] == name.subrange(0, dir.len() as int)[0]);
        assert(name.drop_first().subrange(0, dir.len() - 1) =~= name.subrange(0, dir.len() as int).drop_first());
        directory_first(dir.drop_first(), name.drop_first());
    }
}

/// `len` bytes are common to both; if `name` is greater, there is a byte behind them.
pub proof fn longer_if_greater(name: Seq<u8>, last: Seq<u8>, len: int)
    requires
        0 <= len <= name.len(),
        len <= last.len(),
        name.subrange(0, len) == last.subrange(0, len),
        len < name.len() && len < last.len() ==> name[len] != last[len],
        no_empty_component(name),
    ensures
        slice_order(name, last) == Ordering::Greater ==> len < name.len(),
        last.len() > 0 && last.last() == 0x2f && inside(name, last) ==> slice_order(name, last) == Ordering::Greater && name[len] != 0x2f,
{
    if len == name.len() {
        assert(name.subrange(0, len) =~= name);
        directory_first(name, last);
    }
    if last.len() > 0 && last.last() == 0x2f && inside(name, last) {
        if len < last.len() {
            assert(name[len] == name.subrange(0, last.len() as int)[len]);
        }
        assert(name[len - 1] == name.subrange(0, len)[len - 1]);
        directory_first(last, name);
        slice_order_reversed(last, name);
    }
}

/// A part of a name that lies in no sparse directory does not either.
pub proof fn not_expanded(s: Seq<Item>, name: Seq<u8>, len: int, stage: u32)
    requires
        0 <= len <= name.len(),
    ensures
        outside(s, name) ==> !directory_before(s, name.subrange(0, len), stage),
{
    if outside(s, name) && directory_before(s, name.subrange(0, len), stage) {
        let part = name.subrange(0, len);
        let pos = choose|pos: int| 0 < pos && #[trigger] is_place(s, part, stage, pos) && s[pos - 1].sparse_dir && inside(part, s[pos - 1].name);
        let dir = s[pos - 1].name;
        assert(name.subrange(0, dir.len() as int) =~= part.subrange(0, dir.len() as int));
    }
}

// Searching

pub open spec fn answer<'a, E: IndexEntry>(ce: E) -> (&'a [u8], u32) {
    (ce.bytes(), ce.item().stage)
}

/// The search in a list of entries tells what `found_at()` says.
pub proof fn search_tells<'a, E: IndexEntry, F: Fn(usize) -> (&'a [u8], u32)>(
    cache: Seq<E>,
    entry: F,
    name: Seq<u8>,
    stage: u32,
    found: Result<usize, usize>,
)
    requires
        cache.len() <= usize::MAX,
        forall|i: usize| i < cache.len() ==> #[trigger] entry.ensures((i,), answer(cache[i as int])),
        forall|i: usize, e: (&'a [u8], u32)|
            i < cache.len() && #[trigger] entry.ensures((i,), e) ==> e.0@ == cache[i as int].item().name && e.1 == cache[i as int].item().stage,
        match found {
            Ok(pos) => pos < cache.len() && forall|e: (&'a [u8], u32)| #[trigger] entry.ensures((pos,), e) ==> e.0@ == name && e.1 == stage,
            Err(pos) => pos <= cache.len() && before(entry, pos as int, name, stage) && after_or_at(
                entry,
                pos as int,
                cache.len() as int,
                name,
                stage,
            ),
        },
    ensures
        found_at(items(cache), name, stage, found),
{
    let s = items(cache);
    match found {
        Ok(pos) => {
            assert(entry.ensures((pos,), answer(cache[pos as int])));
        },
        Err(pos) => {
            assert forall|i: int| 0 <= i < pos implies index_order((#[trigger] s[i]).name, s[i].stage, name, stage) == Ordering::Less by {
                let i = i as usize;
                assert(entry.ensures((i,), answer(cache[i as int])));
            }
            assert forall|i: int| pos <= i < s.len() implies index_order(name, stage, (#[trigger] s[i]).name, s[i].stage) == Ordering::Less by {
                let i = i as usize;
                assert(entry.ensures((i,), answer(cache[i as int])));
            }
        },
    }
}

/// There is one place for an entry at most.
pub proof fn one_place(s: Seq<Item>, name: Seq<u8>, stage: u32, found: Result<usize, usize>)
    requires
        found_at(s, name, stage, found),
    ensures
        directory_before(s, name, stage) <==> (found matches Err(pos) && pos > 0 && s[pos - 1].sparse_dir && inside(name, s[pos - 1].name)),
{
    assert forall|i: int| 0 <= i < s.len() implies !(index_order((#[trigger] s[i]).name, s[i].stage, name, stage) == Ordering::Less
        && index_order(name, stage, s[i].name, s[i].stage) == Ordering::Less) by {
        index_order_reversed(name, stage, s[i].name, s[i].stage);
    }
    if directory_before(s, name, stage) {
        let p = choose|p: int| 0 < p && #[trigger] is_place(s, name, stage, p) && s[p - 1].sparse_dir && inside(name, s[p - 1].name);
        match found {
            Ok(pos) => index_order_equal(name, stage, name, stage),
            Err(pos) => if p < pos {
                let _ = s[p];
            } else if pos < p {
                let _ = s[pos as int];
            },
        }
    }
}

/// If the search did not expand the index, no sparse directory has the entry, except for the last one behind which the entry is put.
pub proof fn no_directory_has_it(s: Seq<Item>, ce: Item, pos: int)
    requires
        increasing(s),
        directories_are_sparse(s),
        is_place(s, ce.name, ce.stage, pos),
    ensures
        !directory_before(s, ce.name, ce.stage) ==> outside(s, ce.name),
        pos == s.len() ==> outside(s, ce.name) || last_is_directory_of(s, ce.name),
{
    if !outside(s, ce.name) {
        let i = choose|i: int| 0 <= i < s.len() && (#[trigger] s[i]).sparse_dir && inside(ce.name, s[i].name);
        directory_first(s[i].name, ce.name);
        if i >= pos {
            slice_order_reversed(s[i].name, ce.name);
            slice_order_reversed(ce.name, s[i].name);
        }
        let (d, e) = (s[i], s[pos - 1]);
        if i < pos - 1 {
            assert(less(d, e));
            between(d.name, e.name, ce.name);
        }
        assert(i == pos - 1);
    }
}

pub proof fn place_at_end(s: Seq<Item>, ce: Item)
    requires
        increasing(s),
        s.len() > 0,
        slice_order(ce.name, s.last().name) == Ordering::Greater,
    ensures
        is_place(s, ce.name, ce.stage, s.len() as int),
{
    broadcast use index_order_laws;

    let last = s.last();
    slice_order_reversed(last.name, ce.name);
    slice_order_reversed(ce.name, last.name);
    assert(less(last, ce));
    assert forall|i: int| 0 <= i < s.len() implies less(#[trigger] s[i], ce) by {
        if i < s.len() - 1 {
            index_order_transitive(s[i].name, s[i].stage, last.name, last.stage, ce.name, ce.stage);
        }
    }
}

// Removing

pub proof fn removed_one(s: Seq<Item>, pos: int)
    requires
        0 <= pos < s.len(),
    ensures
        increasing(s) ==> increasing(s.remove(pos)),
        forall|i: int| 0 <= i < s.len() - 1 ==> s.contains(#[trigger] s.remove(pos)[i]),
        forall|i: int| 0 <= i < s.len() ==> i == pos || s.remove(pos).contains(#[trigger] s[i]),
{
    let t = s.remove(pos);
    assert forall|i: int| 0 <= i < s.len() implies i == pos || t.contains(#[trigger] s[i]) by {
        if i < pos {
            assert(t[i] == s[i]);
        } else if i > pos {
            assert(t[i - 1] == s[i]);
        }
    }
}

pub proof fn conflict_removed(s: Seq<Item>, t: Seq<Item>, ce: Item, pos: int)
    requires
        without_conflicts(s, t, ce, true),
        0 <= pos < t.len(),
        conflicts(t[pos], ce),
    ensures
        without_conflicts(s, t.remove(pos), ce, true),
        forall|name: Seq<u8>| #[trigger] outside(t, name) ==> outside(t.remove(pos), name),
{
    removed_one(t, pos);
}

/// Another stage of the entry goes, or one that is in its place.
pub proof fn other_stage_removed(s: Seq<Item>, t: Seq<Item>, ce: Item, option: u32, pos: int)
    requires
        without(s, t, ce, option),
        0 <= pos < t.len(),
        t[pos].name == ce.name,
        ce.stage == 0,
        is_place(t, ce.name, ce.stage, pos),
    ensures
        without(s, t.remove(pos), ce, option),
        is_place(t.remove(pos), ce.name, ce.stage, pos),
        outside(t, ce.name) ==> outside(t.remove(pos), ce.name),
{
    removed_one(t, pos);
}

pub proof fn no_other_stage(t: Seq<Item>, ce: Item, pos: int)
    requires
        increasing(t),
        is_place(t, ce.name, ce.stage, pos),
        ce.stage == 0,
        pos < t.len() ==> t[pos].name != ce.name,
    ensures
        is_place_for(t, ce, pos),
{
    broadcast use index_order_laws;

    assert forall|i: int| 0 <= i < t.len() implies (#[trigger] t[i]).name != ce.name by {
        if i > pos && t[i].name == ce.name {
            let e = t[pos];
            assert(less(e, t[i]));
            slice_order_equal(e.name, ce.name);
            slice_order_equal(ce.name, e.name);
            slice_order_reversed(e.name, ce.name);
        }
    }
}

pub proof fn both_steps(s: Seq<Item>, t: Seq<Item>, u: Seq<Item>, ce: Item, option: u32, pos: int)
    requires
        without(s, t, ce, option),
        is_place_for(t, ce, pos),
        without_conflicts(t, u, ce, option & 2 != 0),
        option & 4 == 0,
    ensures
        without(s, u, ce, option),
        forall|i: int| 0 <= i < u.len() ==> (#[trigger] u[i]).name != ce.name || u[i].stage != ce.stage && ce.stage != 0,
{
    broadcast use index_order_laws;

    assert forall|i: int| 0 <= i < s.len() implies u.contains(#[trigger] s[i]) || gives_way(s[i], ce, option) by {
        if t.contains(s[i]) {
            let j = t.index_of(s[i]);
            assert(t[j] == s[i]);
        }
    }
    assert forall|i: int| 0 <= i < u.len() implies s.contains(#[trigger] u[i]) by {
        let j = t.index_of(u[i]);
        assert(t[j] == u[i]);
    }
    assert forall|i: int| 0 <= i < u.len() implies (#[trigger] u[i]).name != ce.name || u[i].stage != ce.stage && ce.stage != 0 by {
        let j = t.index_of(u[i]);
        assert(t[j] == u[i]);
        index_order_equal(t[j].name, t[j].stage, ce.name, ce.stage);
        index_order_equal(ce.name, ce.stage, t[j].name, t[j].stage);
    }
}

// Adding

pub proof fn not_added(s: Seq<Item>, t: Seq<Item>, ce: Item, option: u32)
    requires
        without(s, t, ce, option),
    ensures
        added(s, t, ce, option, false),
{
    reveal(added);
    assert forall|name: Seq<u8>| #[trigger] mixed(t, name) implies mixed(s, name) by {
        let (i, j) = choose|i: int, j: int|
            0 <= i < t.len() && 0 <= j < t.len() && (#[trigger] t[i]).name == name && (#[trigger] t[j]).name == name && t[i].stage == 0
                && t[j].stage != 0;
        let (a, b) = (s.index_of(t[i]), s.index_of(t[j]));
        assert(s[a] == t[i] && s[b] == t[j]);
    }
}

pub proof fn was_there(s: Seq<Item>, ce: Item, option: u32, pos: int)
    requires
        increasing(s),
        0 <= pos < s.len(),
        s[pos].name == ce.name,
        s[pos].stage == ce.stage,
    ensures
        option & 16 == 0 ==> added(s, s.update(pos, ce), ce, option, true),
        option & 16 != 0 ==> added(s, s, ce, option, true),
{
    reveal(added);
    let t = s.update(pos, ce);
    assert forall|name: Seq<u8>| #[trigger] mixed(t, name) implies mixed(s, name) by {
        let (i, j) = choose|i: int, j: int|
            0 <= i < t.len() && 0 <= j < t.len() && (#[trigger] t[i]).name == name && (#[trigger] t[j]).name == name && t[i].stage == 0
                && t[j].stage != 0;
        assert(s[i].name == name && s[j].name == name && s[i].stage == 0 && s[j].stage != 0);
    }
    assert(t[pos] == ce);
    assert forall|i: int| 0 <= i < s.len() implies t.contains(#[trigger] s[i]) || gives_way(s[i], ce, option) by {
        if i != pos {
            assert(t[i] == s[i]);
        }
    }
}

pub proof fn inserted(s: Seq<Item>, u: Seq<Item>, ce: Item, option: u32, pos: int)
    requires
        without(s, u, ce, option),
        is_place_for(u, ce, pos),
    ensures
        added(s, u.insert(pos, ce), ce, option, true),
{
    reveal(added);
    let t = u.insert(pos, ce);
    assert(t[pos] == ce);
    assert forall|i: int| 0 <= i < t.len() implies s.contains(#[trigger] t[i]) || t[i] == ce by {
        if i < pos {
            assert(t[i] == u[i]);
        } else if i > pos {
            assert(t[i] == u[i - 1]);
        }
    }
    assert forall|i: int| 0 <= i < u.len() implies t.contains(#[trigger] u[i]) by {
        assert(t[if i < pos { i } else { i + 1 }] == u[i]);
    }
    assert forall|i: int| 0 <= i < s.len() implies t.contains(#[trigger] s[i]) || gives_way(s[i], ce, option) by {
        if u.contains(s[i]) {
            let j = u.index_of(s[i]);
            assert(u[j] == s[i]);
        }
    }
    assert forall|name: Seq<u8>| #[trigger] mixed(t, name) implies mixed(s, name) || name == ce.name && ce.stage != 0 && has_stage_0(s, name) by {
        let (i, j) = choose|i: int, j: int|
            0 <= i < t.len() && 0 <= j < t.len() && (#[trigger] t[i]).name == name && (#[trigger] t[j]).name == name && t[i].stage == 0
                && t[j].stage != 0;
        if i != pos {
            let a = s.index_of(t[i]);
            assert(t[i] == u[if i < pos { i } else { i - 1 }]);
            assert(s[a] == t[i]);
        }
        if j != pos {
            let b = s.index_of(t[j]);
            assert(t[j] == u[if j < pos { j } else { j - 1 }]);
            assert(s[b] == t[j]);
        }
    }
}

} // verus!
