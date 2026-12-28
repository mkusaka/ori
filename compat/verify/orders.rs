//! O01, O02, O05 to O07, O10 and O11 of docs/verification.md, for Verus; run by run.py. The
//! functions are those of gitcore, compiled from their source files.

#![feature(proc_macro_hygiene)]

use std::cmp::Ordering;
use vstd::prelude::*;

#[path = "../../crates/gitcore/src/cache_tree/level.rs"]
mod cache_tree_level;
#[path = "../../crates/gitcore/src/object/mode.rs"]
mod object;
#[path = "../../crates/gitcore/src/read_cache/order.rs"]
mod read_cache_order;
#[path = "../../crates/gitcore/src/reftable/key.rs"]
mod reftable_key;
#[path = "../../crates/gitcore/src/tree/order.rs"]
mod tree_order;
mod slices;

pub use slices::*;

verus! {

pub open spec fn index_order(name1: Seq<u8>, stage1: u32, name2: Seq<u8>, stage2: u32) -> Ordering {
    if slice_order(name1, name2) == Ordering::Equal {
        number_order(stage1 as int, stage2 as int)
    } else {
        slice_order(name1, name2)
    }
}

/// Equal only for the same name and stage.
pub broadcast proof fn index_order_equal(n1: Seq<u8>, s1: u32, n2: Seq<u8>, s2: u32)
    ensures
        #[trigger] index_order(n1, s1, n2, s2) == Ordering::Equal <==> n1 == n2 && s1 == s2,
{
    slice_order_equal(n1, n2);
}

/// Of two different entries exactly one is less than the other.
pub broadcast proof fn index_order_reversed(n1: Seq<u8>, s1: u32, n2: Seq<u8>, s2: u32)
    ensures
        #[trigger] index_order(n1, s1, n2, s2) == Ordering::Less <==> index_order(n2, s2, n1, s1) == Ordering::Greater,
{
    slice_order_reversed(n1, n2);
    slice_order_equal(n1, n2);
    slice_order_equal(n2, n1);
}

pub broadcast proof fn index_order_transitive(n1: Seq<u8>, s1: u32, n2: Seq<u8>, s2: u32, n3: Seq<u8>, s3: u32)
    requires
        #[trigger] index_order(n1, s1, n2, s2) == Ordering::Less,
        #[trigger] index_order(n2, s2, n3, s3) == Ordering::Less,
    ensures
        index_order(n1, s1, n3, s3) == Ordering::Less,
{
    slice_order_equal(n1, n2);
    slice_order_equal(n2, n3);
    slice_order_equal(n1, n3);
    if n1 != n2 && n2 != n3 {
        slice_order_transitive(n1, n2, n3);
    }
}

pub broadcast group index_order_laws {
    index_order_equal,
    index_order_reversed,
    index_order_transitive,
}

// O02

/// `entry` returns the same for the same position, and increasing entries.
#[verifier::prophetic]
pub open spec fn sorted<'a, F: Fn(usize) -> (&'a [u8], u32)>(nr: usize, entry: F) -> bool {
    &&& forall|i: usize| i < nr ==> #[trigger] entry.requires((i,))
    &&& forall|i: usize, j: usize, a: (&'a [u8], u32), b: (&'a [u8], u32)|
        i < j < nr && #[trigger] entry.ensures((i,), a) && #[trigger] entry.ensures((j,), b)
            ==> index_order(a.0@, a.1, b.0@, b.1) == Ordering::Less
    &&& forall|i: usize, a: (&'a [u8], u32), b: (&'a [u8], u32)|
        i < nr && #[trigger] entry.ensures((i,), a) && #[trigger] entry.ensures((i,), b) ==> a.0@ == b.0@ && a.1 == b.1
}

