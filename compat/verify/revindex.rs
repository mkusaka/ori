//! I07 of docs/verification.md, for Verus; run by run.py. The functions are those of gitcore, compiled from their source file.

#![feature(proc_macro_hygiene)]

use vstd::prelude::*;

#[path = "../../crates/gitcore/src/pack_revindex/sort.rs"]
mod sort;
use sort::RevindexEntry;

verus! {

// Trusted (T2): the standard library does what it documents.
pub assume_specification<T: Clone>[ <[T]>::fill ](s: &mut [T], value: T)
    ensures
        final(s).len() == old(s).len(),
        forall|i: int| 0 <= i < old(s).len() ==> cloned(value, #[trigger] final(s)[i]),
;

pub open spec fn bucket_of(e: RevindexEntry, bits: int) -> int {
    ((e.offset >> (bits as u32)) as usize & 0xffff) as int
}

/// How many of the first `n` entries have a digit below `b`.
pub open spec fn less(s: Seq<RevindexEntry>, bits: int, b: int, n: int) -> int
    decreases n,
{
    if n <= 0 { 0 } else { less(s, bits, b, n - 1) + if bucket_of(s[n - 1], bits) < b { 1int } else { 0 } }
}

/// How many of the first `n` entries have the digit `b`.
pub open spec fn equal(s: Seq<RevindexEntry>, bits: int, b: int, n: int) -> int
    decreases n,
{
    if n <= 0 { 0 } else { equal(s, bits, b, n - 1) + if bucket_of(s[n - 1], bits) == b { 1int } else { 0 } }
}

/// One past the place of the last one of the first `n` entries that has the digit `b`.
pub open spec fn counted(s: Seq<RevindexEntry>, bits: int, b: int, n: int) -> int {
    less(s, bits, b, s.len() as int) + equal(s, bits, b, n)
}

/// Where an entry goes to.
pub open spec fn place(s: Seq<RevindexEntry>, bits: int, i: int) -> int {
    counted(s, bits, bucket_of(s[i], bits), i)
}

/// The entries from `from` on are where they belong.
pub open spec fn placed(s: Seq<RevindexEntry>, t: Seq<RevindexEntry>, bits: int, from: int) -> bool {
    forall|i: int| from <= i < s.len() ==> t[#[trigger] place(s, bits, i)] == s[i]
}

pub open spec fn stable(s: Seq<RevindexEntry>, t: Seq<RevindexEntry>, bits: int) -> bool {
    s.len() == t.len() && placed(s, t, bits, 0)
}

/// Each number below `n` goes to another one of them.
pub open spec fn one_to_one(to: spec_fn(int) -> int, n: int) -> bool {
    &&& forall|i: int| 0 <= i < n ==> 0 <= #[trigger] to(i) < n
    &&& forall|i: int, j: int| 0 <= i < j < n ==> #[trigger] to(i) != #[trigger] to(j)
}

pub open spec fn moved(s: Seq<RevindexEntry>, t: Seq<RevindexEntry>, to: spec_fn(int) -> int) -> bool {
    one_to_one(to, s.len() as int) && forall|i: int| 0 <= i < s.len() ==> t[#[trigger] to(i)] == s[i]
}

/// `t` has the entries of `s` in some order.
pub open spec fn permutation(s: Seq<RevindexEntry>, t: Seq<RevindexEntry>) -> bool {
    s.len() == t.len() && exists|to: spec_fn(int) -> int| moved(s, t, to)
}

pub open spec fn offsets_up_to(s: Seq<RevindexEntry>, max: int) -> bool {
    forall|i: int| 0 <= i < s.len() ==> 0 <= (#[trigger] s[i]).offset <= max
}

/// The digits of an offset that have been sorted by.
pub open spec fn low_part(offset: i64, bits: int) -> u64 {
    if bits >= 64 { offset as u64 } else { offset as u64 & sub(1u64 << (bits as u64), 1) }
}

pub open spec fn sorted_by(s: Seq<RevindexEntry>, bits: int) -> bool {
    forall|i: int, j: int| 0 <= i < j < s.len() ==> low_part((#[trigger] s[i]).offset, bits) <= low_part((#[trigger] s[j]).offset, bits)
}

pub open spec fn all_sorted(s: Seq<RevindexEntry>) -> bool {
    forall|i: int, j: int| 0 <= i < j < s.len() ==> (#[trigger] s[i]).offset <= (#[trigger] s[j]).offset
}

proof fn next_bucket(s: Seq<RevindexEntry>, bits: int, b: int, n: int)
    ensures
        less(s, bits, b + 1, n) == less(s, bits, b, n) + equal(s, bits, b, n),
        0 <= equal(s, bits, b, n),
        0 <= less(s, bits, b, n),
        n >= 0 ==> less(s, bits, b, n) + equal(s, bits, b, n) <= n,
    decreases n,
{
    if n > 0 {
        next_bucket(s, bits, b, n - 1);
    }
}

pub broadcast proof fn counts(s: Seq<RevindexEntry>, bits: int, b: int, n: int)
    requires
        0 <= n,
    ensures
        #![trigger equal(s, bits, b, n)]
        less(s, bits, b + 1, n) == less(s, bits, b, n) + equal(s, bits, b, n),
        0 <= equal(s, bits, b, n) <= n,
        0 <= less(s, bits, b, n),
        less(s, bits, b, n) + equal(s, bits, b, n) <= n,
{
    next_bucket(s, bits, b, n);
}

pub broadcast proof fn less_is_not_negative(s: Seq<RevindexEntry>, bits: int, b: int, n: int)
    ensures
        0 <= #[trigger] less(s, bits, b, n),
{
    next_bucket(s, bits, b, n);
}

pub broadcast proof fn digit_is_a_bucket(x: usize)
    ensures
        #[trigger] (x & 0xffff) < 0x1_0000,
{
    assert(x & 0xffff < 0x1_0000) by (bit_vector);
}

pub broadcast proof fn first_bucket(s: Seq<RevindexEntry>, bits: int, n: int)
    ensures
        #[trigger] less(s, bits, 0, n) == 0,
    decreases n,
{
    if n > 0 {
        first_bucket(s, bits, n - 1);
        assert(bucket_of(s[n - 1], bits) >= 0);
    }
}

proof fn more_are_equal(s: Seq<RevindexEntry>, bits: int, b: int, m: int, n: int)
    requires
        0 <= m <= n,
    ensures
        equal(s, bits, b, m) <= equal(s, bits, b, n),
    decreases n - m,
{
    if m < n {
        more_are_equal(s, bits, b, m, n - 1);
    }
}

proof fn more_are_less(s: Seq<RevindexEntry>, bits: int, a: int, b: int, n: int)
    requires
        a <= b,
    ensures
        less(s, bits, a, n) <= less(s, bits, b, n),
    decreases n,
{
    if n > 0 {
        more_are_less(s, bits, a, b, n - 1);
    }
}

/// The order of the places: by digit, and then as before.
proof fn places_in_order(s: Seq<RevindexEntry>, bits: int, i: int, j: int)
    requires
        0 <= i < s.len(),
        0 <= j < s.len(),
        bucket_of(s[i], bits) < bucket_of(s[j], bits) || bucket_of(s[i], bits) == bucket_of(s[j], bits) && i < j,
    ensures
        0 <= place(s, bits, i) < place(s, bits, j) < s.len(),
{
    let (b, c, n) = (bucket_of(s[i], bits), bucket_of(s[j], bits), s.len() as int);
    more_are_equal(s, bits, b, i + 1, n);
    more_are_equal(s, bits, c, j + 1, n);
    next_bucket(s, bits, b, n);
    next_bucket(s, bits, c, n);
    next_bucket(s, bits, b, i);
    next_bucket(s, bits, c, j);
    if b < c {
        more_are_less(s, bits, b + 1, c, n);
    } else {
        more_are_equal(s, bits, b, i + 1, j);
    }
}

pub broadcast proof fn place_is_free(s: Seq<RevindexEntry>, bits: int, i: int, j: int)
    requires
        0 <= i < s.len(),
        0 <= j < s.len(),
        i != j,
    ensures
        #![trigger place(s, bits, i), place(s, bits, j)]
        place(s, bits, i) != place(s, bits, j),
{
    if bucket_of(s[i], bits) < bucket_of(s[j], bits) || bucket_of(s[i], bits) == bucket_of(s[j], bits) && i < j {
        places_in_order(s, bits, i, j);
    } else {
        places_in_order(s, bits, j, i);
    }
}

/// The places of a digit are given out from the last one to the first.
pub broadcast proof fn place_is_the_last(s: Seq<RevindexEntry>, bits: int, i: int)
    requires
        0 <= i < s.len(),
    ensures
        counted(s, bits, bucket_of(s[i], bits), i + 1) == #[trigger] place(s, bits, i) + 1,
{
}

pub broadcast proof fn place_is_there(s: Seq<RevindexEntry>, bits: int, i: int)
    requires
        0 <= i < s.len(),
    ensures
        0 <= #[trigger] place(s, bits, i) < s.len(),
{
    let b = bucket_of(s[i], bits);
    more_are_equal(s, bits, b, i + 1, s.len() as int);
    next_bucket(s, bits, b, s.len() as int);
    next_bucket(s, bits, b, i);
}

/// Where the first `k` numbers go to.
spec fn reached(to: spec_fn(int) -> int, k: int) -> Set<int>
    decreases k,
{
    if k <= 0 { Set::empty() } else { reached(to, k - 1).insert(to(k - 1)) }
}

proof fn as_many_are_reached(to: spec_fn(int) -> int, n: int, k: int)
    requires
        one_to_one(to, n),
        0 <= k <= n,
    ensures
        reached(to, k).finite(),
        reached(to, k).len() == k,
        forall|at: int| #[trigger] reached(to, k).contains(at) ==> exists|i: int| 0 <= i < k && #[trigger] to(i) == at,
    decreases k,
{
    if k > 0 {
        as_many_are_reached(to, n, k - 1);
        assert(!reached(to, k - 1).contains(to(k - 1)));
        assert forall|at: int| #[trigger] reached(to, k).contains(at) implies exists|i: int| 0 <= i < k && #[trigger] to(i) == at by {
            if at == to(k - 1) {
            } else {
                assert(reached(to, k - 1).contains(at));
            }
        }
    }
}

proof fn each_is_reached(to: spec_fn(int) -> int, n: int, at: int)
    requires
        one_to_one(to, n),
        0 <= at < n,
    ensures
        exists|i: int| 0 <= i < n && #[trigger] to(i) == at,
{
    let all = vstd::set_lib::set_int_range(0, n);
    vstd::set_lib::lemma_int_range(0, n);
    as_many_are_reached(to, n, n);
    assert(reached(to, n).subset_of(all)) by {
        assert forall|x: int| reached(to, n).contains(x) implies all.contains(x) by {
        }
    }
    vstd::set_lib::lemma_subset_equality(reached(to, n), all);
    assert(reached(to, n).contains(at));
}

/// A round keeps all entries, and sorts by one digit more.
pub broadcast proof fn round_is_sorted(s: Seq<RevindexEntry>, t: Seq<RevindexEntry>, bits: int)
    requires
        #[trigger] stable(s, t, bits),
        bits == 0 || bits == 16 || bits == 32 || bits == 48,
        sorted_by(s, bits),
        forall|i: int| 0 <= i < s.len() ==> 0 <= (#[trigger] s[i]).offset,
    ensures
        sorted_by(t, bits + 16),
{
    let to = |i: int| place(s, bits, i);
    places_are_one_to_one(s, bits);
    assert forall|p: int, q: int| 0 <= p < q < t.len() implies low_part((#[trigger] t[p]).offset, bits + 16) <= low_part(
        (#[trigger] t[q]).offset,
        bits + 16,
    ) by {
        each_is_reached(to, s.len() as int, p);
        each_is_reached(to, s.len() as int, q);
        let i = choose|i: int| 0 <= i < s.len() && #[trigger] to(i) == p;
        let j = choose|i: int| 0 <= i < s.len() && #[trigger] to(i) == q;
        assert(place(s, bits, i) == p && place(s, bits, j) == q);
        if bucket_of(s[j], bits) < bucket_of(s[i], bits) || bucket_of(s[i], bits) == bucket_of(s[j], bits) && j < i {
            places_in_order(s, bits, j, i);
        }
        one_digit_more(s[i].offset, s[j].offset, bits);
    }
}

proof fn places_are_one_to_one(s: Seq<RevindexEntry>, bits: int)
    ensures
        one_to_one(|i: int| place(s, bits, i), s.len() as int),
{
    broadcast use {place_is_there, place_is_free};

}

proof fn one_digit_more(a: i64, b: i64, bits: int)
    requires
        bits == 0 || bits == 16 || bits == 32 || bits == 48,
        0 <= a,
        0 <= b,
        ({
            let (x, y) = ((a >> (bits as u32)) as usize & 0xffff, (b >> (bits as u32)) as usize & 0xffff);
            x < y || x == y && low_part(a, bits) <= low_part(b, bits)
        }),
    ensures
        low_part(a, bits + 16) <= low_part(b, bits + 16),
{
    let (a1, b1) = (a as u64, b as u64);
    if bits == 0 {
        assert(0 <= a && 0 <= b && ((a >> 0u32) as usize & 0xffff) <= ((b >> 0u32) as usize & 0xffff) ==> (a as u64 & sub(1u64 << 16u64, 1)) <= (
        b as u64 & sub(1u64 << 16u64, 1))) by (bit_vector);
    } else if bits == 16 {
        assert(0 <= a && 0 <= b && (((a >> 16u32) as usize & 0xffff) < ((b >> 16u32) as usize & 0xffff) || ((a >> 16u32) as usize & 0xffff) == ((
        b >> 16u32) as usize & 0xffff) && (a as u64 & sub(1u64 << 16u64, 1)) <= (b as u64 & sub(1u64 << 16u64, 1))) ==> (a as u64 & sub(
            1u64 << 32u64,
            1,
        )) <= (b as u64 & sub(1u64 << 32u64, 1))) by (bit_vector);
    } else if bits == 32 {
        assert(0 <= a && 0 <= b && (((a >> 32u32) as usize & 0xffff) < ((b >> 32u32) as usize & 0xffff) || ((a >> 32u32) as usize & 0xffff) == ((
        b >> 32u32) as usize & 0xffff) && (a as u64 & sub(1u64 << 32u64, 1)) <= (b as u64 & sub(1u64 << 32u64, 1))) ==> (a as u64 & sub(
            1u64 << 48u64,
            1,
        )) <= (b as u64 & sub(1u64 << 48u64, 1))) by (bit_vector);
    } else {
        assert(0 <= a && 0 <= b && (((a >> 48u32) as usize & 0xffff) < ((b >> 48u32) as usize & 0xffff) || ((a >> 48u32) as usize & 0xffff) == ((
        b >> 48u32) as usize & 0xffff) && (a as u64 & sub(1u64 << 48u64, 1)) <= (b as u64 & sub(1u64 << 48u64, 1))) ==> a as u64 <= b as u64)
            by (bit_vector);
    }
}

pub broadcast proof fn nothing_is_lost(r: Seq<RevindexEntry>, s: Seq<RevindexEntry>, t: Seq<RevindexEntry>, bits: int, max: int)
    requires
        #[trigger] permutation(r, s),
        #[trigger] stable(s, t, bits),
        #[trigger] offsets_up_to(r, max),
    ensures
        permutation(r, t),
        offsets_up_to(s, max),
{
    let first = choose|to: spec_fn(int) -> int| moved(r, s, to);
    let both = |i: int| place(s, bits, first(i));
    places_are_one_to_one(s, bits);
    let second = |i: int| place(s, bits, i);
    assert forall|i: int| 0 <= i < r.len() implies 0 <= #[trigger] both(i) < r.len() && t[both(i)] == r[i] by {
        assert(0 <= first(i) < r.len());
        assert(0 <= second(first(i)) < s.len());
        assert(t[place(s, bits, first(i))] == s[first(i)]);
    }
    assert forall|i: int, j: int| 0 <= i < j < r.len() implies #[trigger] both(i) != #[trigger] both(j) by {
        assert(first(i) != first(j));
        assert(second(first(i)) != second(first(j)));
    }
    assert(moved(r, t, both));
    same_offsets(r, s, max);
}

proof fn same_offsets(r: Seq<RevindexEntry>, s: Seq<RevindexEntry>, max: int)
    requires
        permutation(r, s),
        offsets_up_to(r, max),
    ensures
        offsets_up_to(s, max),
{
    let to = choose|to: spec_fn(int) -> int| moved(r, s, to);
    assert forall|i: int| 0 <= i < s.len() implies 0 <= (#[trigger] s[i]).offset <= max by {
        each_is_reached(to, s.len() as int, i);
        let j = choose|j: int| 0 <= j < s.len() && #[trigger] to(j) == i;
        assert(s[to(j)] == r[j]);
    }
}

pub broadcast proof fn nothing_moved(s: Seq<RevindexEntry>)
    ensures
        #[trigger] permutation(s, s),
        sorted_by(s, 0),
{
    let to = |i: int| i;
    assert(moved(s, s, to));
    assert forall|i: int| 0 <= i < s.len() implies low_part((#[trigger] s[i]).offset, 0) == 0 by {
        let x = s[i].offset as u64;
        assert(x & sub(1u64 << 0u64, 1) == 0) by (bit_vector);
    }
}

/// The digits that are left are zero.
pub broadcast proof fn sorted_at_the_end(r: Seq<RevindexEntry>, s: Seq<RevindexEntry>, bits: u32, max: i64)
    requires
        #[trigger] permutation(r, s),
        #[trigger] offsets_up_to(r, max as int),
        #[trigger] sorted_by(s, bits as int),
        0 <= max,
        bits == 0 || bits == 16 || bits == 32 || bits == 48 || bits == 64,
        bits < 64 ==> max >> bits == 0,
    ensures
        all_sorted(s),
{
    same_offsets(r, s, max as int);
    assert forall|i: int| 0 <= i < s.len() implies low_part((#[trigger] s[i]).offset, bits as int) == s[i].offset by {
        let x = s[i].offset;
        if bits < 64 {
            let b = bits as u64;
            assert(0 <= x <= max && bits < 64 && b == bits as u64 && max >> bits == 0 ==> (x as u64 & sub(1u64 << b, 1)) == x as u64) by (bit_vector);
        }
    }
}

pub broadcast group sort_laws {
    digit_is_a_bucket,
    less_is_not_negative,
    counts,
    first_bucket,
    place_is_free,
    place_is_the_last,
    place_is_there,
    round_is_sorted,
    nothing_is_lost,
    nothing_moved,
    sorted_at_the_end,
}

} // verus!
