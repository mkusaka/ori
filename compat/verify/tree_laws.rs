//! The counts of a cache tree (I04), for index.rs.

use crate::cache_tree::{CacheTree, CacheTreeSub};
use crate::*;

verus! {

// Trusted (T2): the standard library does what it documents.
pub assume_specification<T, A: std::alloc::Allocator>[ Vec::<T, A>::into_boxed_slice ](v: Vec<T, A>) -> (ret: Box<[T], A>)
    ensures
        ret@ == v@,
;

/// The path of a directory in `base`, with the slash at its end.
pub open spec fn directory(base: Seq<u8>, name: Seq<u8>) -> Seq<u8> {
    base + name.push(0x2f)
}

/// The number of entries whose names begin with `base`.
pub open spec fn count(s: Seq<Item>, base: Seq<u8>) -> nat
    decreases s.len(),
{
    if s.len() == 0 { 0 } else { count(s.drop_last(), base) + if begins_with(s.last().name, base) { 1nat } else { 0 } }
}

// The subtrees

/// By length, then by name.
pub open spec fn sub_order(a: Seq<u8>, b: Seq<u8>) -> Ordering {
    if a.len() == b.len() { slice_order(a, b) } else { number_order(a.len() as int, b.len() as int) }
}

pub broadcast proof fn sub_order_laws(a: Seq<u8>, b: Seq<u8>)
    ensures
        (#[trigger] sub_order(a, b) == Ordering::Equal) == (a == b),
        (sub_order(a, b) == Ordering::Less) == (sub_order(b, a) == Ordering::Greater),
{
    slice_order_equal(a, b);
    slice_order_reversed(a, b);
}

pub proof fn sub_order_transitive(a: Seq<u8>, b: Seq<u8>, c: Seq<u8>)
    ensures
        sub_order(a, b) == Ordering::Less && sub_order(b, c) == Ordering::Less ==> sub_order(a, c) == Ordering::Less,
{
    if a.len() == b.len() && b.len() == c.len() && slice_order(a, b) == Ordering::Less && slice_order(b, c) == Ordering::Less {
        slice_order_transitive(a, b, c);
    }
}

pub open spec fn names_increase<O>(down: Seq<CacheTreeSub<O>>) -> bool {
    forall|i: int, j: int| 0 <= i < j < down.len() ==> sub_order((#[trigger] down[i]).name@, (#[trigger] down[j]).name@) == Ordering::Less
}

/// `path` is not there, and belongs to `pos`.
pub open spec fn sub_place<O>(down: Seq<CacheTreeSub<O>>, path: Seq<u8>, pos: int) -> bool {
    &&& 0 <= pos <= down.len()
    &&& forall|i: int| 0 <= i < pos ==> sub_order((#[trigger] down[i]).name@, path) == Ordering::Less
    &&& forall|i: int| pos <= i < down.len() ==> sub_order(path, (#[trigger] down[i]).name@) == Ordering::Less
}

pub proof fn halves<O>(down: Seq<CacheTreeSub<O>>, path: Seq<u8>, mi: int)
    requires
        names_increase(down),
        0 <= mi < down.len(),
    ensures
        sub_order(path, down[mi].name@) == Ordering::Equal ==> path == down[mi].name@,
        sub_order(path, down[mi].name@) == Ordering::Less ==> forall|i: int|
            mi <= i < down.len() ==> sub_order(path, (#[trigger] down[i]).name@) == Ordering::Less,
        sub_order(path, down[mi].name@) == Ordering::Greater ==> forall|i: int|
            0 <= i <= mi ==> sub_order((#[trigger] down[i]).name@, path) == Ordering::Less,
{
    let mid = down[mi].name@;
    sub_order_laws(path, mid);
    sub_order_laws(mid, path);
    assert forall|i: int| mi <= i < down.len() && sub_order(path, mid) == Ordering::Less implies sub_order(path, (#[trigger] down[i]).name@)
        == Ordering::Less by {
        sub_order_transitive(path, mid, down[i].name@);
    }
    assert forall|i: int| 0 <= i <= mi && sub_order(path, mid) == Ordering::Greater implies sub_order((#[trigger] down[i]).name@, path)
        == Ordering::Less by {
        sub_order_transitive(down[i].name@, mid, path);
    }
}

pub proof fn sub_inserted<O>(down: Seq<CacheTreeSub<O>>, sub: CacheTreeSub<O>, pos: int)
    requires
        names_increase(down),
        sub_place(down, sub.name@, pos),
    ensures
        names_increase(down.insert(pos, sub)),
{
    let new = down.insert(pos, sub);
    assert forall|i: int, j: int| 0 <= i < j < new.len() implies sub_order((#[trigger] new[i]).name@, (#[trigger] new[j]).name@)
        == Ordering::Less by {
        if i != pos {
            assert(new[i] == down[if i < pos { i } else { i - 1 }]);
        }
        if j != pos {
            assert(new[j] == down[if j < pos { j } else { j - 1 }]);
        }
    }
}

/// The names of all parts are sorted and have no slash.
pub open spec fn sound<O>(it: CacheTree<O>) -> bool
    decreases it,
{
    &&& names_increase(it.down@)
    &&& forall|i: int| 0 <= i < it.down@.len() ==> no_slash((#[trigger] it.down@[i]).name@) && sound(it.down@[i].cache_tree)
}

/// Each valid part has the number of entries that the index `s` has below its path. `base` is the path of `it`.
pub open spec fn fits<O>(it: CacheTree<O>, base: Seq<u8>, s: Seq<Item>) -> bool
    decreases it,
{
    &&& it.entry_count >= 0 ==> it.entry_count == count(s, base)
    &&& names_increase(it.down@)
    &&& forall|i: int|
        0 <= i < it.down@.len() ==> no_slash((#[trigger] it.down@[i]).name@) && fits(
            it.down@[i].cache_tree,
            directory(base, it.down@[i].name@),
            s,
        )
}

pub open spec fn sub_fits<O>(sub: CacheTreeSub<O>, base: Seq<u8>, s: Seq<Item>) -> bool {
    no_slash(sub.name@) && fits(sub.cache_tree, directory(base, sub.name@), s)
}

pub proof fn fits_is_sound<O>(it: CacheTree<O>, base: Seq<u8>, s: Seq<Item>)
    requires
        fits(it, base, s),
    ensures
        sound(it),
    decreases it,
{
    assert forall|i: int| 0 <= i < it.down@.len() implies no_slash((#[trigger] it.down@[i]).name@) && sound(it.down@[i].cache_tree) by {
        fits_is_sound(it.down@[i].cache_tree, directory(base, it.down@[i].name@), s);
    }
}

/// Only what is below `base` matters.
pub proof fn same_below<O>(it: CacheTree<O>, base: Seq<u8>, s: Seq<Item>, t: Seq<Item>)
    requires
        fits(it, base, s),
        forall|b: Seq<u8>| begins_with(b, base) ==> #[trigger] count(s, b) == count(t, b),
    ensures
        fits(it, base, t),
    decreases it,
{
    assert(begins_with(base, base)) by {
        assert(base.subrange(0, base.len() as int) =~= base);
    }
    let _ = count(s, base);
    assert forall|i: int| 0 <= i < it.down@.len() implies no_slash((#[trigger] it.down@[i]).name@) && fits(
        it.down@[i].cache_tree,
        directory(base, it.down@[i].name@),
        t,
    ) by {
        let dir = directory(base, it.down@[i].name@);
        assert forall|b: Seq<u8>| begins_with(b, dir) implies #[trigger] count(s, b) == count(t, b) by {
            longer_path(b, dir, base);
        }
        same_below(it.down@[i].cache_tree, dir, s, t);
    }
}

proof fn longer_path(b: Seq<u8>, dir: Seq<u8>, base: Seq<u8>)
    requires
        begins_with(b, dir),
        begins_with(dir, base) || dir.len() >= base.len() && dir.subrange(0, base.len() as int) =~= base,
    ensures
        begins_with(b, base),
{
    assert(b.subrange(0, base.len() as int) =~= b.subrange(0, dir.len() as int).subrange(0, base.len() as int));
}

// Changes of the index

/// One of the two is the directory `dir` or in it, or has it.
pub open spec fn related(a: Seq<u8>, dir: Seq<u8>) -> bool {
    begins_with(a, dir) || begins_with(dir, a)
}

/// The number of entries may only differ where the entry `path` belongs to, and below it.
pub open spec fn changed_at(s: Seq<Item>, t: Seq<Item>, path: Seq<u8>) -> bool {
    forall|b: Seq<u8>| !related(b, path.push(0x2f)) ==> #[trigger] count(s, b) == count(t, b)
}

/// The path is not there.
pub proof fn not_there<O>(down: Seq<CacheTreeSub<O>>, path: Seq<u8>, pos: int)
    requires
        sub_place(down, path, pos),
    ensures
        forall|i: int| 0 <= i < down.len() ==> (#[trigger] down[i]).name@ != path,
{
    sub_order_laws(path, path);
}

/// The step of `invalidate()`: the part itself is invalid, and the subtree at `pos` with the name between `base` and `end` is invalidated or
/// gone. If there is none, `pos` is -1.
pub proof fn invalidated<O>(old: CacheTree<O>, new: CacheTree<O>, path: Seq<u8>, base: int, end: int, pos: int)
    requires
        0 <= base <= end <= path.len(),
        sound(old),
        no_slash(path.subrange(base, end)),
        end < path.len() ==> path[end] == 0x2f,
        new.entry_count == -1,
        -1 <= pos < old.down@.len(),
        if pos < 0 {
            new.down@ == old.down@ && forall|i: int| 0 <= i < old.down@.len() ==> (#[trigger] old.down@[i]).name@ != path.subrange(base, end)
        } else {
            &&& old.down@[pos].name@ == path.subrange(base, end)
            &&& if end == path.len() {
                new.down@ == old.down@.remove(pos)
            } else {
                &&& new.down@.len() == old.down@.len()
                &&& new.down@[pos].name@ == old.down@[pos].name@
                &&& sound(new.down@[pos].cache_tree)
                &&& forall|i: int| 0 <= i < old.down@.len() && i != pos ==> #[trigger] new.down@[i] == old.down@[i]
                &&& forall|s: Seq<Item>, t: Seq<Item>|
                    #![trigger fits(old.down@[pos].cache_tree, path.subrange(0, end + 1), s), changed_at(s, t, path)]
                    fits(old.down@[pos].cache_tree, path.subrange(0, end + 1), s) && changed_at(s, t, path)
                        ==> fits(new.down@[pos].cache_tree, path.subrange(0, end + 1), t)
            }
        },
    ensures
        sound(new),
        forall|s: Seq<Item>, t: Seq<Item>|
            #![trigger fits(old, path.subrange(0, base), s), changed_at(s, t, path)]
            fits(old, path.subrange(0, base), s) && changed_at(s, t, path) ==> fits(new, path.subrange(0, base), t),
{
    let name = path.subrange(base, end);
    let to = path.subrange(0, base);
    let removed = pos >= 0 && end == path.len();
    // Where a subtree was before.
    let from = |i: int| if removed && i >= pos { i + 1 } else { i };
    assert forall|i: int| 0 <= i < new.down@.len() implies {
        &&& 0 <= #[trigger] from(i) < old.down@.len()
        &&& new.down@[i].name@ == old.down@[from(i)].name@
        &&& from(i) != pos ==> new.down@[i] == old.down@[from(i)] && new.down@[i].name@ != name
    } by {
        if pos >= 0 && from(i) != pos {
            sub_order_laws(old.down@[pos].name@, old.down@[from(i)].name@);
            sub_order_laws(old.down@[from(i)].name@, old.down@[pos].name@);
        }
    }
    assert(names_increase(new.down@)) by {
        assert forall|i: int, j: int| 0 <= i < j < new.down@.len() implies sub_order(
            (#[trigger] new.down@[i]).name@,
            (#[trigger] new.down@[j]).name@,
        ) == Ordering::Less by {
            let (a, b) = (from(i), from(j));
            assert(sub_order(old.down@[a].name@, old.down@[b].name@) == Ordering::Less);
        }
    }
    assert forall|i: int| 0 <= i < new.down@.len() implies no_slash((#[trigger] new.down@[i]).name@) && sound(new.down@[i].cache_tree) by {
        let a = from(i);
        assert(no_slash(old.down@[a].name@) && sound(old.down@[a].cache_tree));
    }
    assert forall|s: Seq<Item>, t: Seq<Item>|
        #![trigger fits(old, path.subrange(0, base), s), changed_at(s, t, path)]
        fits(old, path.subrange(0, base), s) && changed_at(s, t, path) implies fits(new, path.subrange(0, base), t) by {
        assert forall|i: int| 0 <= i < new.down@.len() implies no_slash((#[trigger] new.down@[i]).name@) && fits(
            new.down@[i].cache_tree,
            directory(to, new.down@[i].name@),
            t,
        ) by {
            let a = from(i);
            let sub = old.down@[a];
            assert(no_slash(sub.name@) && fits(sub.cache_tree, directory(to, sub.name@), s));
            if a == pos {
                assert(directory(to, name) =~= path.subrange(0, end + 1));
            } else {
                let dir = directory(to, sub.name@);
                other_directory(path, base, end, sub.name@);
                assert forall|b: Seq<u8>| begins_with(b, dir) implies #[trigger] count(s, b) == count(t, b) by {
                    also_unrelated(b, dir, path.push(0x2f));
                }
                same_below(sub.cache_tree, dir, s, t);
            }
        }
    }
}

proof fn also_unrelated(b: Seq<u8>, dir: Seq<u8>, path: Seq<u8>)
    requires
        begins_with(b, dir),
        !related(dir, path),
    ensures
        !related(b, path),
{
    if begins_with(b, path) {
        if dir.len() >= path.len() {
            assert(dir.subrange(0, path.len() as int) =~= b.subrange(0, dir.len() as int).subrange(0, path.len() as int));
            assert(dir.subrange(0, path.len() as int) =~= b.subrange(0, path.len() as int));
        } else {
            assert(path.subrange(0, dir.len() as int) =~= b.subrange(0, path.len() as int).subrange(0, dir.len() as int));
            assert(path.subrange(0, dir.len() as int) =~= b.subrange(0, dir.len() as int));
        }
    }
    if begins_with(path, b) {
        longer_path(path, b, dir);
    }
}

/// Another name in the same directory.
proof fn other_directory(path: Seq<u8>, base: int, end: int, name: Seq<u8>)
    requires
        0 <= base <= end <= path.len(),
        no_slash(path.subrange(base, end)),
        end < path.len() ==> path[end] == 0x2f,
        no_slash(name),
        name != path.subrange(base, end),
    ensures
        !related(directory(path.subrange(0, base), name), path.push(0x2f)),
{
    let dir = directory(path.subrange(0, base), name);
    let full = path.push(0x2f);
    let own = path.subrange(base, end);
    if related(dir, full) {
        let len = if dir.len() < full.len() { dir.len() } else { full.len() } as int;
        assert forall|i: int| 0 <= i < len implies dir[i] == full[i] by {
            if begins_with(dir, full) {
                assert(dir.subrange(0, len)[i] == full[i]);
            } else {
                assert(full.subrange(0, len)[i] == dir[i]);
            }
        }
        assert(full[end] == 0x2f);
        assert(dir[base + name.len()] == 0x2f);
        if name.len() < own.len() {
            assert(full[base + name.len()] == own[name.len() as int]);
        } else if name.len() > own.len() {
            assert(dir[end] == name[end - base]);
        } else {
            assert forall|i: int| 0 <= i < name.len() implies name[i] == own[i] by {
                assert(dir[base + i] == full[base + i]);
            }
            assert(name =~= own);
        }
    }
}

// Counting

/// What `cache_tree_update()` is given, and each part of it: the entries from the first one in `base` on. The index is merged, no entry is
/// marked with `CE_REMOVE`, and a name ends in a slash only if it is that of a sparse directory.
pub open spec fn can_update(s: Seq<Item>, base: Seq<u8>) -> bool {
    &&& increasing(s)
    &&& directories_are_sparse(s)
    &&& forall|i: int|
        0 <= i < s.len() ==> (#[trigger] s[i]).stage == 0 && !s[i].removed && s[i].name.len() > 0 && (s[i].name.last() == 0x2f ==> s[i].sparse_dir)
    &&& base.len() > 0 ==> base.last() == 0x2f && s.len() > 0 && begins_with(s[0].name, base)
}

pub open spec fn longest(s: Seq<Item>) -> int
    decreases s.len(),
{
    if s.len() == 0 {
        0
    } else if s.last().name.len() > longest(s.drop_last()) {
        s.last().name.len() as int
    } else {
        longest(s.drop_last())
    }
}

proof fn longest_is_longest(s: Seq<Item>, i: int)
    requires
        0 <= i < s.len(),
    ensures
        s[i].name.len() <= longest(s),
    decreases s.len(),
{
    if i < s.len() - 1 {
        longest_is_longest(s.drop_last(), i);
        assert(s.drop_last()[i] == s[i]);
    }
}

proof fn longest_is_there(s: Seq<Item>)
    ensures
        s.len() > 0 ==> exists|i: int| 0 <= i < s.len() && (#[trigger] s[i]).name.len() == longest(s) || longest(s) == 0,
        longest(s) >= 0,
    decreases s.len(),
{
    if s.len() > 0 {
        longest_is_there(s.drop_last());
        if s.last().name.len() > longest(s.drop_last()) {
            assert(s[s.len() - 1].name.len() == longest(s));
        } else if longest(s) != 0 {
            let i = choose|i: int| 0 <= i < s.len() - 1 && (#[trigger] s.drop_last()[i]).name.len() == longest(s.drop_last());
            assert(s[i].name.len() == longest(s));
        }
    }
}

/// The entries from `i` on.
proof fn count_from(s: Seq<Item>, base: Seq<u8>, i: int)
    requires
        0 <= i <= s.len(),
        forall|k: int| 0 <= k < i ==> !begins_with((#[trigger] s[k]).name, base),
    ensures
        count(s.skip(i), base) == count(s, base),
    decreases s.len(),
{
    if i == s.len() {
        assert(s.skip(i).len() == 0);
        if i > 0 {
            assert(s.drop_last().skip(i - 1).len() == 0);
            assert forall|k: int| 0 <= k < i - 1 implies !begins_with((#[trigger] s.drop_last()[k]).name, base) by {
                assert(s.drop_last()[k] == s[k]);
            }
            count_from(s.drop_last(), base, i - 1);
            assert(!begins_with(s[i - 1].name, base));
        }
    } else {
        assert forall|k: int| 0 <= k < i implies !begins_with((#[trigger] s.drop_last()[k]).name, base) by {
            assert(s.drop_last()[k] == s[k]);
        }
        count_from(s.drop_last(), base, i);
        assert(s.skip(i).drop_last() =~= s.drop_last().skip(i));
        assert(s.skip(i).last() == s.last());
    }
}

/// `n` entries at the start.
pub proof fn count_first(s: Seq<Item>, base: Seq<u8>, n: int)
    requires
        0 <= n <= s.len(),
        forall|k: int| 0 <= k < n ==> begins_with((#[trigger] s[k]).name, base),
        forall|k: int| n <= k < s.len() ==> !begins_with((#[trigger] s[k]).name, base),
    ensures
        count(s, base) == n,
    decreases s.len(),
{
    if s.len() > 0 {
        let t = s.drop_last();
        assert forall|k: int| 0 <= k < t.len() implies #[trigger] t[k] == s[k] by {}
        count_first(t, base, if n < s.len() { n } else { n - 1 });
        let _ = s[s.len() - 1];
    }
}

/// The names do not decrease.
proof fn names_in_order(s: Seq<Item>, i: int, j: int)
    requires
        increasing(s),
        0 <= i <= j < s.len(),
    ensures
        slice_order(s[i].name, s[j].name) != Ordering::Greater,
{
    slice_order_equal(s[i].name, s[j].name);
    if i < j {
        assert(less(s[i], s[j]));
    }
}

/// The entries in a directory are together: if the first entry is in it, those that are not come behind all that are.
proof fn together(s: Seq<Item>, base: Seq<u8>, i: int, j: int)
    requires
        increasing(s),
        0 <= i <= j < s.len(),
        begins_with(s[0].name, base),
        begins_with(s[j].name, base),
    ensures
        begins_with(s[i].name, base),
{
    names_in_order(s, 0, i);
    names_in_order(s, i, j);
    directory_first(base, s[0].name);
    slice_order_equal(base, s[0].name);
    slice_order_equal(s[0].name, s[i].name);
    if slice_order(base, s[0].name) == Ordering::Less && slice_order(s[0].name, s[i].name) == Ordering::Less {
        slice_order_transitive(base, s[0].name, s[i].name);
    }
    between(base, s[i].name, s[j].name);
}

/// The first `n` entries are those in `base`, where `n` is their number.
pub proof fn region(s: Seq<Item>, base: Seq<u8>)
    requires
        increasing(s),
        s.len() > 0,
        begins_with(s[0].name, base),
    ensures
        0 < count(s, base) <= s.len(),
        forall|k: int| 0 <= k < s.len() ==> (begins_with((#[trigger] s[k]).name, base) <==> k < count(s, base)),
{
    let n = region_end(s, base, s.len() as int);
    assert forall|k: int| n <= k < s.len() implies !begins_with((#[trigger] s[k]).name, base) by {
        if begins_with(s[k].name, base) {
            together(s, base, n, k);
        }
    }
    assert forall|k: int| 0 <= k < n implies begins_with((#[trigger] s[k]).name, base) by {
        together(s, base, k, n - 1);
    }
    count_first(s, base, n);
}

/// One past the last entry in front of `end` that is in `base`.
proof fn region_end(s: Seq<Item>, base: Seq<u8>, end: int) -> (n: int)
    requires
        0 < end <= s.len(),
        begins_with(s[0].name, base),
    ensures
        0 < n <= end,
        begins_with(s[n - 1].name, base),
        forall|k: int| n <= k < end ==> !begins_with((#[trigger] s[k]).name, base),
    decreases end,
{
    if begins_with(s[end - 1].name, base) { end } else { region_end(s, base, end - 1) }
}

/// Both are in the same directory below `base`.
pub open spec fn share(a: Seq<u8>, b: Seq<u8>, base: Seq<u8>) -> bool {
    exists|p: int| base.len() <= p < a.len() && #[trigger] a[p] == 0x2f && begins_with(b, a.subrange(0, p + 1))
}

/// The first `i` entries were looked at: they are in `base`, and all of their directories are complete.
pub open spec fn passed(s: Seq<Item>, base: Seq<u8>, i: int) -> bool {
    &&& 0 <= i <= s.len()
    &&& forall|k: int| 0 <= k < i ==> begins_with((#[trigger] s[k]).name, base)
    &&& forall|k: int, j: int| 0 <= k < i <= j < s.len() ==> !share((#[trigger] s[k]).name, (#[trigger] s[j]).name, base)
}

pub proof fn one_file(s: Seq<Item>, base: Seq<u8>, i: int)
    requires
        passed(s, base, i),
        i < s.len(),
        begins_with(s[i].name, base),
        no_slash(s[i].name.subrange(base.len() as int, s[i].name.len() as int)),
    ensures
        passed(s, base, i + 1),
{
    let name = s[i].name;
    assert forall|k: int, j: int| 0 <= k < i + 1 <= j < s.len() implies !share((#[trigger] s[k]).name, (#[trigger] s[j]).name, base) by {
        if k == i && share(name, s[j].name, base) {
            let p = choose|p: int| base.len() <= p < name.len() && #[trigger] name[p] == 0x2f && begins_with(s[j].name, name.subrange(0, p + 1));
            assert(name.subrange(base.len() as int, name.len() as int)[p - base.len()] == 0x2f);
        }
    }
}

/// The entry `i` is in a directory that begins with it; `slash` is the end of its name.
pub proof fn one_directory(s: Seq<Item>, base: Seq<u8>, i: int, slash: int)
    requires
        can_update(s, base),
        passed(s, base, i),
        i < s.len(),
        begins_with(s[i].name, base),
        base.len() <= slash < s[i].name.len(),
        s[i].name[slash] == 0x2f,
        no_slash(s[i].name.subrange(base.len() as int, slash)),
    ensures
        ({
            let dir = s[i].name.subrange(0, slash + 1);
            let n = count(s, dir);
            &&& dir == directory(base, s[i].name.subrange(base.len() as int, slash))
            &&& can_update(s.skip(i), dir)
            &&& 0 < n <= s.len() - i
            &&& count(s.skip(i), dir) == n
            &&& passed(s, base, i + n)
            &&& forall|b: Seq<u8>| begins_with(b, dir) ==> #[trigger] count(s.skip(i), b) == count(s, b)
            &&& longest(s.skip(i)) - dir.len() < longest(s) - base.len()
            &&& longest(s.skip(i)) >= dir.len()
        }),
{
    let name = s[i].name;
    let dir = name.subrange(0, slash + 1);
    let t = s.skip(i);
    assert(dir =~= directory(base, name.subrange(base.len() as int, slash))) by {
        assert(name.subrange(0, base.len() as int) =~= base);
        assert forall|k: int| 0 <= k < base.len() implies dir[k] == base[k] by {
            assert(name.subrange(0, base.len() as int)[k] == name[k]);
        }
    }
    assert forall|k: int| 0 <= k < t.len() implies #[trigger] t[k] == s[k + i] by {}
    assert(begins_with(name, dir));
    assert(t[0] == s[i]);
    assert forall|b: Seq<u8>| begins_with(b, dir) implies #[trigger] count(t, b) == count(s, b) by {
        assert forall|k: int| 0 <= k < i implies !begins_with((#[trigger] s[k]).name, b) by {
            if begins_with(s[k].name, b) {
                longer_path(s[k].name, b, dir);
                let other = s[k].name;
                assert(other.subrange(0, slash + 1) =~= dir);
                assert(other[slash] == dir[slash]);
                assert(share(other, name, base));
            }
        }
        count_from(s, b, i);
    }
    assert(begins_with(dir, dir)) by {
        assert(dir.subrange(0, dir.len() as int) =~= dir);
    }
    assert(count(t, dir) == count(s, dir));
    region(t, dir);
    let n = count(s, dir);
    assert forall|k: int| 0 <= k < i + n implies begins_with((#[trigger] s[k]).name, base) by {
        if k >= i {
            assert(begins_with(t[k - i].name, dir));
            assert(dir.subrange(0, base.len() as int) =~= base);
            longer_path(s[k].name, dir, base);
        }
    }
    assert forall|k: int, j: int| 0 <= k < i + n <= j < s.len() implies !share((#[trigger] s[k]).name, (#[trigger] s[j]).name, base) by {
        let (a, b) = (s[k].name, s[j].name);
        if k >= i && share(a, b, base) {
            assert(begins_with(t[k - i].name, dir));
            assert(!begins_with(t[j - i].name, dir));
            let p = choose|p: int| base.len() <= p < a.len() && #[trigger] a[p] == 0x2f && begins_with(b, a.subrange(0, p + 1));
            if p < slash {
                assert(a.subrange(0, slash + 1)[p] == a[p]);
                assert(name.subrange(base.len() as int, slash)[p - base.len()] == 0x2f);
            }
            assert(a.subrange(0, p + 1).subrange(0, slash + 1) =~= a.subrange(0, slash + 1));
            longer_path(b, a.subrange(0, p + 1), dir);
        }
    }
    assert(increasing(t)) by {
        assert forall|k: int, j: int| 0 <= k < j < t.len() implies less(#[trigger] t[k], #[trigger] t[j]) by {
            assert(less(s[k + i], s[j + i]));
        }
    }
    assert(directories_are_sparse(t)) by {
        assert forall|k: int, j: int|
            0 <= k < t.len() && 0 <= j < t.len() && k != j && (#[trigger] t[k]).sparse_dir implies !begins_with((#[trigger] t[j]).name, t[k].name) by {
            assert(!begins_with(s[j + i].name, s[k + i].name));
        }
    }
    longest_is_longest(t, 0);
    longest_is_longest(s, i);
    longest_is_there(t);
    let far = choose|k: int| 0 <= k < t.len() && (#[trigger] t[k]).name.len() == longest(t) || longest(t) == 0;
    if longest(t) != 0 {
        assert(t[far] == s[far + i]);
        longest_is_longest(s, far + i);
    }
}

/// Nothing more is in `base`.
pub proof fn all_passed(s: Seq<Item>, base: Seq<u8>, i: int)
    requires
        can_update(s, base),
        passed(s, base, i),
        i < s.len() ==> s[i].name.len() <= base.len() || !begins_with(s[i].name, base),
        s.len() > 0 && s[0].sparse_dir ==> s[0].name != base,
    ensures
        count(s, base) == i,
{
    if base.len() == 0 {
        if i < s.len() {
            assert(s[i].name.subrange(0, 0) =~= base);
        }
        count_first(s, base, i);
    } else {
        region(s, base);
        if count(s, base) < i {
            assert(begins_with(s[count(s, base) as int].name, base));
        }
        if i < s.len() && begins_with(s[i].name, base) {
            assert(s[i].name.subrange(0, base.len() as int) =~= s[i].name);
            assert(s[i].name == base);
            if i > 0 {
                assert(s[i].sparse_dir);
                assert(begins_with(s[0].name, s[i].name));
            }
        }
    }
}

/// The whole of `base` is a sparse directory.
pub proof fn one_sparse_directory(s: Seq<Item>, base: Seq<u8>)
    requires
        can_update(s, base),
        s.len() > 0,
        s[0].sparse_dir,
        s[0].name == base,
    ensures
        count(s, base) == 1,
{
    assert(base.subrange(0, base.len() as int) =~= base);
    count_first(s, base, 1);
}

/// The index has no more entries in `base` than there are.
pub proof fn count_is_bounded(s: Seq<Item>, base: Seq<u8>)
    ensures
        count(s, base) <= s.len(),
    decreases s.len(),
{
    if s.len() > 0 {
        count_is_bounded(s.drop_last(), base);
    }
}

/// Those that are used have their number of entries.
pub open spec fn used_are_counted<O>(down: Seq<CacheTreeSub<O>>, base: Seq<u8>, s: Seq<Item>) -> bool {
    forall|i: int| 0 <= i < down.len() && (#[trigger] down[i]).used ==> down[i].count == count(s, directory(base, down[i].name@))
}

/// A subtree is there now, or was before.
pub proof fn sub_added<O>(old: CacheTree<O>, new: CacheTree<O>, base: Seq<u8>, s: Seq<Item>, pos: int)
    requires
        fits(old, base, s),
        used_are_counted(old.down@, base, s),
        new.entry_count == old.entry_count,
        names_increase(new.down@),
        0 <= pos < new.down@.len(),
        no_slash(new.down@[pos].name@),
        new.down@ == old.down@ || {
            &&& pos <= old.down@.len()
            &&& new.down@ == old.down@.insert(pos, new.down@[pos])
            &&& new.down@[pos].cache_tree.entry_count == -1
            &&& new.down@[pos].cache_tree.down@.len() == 0
            &&& !new.down@[pos].used
        },
    ensures
        fits(new, base, s),
        used_are_counted(new.down@, base, s),
{
    if new.down@ != old.down@ {
        assert forall|i: int| 0 <= i < new.down@.len() implies no_slash((#[trigger] new.down@[i]).name@) && fits(
            new.down@[i].cache_tree,
            directory(base, new.down@[i].name@),
            s,
        ) && (new.down@[i].used ==> new.down@[i].count == count(s, directory(base, new.down@[i].name@))) by {
            if i != pos {
                assert(new.down@[i] == old.down@[if i < pos { i } else { i - 1 }]);
            }
        }
    }
}

/// A mark of a subtree was changed.
pub proof fn sub_changed<O>(old: CacheTree<O>, new: CacheTree<O>, base: Seq<u8>, s: Seq<Item>, pos: int)
    requires
        fits(old, base, s),
        new.entry_count == old.entry_count,
        0 <= pos < old.down@.len(),
        new.down@.len() == old.down@.len(),
        forall|i: int| 0 <= i < old.down@.len() && i != pos ==> #[trigger] new.down@[i] == old.down@[i],
        new.down@[pos].name@ == old.down@[pos].name@,
        new.down@[pos].cache_tree == old.down@[pos].cache_tree,
    ensures
        fits(new, base, s),
{
    assert forall|i: int, j: int| 0 <= i < j < new.down@.len() implies sub_order((#[trigger] new.down@[i]).name@, (#[trigger] new.down@[j]).name@)
        == Ordering::Less by {
        assert(sub_order(old.down@[i].name@, old.down@[j].name@) == Ordering::Less);
    }
    assert forall|i: int| 0 <= i < new.down@.len() implies no_slash((#[trigger] new.down@[i]).name@) && fits(
        new.down@[i].cache_tree,
        directory(base, new.down@[i].name@),
        s,
    ) by {
        let _ = old.down@[i];
    }
}

/// One subtree was updated.
pub proof fn sub_updated<O>(old: CacheTree<O>, new: CacheTree<O>, base: Seq<u8>, s: Seq<Item>, pos: int)
    requires
        fits(old, base, s),
        used_are_counted(old.down@, base, s),
        new.entry_count == old.entry_count,
        0 <= pos < old.down@.len(),
        new.down@.len() == old.down@.len(),
        forall|i: int| 0 <= i < old.down@.len() && i != pos ==> #[trigger] new.down@[i] == old.down@[i],
        new.down@[pos].name@ == old.down@[pos].name@,
        fits(new.down@[pos].cache_tree, directory(base, old.down@[pos].name@), s),
    ensures
        fits(new, base, s),
        !new.down@[pos].used || new.down@[pos].count == count(s, directory(base, old.down@[pos].name@)) ==> used_are_counted(new.down@, base, s),
{
    assert(names_increase(new.down@)) by {
        assert forall|i: int, j: int| 0 <= i < j < new.down@.len() implies sub_order(
            (#[trigger] new.down@[i]).name@,
            (#[trigger] new.down@[j]).name@,
        ) == Ordering::Less by {
            assert(sub_order(old.down@[i].name@, old.down@[j].name@) == Ordering::Less);
        }
    }
    assert forall|i: int| 0 <= i < new.down@.len() implies no_slash((#[trigger] new.down@[i]).name@) && fits(
        new.down@[i].cache_tree,
        directory(base, new.down@[i].name@),
        s,
    ) by {
        let _ = old.down@[i];
    }
}

/// Some of the subtrees are left.
pub proof fn subs_left<O>(old: CacheTree<O>, new: CacheTree<O>, base: Seq<u8>, s: Seq<Item>)
    requires
        fits(old, base, s),
        used_are_counted(old.down@, base, s),
        new.entry_count == old.entry_count,
        names_increase(new.down@),
        forall|i: int| 0 <= i < new.down@.len() ==> (#[trigger] new.down@[i]).used && old.down@.contains(new.down@[i]),
    ensures
        fits(new, base, s),
        used_are_counted(new.down@, base, s),
{
    assert forall|i: int| 0 <= i < new.down@.len() implies no_slash((#[trigger] new.down@[i]).name@) && fits(
        new.down@[i].cache_tree,
        directory(base, new.down@[i].name@),
        s,
    ) && new.down@[i].count == count(s, directory(base, new.down@[i].name@)) by {
        let j = old.down@.index_of(new.down@[i]);
        assert(old.down@[j] == new.down@[i]);
    }
}

// Which changes are at a path

proof fn count_is_of_a_set(s: Seq<Item>, base: Seq<u8>)
    requires
        increasing(s),
    ensures
        count(s, base) == s.to_set().filter(|e: Item| begins_with(e.name, base)).len(),
    decreases s.len(),
{
    let inside = |e: Item| begins_with(e.name, base);
    if s.len() == 0 {
        assert(s.to_set().filter(inside) =~= Set::empty());
    } else {
        let t = s.drop_last();
        let last = s.last();
        assert forall|i: int, j: int| 0 <= i < j < t.len() implies less(#[trigger] t[i], #[trigger] t[j]) by {
            assert(less(s[i], s[j]));
        }
        count_is_of_a_set(t, base);
        assert(!t.contains(last)) by {
            if t.contains(last) {
                let i = t.index_of(last);
                assert(less(s[i], s[s.len() - 1]));
                index_order_equal(last.name, last.stage, last.name, last.stage);
            }
        }
        assert forall|e: Item| s.contains(e) <==> t.contains(e) || e == last by {
            if s.contains(e) {
                let i = s.index_of(e);
                if i < t.len() {
                    assert(t[i] == e);
                }
            }
            if t.contains(e) {
                assert(s[t.index_of(e)] == e);
            }
            assert(s[s.len() - 1] == last);
        }
        if inside(last) {
            assert(s.to_set().filter(inside) =~= t.to_set().filter(inside).insert(last));
        } else {
            assert(s.to_set().filter(inside) =~= t.to_set().filter(inside));
        }
    }
}

/// The same entries in `base`.
proof fn same_count(s: Seq<Item>, t: Seq<Item>, base: Seq<u8>)
    requires
        increasing(s),
        increasing(t),
        forall|e: Item| begins_with(e.name, base) ==> (#[trigger] s.contains(e) <==> t.contains(e)),
    ensures
        count(s, base) == count(t, base),
{
    count_is_of_a_set(s, base);
    count_is_of_a_set(t, base);
    let inside = |e: Item| begins_with(e.name, base);
    assert(s.to_set().filter(inside) =~= t.to_set().filter(inside));
}

/// Both `a` and `b` begin `name`.
proof fn both_begin(name: Seq<u8>, a: Seq<u8>, b: Seq<u8>)
    requires
        begins_with(name, a),
        begins_with(name, b),
    ensures
        related(a, b),
{
    if a.len() <= b.len() {
        assert(b.subrange(0, a.len() as int) =~= name.subrange(0, a.len() as int)) by {
            assert(name.subrange(0, b.len() as int).subrange(0, a.len() as int) =~= name.subrange(0, a.len() as int));
        }
    } else {
        assert(a.subrange(0, b.len() as int) =~= name.subrange(0, b.len() as int)) by {
            assert(name.subrange(0, a.len() as int).subrange(0, b.len() as int) =~= name.subrange(0, b.len() as int));
        }
    }
}

proof fn below_begins(path: Seq<u8>, dir: Seq<u8>)
    requires
        below(path, dir),
    ensures
        begins_with(path, dir.push(0x2f)),
{
    assert forall|i: int| 0 <= i < dir.len() implies path[i] == dir[i] by {
        assert(path.subrange(0, dir.len() as int)[i] == dir[i]);
    }
    assert(path.subrange(0, dir.len() as int + 1) =~= dir.push(0x2f));
}

/// Neither the entry `ce` nor one that gives way to it is in an unrelated directory.
proof fn stays_in(e: Item, ce: Item, option: u32, dir: Seq<u8>)
    requires
        begins_with(e.name, dir),
        !related(dir, ce.name.push(0x2f)),
    ensures
        e != ce,
        !gives_way(e, ce, option),
{
    let path = ce.name.push(0x2f);
    if e.name == ce.name {
        assert(path.subrange(0, dir.len() as int) =~= ce.name.subrange(0, dir.len() as int));
    }
    if below(e.name, ce.name) {
        below_begins(e.name, ce.name);
        both_begin(e.name, dir, path);
    }
    if below(ce.name, e.name) {
        assert(ce.name.subrange(0, e.name.len() as int).subrange(0, dir.len() as int) =~= path.subrange(0, dir.len() as int));
    }
}

/// What `add_entry()` does is a change at the path of the entry.
pub proof fn adding_is_at_the_path(s: Seq<Item>, t: Seq<Item>, ce: Item, option: u32, ret: bool)
    requires
        increasing(s),
        added(s, t, ce, option, ret),
    ensures
        changed_at(s, t, ce.name),
{
    reveal(added);
    assert forall|b: Seq<u8>| !related(b, ce.name.push(0x2f)) implies #[trigger] count(s, b) == count(t, b) by {
        assert forall|e: Item| begins_with(e.name, b) implies (#[trigger] s.contains(e) <==> t.contains(e)) by {
            stays_in(e, ce, option, b);
            if s.contains(e) {
                assert(s[s.index_of(e)] == e);
            }
            if t.contains(e) {
                assert(t[t.index_of(e)] == e);
            }
        }
        same_count(s, t, b);
    }
}

/// So is removing an entry.
pub proof fn removing_is_at_the_path(s: Seq<Item>, pos: int)
    requires
        increasing(s),
        0 <= pos < s.len(),
    ensures
        changed_at(s, s.remove(pos), s[pos].name),
{
    let (t, ce) = (s.remove(pos), s[pos]);
    removed_one(s, pos);
    assert forall|b: Seq<u8>| !related(b, ce.name.push(0x2f)) implies #[trigger] count(s, b) == count(t, b) by {
        assert forall|e: Item| begins_with(e.name, b) implies (#[trigger] s.contains(e) <==> t.contains(e)) by {
            stays_in(e, ce, 0, b);
            if s.contains(e) {
                assert(s[s.index_of(e)] == e);
            }
            if t.contains(e) {
                assert(t[t.index_of(e)] == e);
            }
        }
        same_count(s, t, b);
    }
}

} // verus!