/// The entries in front of `end` are less than the one asked for.
#[verifier::prophetic]
pub open spec fn before<'a, F: Fn(usize) -> (&'a [u8], u32)>(entry: F, end: int, name: Seq<u8>, stage: u32) -> bool {
    forall|i: usize, e: (&'a [u8], u32)|
        i < end && #[trigger] entry.ensures((i,), e) ==> index_order(e.0@, e.1, name, stage) == Ordering::Less
}

/// The entries from `start` on are greater than the one asked for.
#[verifier::prophetic]
pub open spec fn after_or_at<'a, F: Fn(usize) -> (&'a [u8], u32)>(entry: F, start: int, nr: int, name: Seq<u8>, stage: u32) -> bool {
    forall|i: usize, e: (&'a [u8], u32)|
        start <= i < nr && #[trigger] entry.ensures((i,), e) ==> index_order(name, stage, e.0@, e.1) == Ordering::Less
}

// O05 and O06

pub open spec fn is_dir(mode: u32) -> bool {
    mode & 0o170000 == 0o040000
}

pub open spec fn valid_name(name: Seq<u8>) -> bool {
    forall|i: int| 0 <= i < name.len() ==> #[trigger] name[i] != 0 && name[i] != 0x2f
}

pub open spec fn spec_next_byte(name: Seq<u8>, len: int, mode: u32) -> u8 {
    if len < name.len() { name[len] } else if is_dir(mode) { 0x2f } else { 0 }
}

/// The name by which an entry of a tree is sorted.
pub open spec fn tree_key(name: Seq<u8>, mode: u32) -> Seq<u8> {
    if is_dir(mode) { name.push(0x2f) } else { name }
}

pub open spec fn tree_order(name1: Seq<u8>, mode1: u32, name2: Seq<u8>, mode2: u32) -> Ordering {
    slice_order(tree_key(name1, mode1), tree_key(name2, mode2))
}

/// What the functions compute: the common part of the names, and then one byte.
pub broadcast proof fn tree_order_by_bytes(name1: Seq<u8>, mode1: u32, name2: Seq<u8>, mode2: u32)
    requires
        valid_name(name1),
        valid_name(name2),
    ensures
        ({
            let len = if name1.len() < name2.len() { name1.len() } else { name2.len() } as int;
            let common = slice_order(name1.subrange(0, len), name2.subrange(0, len));
            #[trigger] tree_order(name1, mode1, name2, mode2) == if common != Ordering::Equal {
                common
            } else {
                number_order(spec_next_byte(name1, len, mode1) as int, spec_next_byte(name2, len, mode2) as int)
            }
        }),
    decreases name1.len(),
{
    let len = if name1.len() < name2.len() { name1.len() } else { name2.len() } as int;
    let (key1, key2) = (tree_key(name1, mode1), tree_key(name2, mode2));
    reveal_with_fuel(slice_order, 2);
    if len > 0 {
        let (rest1, rest2) = (name1.drop_first(), name2.drop_first());
        assert(key1[0] == name1[0] && key2[0] == name2[0]);
        assert(name1.subrange(0, len)[0] == name1[0] && name2.subrange(0, len)[0] == name2[0]);
        if name1[0] == name2[0] {
            assert forall|i: int| 0 <= i < rest1.len() implies #[trigger] rest1[i] != 0 && rest1[i] != 0x2f by {
                assert(rest1[i] == name1[i + 1]);
            }
            assert forall|i: int| 0 <= i < rest2.len() implies #[trigger] rest2[i] != 0 && rest2[i] != 0x2f by {
                assert(rest2[i] == name2[i + 1]);
            }
            tree_order_by_bytes(rest1, mode1, rest2, mode2);
            assert(key1.drop_first() =~= tree_key(rest1, mode1));
            assert(key2.drop_first() =~= tree_key(rest2, mode2));
            assert(name1.subrange(0, len).drop_first() =~= rest1.subrange(0, len - 1));
            assert(name2.subrange(0, len).drop_first() =~= rest2.subrange(0, len - 1));
        }
    } else if key1.len() > 0 && key2.len() > 0 && key1[0] == key2[0] {
        assert(key1.drop_first() =~= Seq::empty());
        assert(key2.drop_first() =~= Seq::empty());
    }
}

pub broadcast proof fn whole_name(name: Seq<u8>, len: int)
    requires
        len == name.len(),
    ensures
        #[trigger] name.subrange(0, len) == name,
{
    assert(name.subrange(0, len) =~= name);
}

pub broadcast group tree_order_laws {
    slice_order_equal,
    tree_order_by_bytes,
    whole_name,
}

/// Equal only for the same name, and if both or none are directories.
proof fn tree_order_equal(name1: Seq<u8>, mode1: u32, name2: Seq<u8>, mode2: u32)
    requires
        valid_name(name1),
        valid_name(name2),
    ensures
        tree_order(name1, mode1, name2, mode2) == Ordering::Equal <==> name1 == name2 && is_dir(mode1) == is_dir(mode2),
{
    let (key1, key2) = (tree_key(name1, mode1), tree_key(name2, mode2));
    slice_order_equal(key1, key2);
    if key1 == key2 {
        if is_dir(mode1) != is_dir(mode2) {
            assert(key1.last() == key2.last());
        } else if is_dir(mode1) {
            assert(name1 =~= key1.drop_last());
            assert(name2 =~= key2.drop_last());
        }
    }
}

proof fn tree_order_reversed(name1: Seq<u8>, mode1: u32, name2: Seq<u8>, mode2: u32)
    ensures
        tree_order(name1, mode1, name2, mode2) == Ordering::Less
            <==> tree_order(name2, mode2, name1, mode1) == Ordering::Greater,
{
    slice_order_reversed(tree_key(name1, mode1), tree_key(name2, mode2));
}

proof fn tree_order_transitive(n1: Seq<u8>, m1: u32, n2: Seq<u8>, m2: u32, n3: Seq<u8>, m3: u32)
    requires
        tree_order(n1, m1, n2, m2) == Ordering::Less,
        tree_order(n2, m2, n3, m3) == Ordering::Less,
    ensures
        tree_order(n1, m1, n3, m3) == Ordering::Less,
{
    slice_order_transitive(tree_key(n1, m1), tree_key(n2, m2), tree_key(n3, m3));
}

// O07, for the trees that are written from the index

/// A path is the name of an entry of the tree, and what is behind its slash if the entry is a directory.
pub open spec fn is_split(path: Seq<u8>, name: Seq<u8>, dir: bool, rest: Seq<u8>) -> bool {
    &&& forall|i: int| 0 <= i < name.len() ==> #[trigger] name[i] != 0x2f
    &&& path =~= if dir { name.push(0x2f) + rest } else { name }
}

/// What the beginnings of two paths have to do with their order.
proof fn order_of_beginnings(a: Seq<u8>, rest1: Seq<u8>, b: Seq<u8>, rest2: Seq<u8>)
    requires
        slice_order(a + rest1, b + rest2) == Ordering::Less,
    ensures
        ({
            ||| slice_order(a, b) == Ordering::Less
            ||| b.len() <= a.len() && b =~= a.subrange(0, b.len() as int)
        }),
    decreases a.len(),
{
    if a.len() > 0 && b.len() > 0 {
        let (path1, path2) = (a + rest1, b + rest2);
        assert(path1[0] == a[0] && path2[0] == b[0]);
        if a[0] == b[0] {
            assert(path1.drop_first() =~= a.drop_first() + rest1);
            assert(path2.drop_first() =~= b.drop_first() + rest2);
            order_of_beginnings(a.drop_first(), rest1, b.drop_first(), rest2);
            if slice_order(a, b) != Ordering::Less {
                let (tail1, tail2) = (a.drop_first(), b.drop_first());
                assert forall|i: int| 0 <= i < b.len() implies b[i] == a[i] by {
                    if i > 0 {
                        assert(tail2[i - 1] == tail1.subrange(0, tail2.len() as int)[i - 1]);
                    }
                }
            }
        }
    }
}

proof fn longer_is_not_less(a: Seq<u8>, b: Seq<u8>)
    requires
        b.len() <= a.len(),
        b =~= a.subrange(0, b.len() as int),
    ensures
        slice_order(a, b) != Ordering::Less,
    decreases a.len(),
{
    if b.len() > 0 {
        assert(b[0] == a.subrange(0, b.len() as int)[0]);
        assert(b.drop_first() =~= a.drop_first().subrange(0, b.len() - 1));
        longer_is_not_less(a.drop_first(), b.drop_first());
    }
}

/// Of two paths in the order of the index, which stand for two entries of a tree, the entry of the first one comes first there.
proof fn entries_of_a_level_are_sorted(
    path1: Seq<u8>, name1: Seq<u8>, mode1: u32, rest1: Seq<u8>,
    path2: Seq<u8>, name2: Seq<u8>, mode2: u32, rest2: Seq<u8>,
)
    requires
        is_split(path1, name1, is_dir(mode1), rest1),
        is_split(path2, name2, is_dir(mode2), rest2),
        slice_order(path1, path2) == Ordering::Less,
        // They are not below the same directory.
        !(name1 == name2 && is_dir(mode1) && is_dir(mode2)),
    ensures
        tree_order(name1, mode1, name2, mode2) == Ordering::Less,
{
    let (key1, key2) = (tree_key(name1, mode1), tree_key(name2, mode2));
    let tail1 = if is_dir(mode1) { rest1 } else { Seq::empty() };
    let tail2 = if is_dir(mode2) { rest2 } else { Seq::empty() };
    assert(path1 =~= key1 + tail1);
    assert(path2 =~= key2 + tail2);
    order_of_beginnings(key1, tail1, key2, tail2);
    if slice_order(key1, key2) != Ordering::Less {
        assert forall|i: int| 0 <= i < key2.len() implies key2[i] == key1[i] by {
            assert(key2[i] == key1.subrange(0, key2.len() as int)[i]);
        }
        if is_dir(mode2) {
            // The only slash of the first key is its last byte.
            let last = name2.len() as int;
            assert(key2[last] == 0x2f && key1[last] == 0x2f);
            assert(is_dir(mode1) && last == name1.len()) by {
                if last < name1.len() {
                    assert(key1[last] == name1[last]);
                }
            }
            assert forall|i: int| 0 <= i < name1.len() implies name1[i] == name2[i] by {
                assert(key1[i] == name1[i] && key2[i] == name2[i]);
            }
            assert(name1 =~= name2);
        } else {
            assert(path2 =~= path1.subrange(0, path2.len() as int));
            longer_is_not_less(path1, path2);
        }
        assert(false);
    }
}

// O10

/// The byte of a number at a position, the highest one first.
pub open spec fn byte_of(n: u64, i: int) -> u8 {
    (n >> ((56 - 8 * i) as u64)) as u8
}

// Trusted (T2): the standard library does what it documents.
pub assume_specification[ u64::to_be_bytes ](n: u64) -> (ret: [u8; 8])
    ensures
        ret@ == Seq::new(8, |i: int| byte_of(n, i)),
;

pub open spec fn without_nul(name: Seq<u8>) -> bool {
    forall|i: int| 0 <= i < name.len() ==> #[trigger] name[i] != 0
}

/// The key of a log record: the name, a NUL, and the complement of the update index.
pub open spec fn log_key(name: Seq<u8>, update_index: u64) -> Seq<u8> {
    name.push(0) + Seq::new(8, |i: int| byte_of(!update_index, i))
}

/// By name, then the highest update index first.
pub open spec fn log_order(name1: Seq<u8>, update_index1: u64, name2: Seq<u8>, update_index2: u64) -> Ordering {
    if slice_order(name1, name2) == Ordering::Equal {
        number_order(update_index2 as int, update_index1 as int)
    } else {
        slice_order(name1, name2)
    }
}

proof fn bytes_have_the_order_of_numbers(a: u64, b: u64)
    ensures
        slice_order(Seq::new(8, |i: int| byte_of(a, i)), Seq::new(8, |i: int| byte_of(b, i))) == number_order(a as int, b as int),
{
    bytes_from(a, b, 0);
    let (x, y) = (Seq::new(8, |i: int| byte_of(a, i)), Seq::new(8, |i: int| byte_of(b, i)));
    assert(x.subrange(0, 8) =~= x);
    assert(y.subrange(0, 8) =~= y);
    assert(a & (0xffff_ffff_ffff_ffffu64 >> 0u64) == a) by (bit_vector);
    assert(b & (0xffff_ffff_ffff_ffffu64 >> 0u64) == b) by (bit_vector);
}

/// What is left of a number without its first `i` bytes.
spec fn low_part(n: u64, i: int) -> u64 {
    if i >= 8 { 0 } else { n & (0xffff_ffff_ffff_ffffu64 >> ((8 * i) as u64)) }
}

proof fn bytes_from(a: u64, b: u64, i: int)
    requires
        0 <= i <= 8,
    ensures
        slice_order(
            Seq::new(8, |i: int| byte_of(a, i)).subrange(i, 8),
            Seq::new(8, |i: int| byte_of(b, i)).subrange(i, 8),
        ) == number_order(low_part(a, i) as int, low_part(b, i) as int),
    decreases 8 - i,
{
    let (x, y) = (Seq::new(8, |i: int| byte_of(a, i)), Seq::new(8, |i: int| byte_of(b, i)));
    if i < 8 {
        bytes_from(a, b, i + 1);
        assert(x.subrange(i, 8).drop_first() =~= x.subrange(i + 1, 8));
        assert(y.subrange(i, 8).drop_first() =~= y.subrange(i + 1, 8));
        assert(x.subrange(i, 8)[0] == byte_of(a, i) && y.subrange(i, 8)[0] == byte_of(b, i));
        one_byte(a, b, i);
    }
}

proof fn one_byte(a: u64, b: u64, i: int)
    requires
        0 <= i < 8,
    ensures
        number_order(low_part(a, i) as int, low_part(b, i) as int) == if byte_of(a, i) != byte_of(b, i) {
            number_order(byte_of(a, i) as int, byte_of(b, i) as int)
        } else {
            number_order(low_part(a, i + 1) as int, low_part(b, i + 1) as int)
        },
{
    let s = (8 * i) as u64;
    let t = (56 - 8 * i) as u64;
    let all = 0xffff_ffff_ffff_ffffu64;
    let (p, q) = (a & (all >> s), b & (all >> s));
    let (x, y) = ((a >> t) as u8, (b >> t) as u8);
    if i == 7 {
        assert(s == 56 && t == 0 && all == 0xffff_ffff_ffff_ffffu64 && p == a & (all >> s) && q == b & (all >> s) && x == (a >> t) as u8
            && y == (b >> t) as u8 ==> (p < q <==> x < y) && (p == q <==> x == y)) by (bit_vector);
    } else {
        let u = (8 * (i + 1)) as u64;
        let (v, w) = (a & (all >> u), b & (all >> u));
        assert(s <= 48 && s % 8 == 0 && t == 56 - s && u == s + 8 && all == 0xffff_ffff_ffff_ffffu64 && p == a & (all >> s) && q == b & (all >> s)
            && x == (a >> t) as u8 && y == (b >> t) as u8 && v == a & (all >> u) && w == b & (all >> u)
            ==> (p < q <==> x < y || x == y && v < w) && (p == q <==> x == y && v == w)) by (bit_vector);
    }
}

pub broadcast proof fn log_order_is_by_key(name1: Seq<u8>, update_index1: u64, name2: Seq<u8>, update_index2: u64)
    requires
        without_nul(name1),
        without_nul(name2),
    ensures
        #[trigger] slice_order(log_key(name1, update_index1), log_key(name2, update_index2)) == log_order(
            name1,
            update_index1,
            name2,
            update_index2,
        ),
    decreases name1.len(),
{
    let (key1, key2) = (log_key(name1, update_index1), log_key(name2, update_index2));
    let (rest1, rest2) = (name1.drop_first(), name2.drop_first());
    if name1.len() > 0 && name2.len() > 0 {
        assert(key1[0] == name1[0] && key2[0] == name2[0]);
        if name1[0] == name2[0] {
            assert forall|i: int| 0 <= i < rest1.len() implies #[trigger] rest1[i] != 0 by {
                assert(rest1[i] == name1[i + 1]);
            }
            assert forall|i: int| 0 <= i < rest2.len() implies #[trigger] rest2[i] != 0 by {
                assert(rest2[i] == name2[i + 1]);
            }
            log_order_is_by_key(rest1, update_index1, rest2, update_index2);
            assert(key1.drop_first() =~= log_key(rest1, update_index1));
            assert(key2.drop_first() =~= log_key(rest2, update_index2));
        }
    } else if name1.len() == 0 && name2.len() == 0 {
        assert(key1[0] == 0 && key2[0] == 0);
        assert(key1.drop_first() =~= Seq::new(8, |i: int| byte_of(!update_index1, i)));
        assert(key2.drop_first() =~= Seq::new(8, |i: int| byte_of(!update_index2, i)));
        bytes_have_the_order_of_numbers(!update_index1, !update_index2);
        assert(!update_index1 < !update_index2 <==> update_index2 < update_index1) by (bit_vector);
        assert(!update_index1 == !update_index2 <==> update_index2 == update_index1) by (bit_vector);
    } else if name1.len() == 0 {
        assert(key1[0] == 0 && key2[0] == name2[0]);
    } else {
        assert(key2[0] == 0 && key1[0] == name1[0]);
    }
}

} // verus!
