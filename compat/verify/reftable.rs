//! O10, O12 and S12 of docs/verification.md, for Verus; run by run.py. The functions are those of gitcore, compiled from their source
//! files.

#![feature(proc_macro_hygiene)]

use std::cmp::Ordering;
use vstd::prelude::*;

#[path = "../../crates/gitcore/src/reftable/constants.rs"]
mod constants;
#[path = "../../crates/gitcore/src/reftable/entries.rs"]
mod entries;
#[path = "../../crates/gitcore/src/reftable/error.rs"]
mod error;
#[path = "../../crates/gitcore/src/reftable/search.rs"]
mod search;
#[path = "../../crates/gitcore/src/reftable/segment.rs"]
mod segment;
mod slices;

use entries::{Entries, KeyLen, Size};
use error::Result;
pub use slices::*;

verus! {

#[verifier::external_type_specification]
pub struct ErrorOfReftable(error::Error);

// O12

/// `f` answers each position in the same way, unless it fails, and is true from some position on.
#[verifier::prophetic]
pub open spec fn ascending<F: Fn(usize) -> Result<bool>>(sz: usize, f: F) -> bool {
    &&& forall|i: usize| i < sz ==> #[trigger] f.requires((i,))
    &&& forall|i: usize, j: usize, a: bool, b: bool|
        i <= j < sz && #[trigger] f.ensures((i,), Ok(a)) && #[trigger] f.ensures((j,), Ok(b)) ==> (a ==> b) && (i == j ==> a == b)
}

#[verifier::prophetic]
pub open spec fn false_before<F: Fn(usize) -> Result<bool>>(f: F, end: int) -> bool {
    forall|i: usize, a: bool| i < end && #[trigger] f.ensures((i,), Ok(a)) ==> !a
}

#[verifier::prophetic]
pub open spec fn true_from<F: Fn(usize) -> Result<bool>>(f: F, start: int, sz: int) -> bool {
    forall|i: usize, a: bool| start <= i < sz && #[trigger] f.ensures((i,), Ok(a)) ==> a
}

/// The number that begins `buf`, and its length: seven bits a byte, and one more for each byte that follows.
pub open spec fn var_int(buf: Seq<u8>) -> Option<(u64, int)> {
    if buf.len() == 0 { None } else { var_int_from(buf, 1, (buf[0] & 0x7f) as u64, buf[0]) }
}

/// The same, behind `n` bytes with the value `val`, the last of which is `c`.
pub open spec fn var_int_from(buf: Seq<u8>, n: int, val: u64, c: u8) -> Option<(u64, int)>
    decreases buf.len() - n,
{
    let next = if val == u64::MAX { 0 } else { (val + 1) as u64 };
    if c & 0x80 == 0 {
        Some((val, n))
    } else if next == 0 || next & (!0u64 << 57) != 0 || n >= buf.len() {
        None
    } else {
        var_int_from(buf, n + 1, ((next << 7) + (buf[n] & 0x7f)) as u64, buf[n])
    }
}

pub open spec fn key_lengths(buf: Seq<u8>) -> Option<KeyLen> {
    match var_int(buf) {
        Some((prefix_len, n)) => match var_int(buf.skip(n)) {
            Some((suffix_len, m)) =>
                Some(KeyLen { prefix_len, suffix_len: suffix_len >> 3, extra: (suffix_len & 0x7) as u8, consumed: (n + m) as usize }),
            None => None,
        },
        None => None,
    }
}

/// The key at the start of `buf` behind the key `last`, the type of the value, and the number of bytes.
pub open spec fn key_at(last: Seq<u8>, buf: Seq<u8>) -> Option<(Seq<u8>, u8, int)> {
    match key_lengths(buf) {
        Some(k) => if k.consumed + k.suffix_len <= buf.len() && k.prefix_len <= last.len() {
            Some((
                last.take(k.prefix_len as int) + buf.subrange(k.consumed as int, k.consumed + k.suffix_len),
                k.extra,
                k.consumed + k.suffix_len,
            ))
        } else {
            None
        },
        None => None,
    }
}

/// The restart points and their number are in the block; `Block::init()` checks that (E23).
pub open spec fn sound(e: Entries) -> bool {
    e.start <= e.restart_off && e.restart_off + 3 * e.restart_count + 2 <= e.data.len()
}

pub open spec fn restart(e: Entries, i: int) -> int {
    let p = e.restart_off + 3 * i;
    ((e.data@[p] as usize) << 16 | (e.data@[p + 1] as usize) << 8 | (e.data@[p + 2] as usize)) as int
}

pub open spec fn records(e: Entries, off: int) -> Seq<u8> {
    e.data@.subrange(off, e.restart_off as int)
}

/// The key at `off`, if it is complete there.
pub open spec fn entry_at(e: Entries, off: int) -> Option<Seq<u8>> {
    if 0 <= off < e.restart_off <= e.data.len() {
        match key_lengths(records(e, off)) {
            Some(k) => if k.prefix_len == 0 && k.consumed + k.suffix_len <= records(e, off).len() {
                Some(records(e, off).subrange(k.consumed as int, k.consumed + k.suffix_len))
            } else {
                None
            },
            None => None,
        }
    } else {
        None
    }
}

/// The record at `off` behind one with the key `last`: its key, and where the next one is.
pub open spec fn step(e: Entries, size: Size, last: Seq<u8>, off: int) -> Option<(Seq<u8>, int)> {
    if 0 <= off < e.restart_off <= e.data.len() {
        match key_at(last, records(e, off)) {
            Some((key, extra, n)) => match size(key, extra, records(e, off).skip(n), e.hash_size) {
                Some(m) => if key.len() > 0 && 0 <= m <= records(e, off).len() - n { Some((key, off + n + m)) } else { None },
                None => None,
            },
            None => None,
        }
    } else {
        None
    }
}

/// The records that the iterator returns from a position on, each with its place and its key.
pub open spec fn rest(e: Entries, size: Size, last: Seq<u8>, off: int) -> Seq<(int, Seq<u8>)>
    decreases e.restart_off - off,
{
    match step(e, size, last, off) {
        Some((key, next)) => if off < next <= e.restart_off { seq![(off, key)] + rest(e, size, key, next) } else { seq![] },
        None => seq![],
    }
}

/// All bytes up to the restart points are records.
pub open spec fn readable(e: Entries, size: Size, last: Seq<u8>, off: int) -> bool
    decreases e.restart_off - off,
{
    off == e.restart_off || match step(e, size, last, off) {
        Some((key, next)) => off < next <= e.restart_off && readable(e, size, key, next),
        None => false,
    }
}

pub open spec fn all(e: Entries, size: Size) -> Seq<(int, Seq<u8>)> {
    rest(e, size, seq![], e.start as int)
}

pub open spec fn less(a: Seq<u8>, b: Seq<u8>) -> bool {
    slice_order(a, b) == Ordering::Less
}

/// A restart point is at a record that has its whole key.
pub open spec fn at_record(e: Entries, size: Size, i: int) -> bool {
    entry_at(e, restart(e, i)) is Some && exists|n: int| 0 <= n < all(e, size).len() && (#[trigger] all(e, size)[n]).0 == restart(e, i)
}

/// What a writer makes: records with increasing keys, and restart points at some of them, in their order.
pub open spec fn written(e: Entries, size: Size, keeps: spec_fn(Seq<u8>) -> bool) -> bool {
    &&& sound(e)
    &&& readable(e, size, seq![], e.start as int)
    &&& forall|i: int, j: int| 0 <= i < j < all(e, size).len() ==> less((#[trigger] all(e, size)[i]).1, (#[trigger] all(e, size)[j]).1)
    &&& forall|i: int| 0 <= i < all(e, size).len() ==> keeps((#[trigger] all(e, size)[i]).1)
    &&& forall|i: int| 0 <= i < e.restart_count ==> #[trigger] at_record(e, size, i)
    &&& forall|i: int, j: int| 0 <= i < j < e.restart_count ==> #[trigger] restart(e, i) < #[trigger] restart(e, j)
}

/// The iterator is behind `n` of the records, and all of these are less than `want`.
pub open spec fn behind(e: Entries, size: Size, want: Seq<u8>, last: Seq<u8>, off: int, n: int) -> bool {
    &&& 0 <= n <= all(e, size).len()
    &&& rest(e, size, last, off) == all(e, size).skip(n)
    &&& readable(e, size, last, off)
    &&& forall|i: int| 0 <= i < n ==> less((#[trigger] all(e, size)[i]).1, want)
}

pub open spec fn before(e: Entries, size: Size, want: Seq<u8>, last: Seq<u8>, off: int) -> bool {
    exists|n: int| behind(e, size, want, last, off, n)
}

/// The property: the iterator goes on with the first record whose key is not less than `want`, and all others follow. If there is none,
/// it is at the end.
pub open spec fn found(e: Entries, size: Size, want: Seq<u8>, last: Seq<u8>, off: int) -> bool {
    exists|n: int| #[trigger] behind(e, size, want, last, off, n)
        && forall|i: int| n <= i < all(e, size).len() ==> !less((#[trigger] all(e, size)[i]).1, want)
}

/// The key of a record can take the place of the one before it, as both begin with what they share. So can any other for a record with its
/// whole key.
proof fn same_step(e: Entries, size: Size, last: Seq<u8>, other: Seq<u8>, off: int)
    requires
        step(e, size, last, off) matches Some((key, _)) && other == key || entry_at(e, off) is Some,
    ensures
        step(e, size, other, off) == step(e, size, last, off),
        rest(e, size, other, off) == rest(e, size, last, off),
        readable(e, size, other, off) == readable(e, size, last, off),
{
    if let Some(k) = key_lengths(records(e, off)) {
        let n = k.prefix_len as int;
        if step(e, size, last, off) is Some {
            assert(n <= last.len());
        }
        if n <= last.len() && n <= other.len() {
            assert(other.take(n) =~= last.take(n));
        }
    }
}

/// What follows the record `n` of all.
proof fn rest_from(e: Entries, size: Size, n: int)
    requires
        readable(e, size, seq![], e.start as int),
        0 <= n < all(e, size).len(),
    ensures
        exists|last: Seq<u8>| {
            &&& #[trigger] rest(e, size, last, all(e, size)[n].0) == all(e, size).skip(n)
            &&& readable(e, size, last, all(e, size)[n].0)
        },
    decreases n,
{
    let records = all(e, size);
    if n == 0 {
        assert(records.skip(0) =~= records);
        assert(rest(e, size, seq![], records[0].0) == records.skip(0));
    } else {
        rest_from(e, size, n - 1);
        let off = records[n - 1].0;
        let last = choose|last: Seq<u8>| #[trigger] rest(e, size, last, off) == records.skip(n - 1) && readable(e, size, last, off);
        one_more(e, size, last, off, n - 1);
        let (key, next) = step(e, size, last, off).unwrap();
        assert(records.skip(n)[0] == records[n]);
        assert(rest(e, size, key, next) == records.skip(n));
        assert(records[n].0 == next);
    }
}

/// A step from the record `n`.
proof fn one_more(e: Entries, size: Size, last: Seq<u8>, off: int, n: int)
    requires
        0 <= n < all(e, size).len(),
        rest(e, size, last, off) == all(e, size).skip(n),
        readable(e, size, last, off),
    ensures
        step(e, size, last, off) matches Some((key, next)) && {
            &&& all(e, size)[n] == (off, key)
            &&& rest(e, size, key, next) == all(e, size).skip(n + 1)
            &&& readable(e, size, key, next)
            &&& off < next <= e.restart_off
        },
{
    let left = all(e, size).skip(n);
    assert(left.len() > 0);
    assert(left[0] == all(e, size)[n]);
    let (key, next) = step(e, size, last, off).unwrap();
    assert(left == seq![(off, key)] + rest(e, size, key, next));
    assert(left.skip(1) =~= rest(e, size, key, next));
    assert(left.skip(1) =~= all(e, size).skip(n + 1));
}

/// The record at a restart point.
proof fn restart_is_record(e: Entries, size: Size, keeps: spec_fn(Seq<u8>) -> bool, i: int) -> (n: int)
    requires
        written(e, size, keeps),
        0 <= i < e.restart_count,
    ensures
        0 <= n < all(e, size).len(),
        all(e, size)[n].0 == restart(e, i),
        entry_at(e, restart(e, i)) == Some(all(e, size)[n].1),
{
    assert(at_record(e, size, i));
    let off = restart(e, i);
    let n = choose|n: int| 0 <= n < all(e, size).len() && (#[trigger] all(e, size)[n]).0 == off;
    rest_from(e, size, n);
    let last = choose|last: Seq<u8>| #[trigger] rest(e, size, last, off) == all(e, size).skip(n) && readable(e, size, last, off);
    one_more(e, size, last, off, n);
    assert(all(e, size)[n].1 =~= entry_at(e, off).unwrap());
    n
}

proof fn places_increase(e: Entries, size: Size, i: int, j: int)
    requires
        readable(e, size, seq![], e.start as int),
        0 <= i < j < all(e, size).len(),
    ensures
        all(e, size)[i].0 < all(e, size)[j].0,
    decreases j - i,
{
    rest_from(e, size, i);
    let off = all(e, size)[i].0;
    let last = choose|last: Seq<u8>| #[trigger] rest(e, size, last, off) == all(e, size).skip(i) && readable(e, size, last, off);
    one_more(e, size, last, off, i);
    let (key, next) = step(e, size, last, off).unwrap();
    assert(all(e, size).skip(i + 1)[0] == all(e, size)[i + 1]);
    assert(rest(e, size, key, next).len() > 0);
    assert(all(e, size)[i + 1].0 == next);
    if i + 1 < j {
        places_increase(e, size, i + 1, j);
    }
}

/// What the binary search needs: the keys at the restart points are there, and increase.
pub proof fn restarts_increase(e: Entries, size: Size, keeps: spec_fn(Seq<u8>) -> bool, want: Seq<u8>)
    requires
        written(e, size, keeps),
    ensures
        forall|i: int| 0 <= i < e.restart_count ==> entry_at(e, #[trigger] restart(e, i)) is Some,
        forall|i: int, j: int, a: Seq<u8>, b: Seq<u8>|
            0 <= i <= j < e.restart_count && #[trigger] entry_at(e, restart(e, i)) == Some(a) && #[trigger] entry_at(e, restart(e, j)) == Some(b)
                && #[trigger] less(want, a) ==> #[trigger] less(want, b),
{
    assert forall|i: int| 0 <= i < e.restart_count implies entry_at(e, #[trigger] restart(e, i)) is Some by {
        assert(at_record(e, size, i));
    }
    assert forall|i: int, j: int, a: Seq<u8>, b: Seq<u8>|
        0 <= i <= j < e.restart_count && #[trigger] entry_at(e, restart(e, i)) == Some(a) && #[trigger] entry_at(e, restart(e, j)) == Some(b)
            && #[trigger] less(want, a) implies #[trigger] less(want, b) by {
        if i < j {
            let n = restart_is_record(e, size, keeps, i);
            let m = restart_is_record(e, size, keeps, j);
            assert(restart(e, i) < restart(e, j));
            if m < n {
                places_increase(e, size, m, n);
            }
            assert(less(all(e, size)[n].1, all(e, size)[m].1));
            slice_order_transitive(want, a, b);
        }
    }
}

/// The search begins at the first record, or at a restart point that is not greater than what is wanted.
pub proof fn begins(e: Entries, size: Size, keeps: spec_fn(Seq<u8>) -> bool, want: Seq<u8>, last: Seq<u8>, off: int, i: int)
    requires
        written(e, size, keeps),
        0 <= i <= e.restart_count,
        off == if i > 0 { restart(e, i - 1) } else { e.start as int },
        i > 0 ==> (entry_at(e, off) matches Some(key) && !less(want, key)),
    ensures
        before(e, size, want, last, off),
{
    let records = all(e, size);
    if i > 0 {
        let n = restart_is_record(e, size, keeps, i - 1);
        rest_from(e, size, n);
        let other = choose|last: Seq<u8>| #[trigger] rest(e, size, last, off) == records.skip(n) && readable(e, size, last, off);
        one_more(e, size, other, off, n);
        same_step(e, size, other, last, off);
        let key = entry_at(e, off).unwrap();
        assert forall|j: int| 0 <= j < n implies less((#[trigger] records[j]).1, want) by {
            assert(less(records[j].1, records[n].1));
            less_or_equal(records[j].1, key, want);
        }
        assert(behind(e, size, want, last, off, n));
    } else {
        if e.start < e.restart_off {
            // The first record has its whole key.
            let k = key_lengths(self::records(e, off)).unwrap();
            assert(k.prefix_len == 0);
            same_step(e, size, seq![], last, off);
        }
        assert(records.skip(0) =~= records);
        assert(behind(e, size, want, last, off, 0));
    }
}

/// There is room for seven more bits.
pub proof fn room_for_seven(val: u64)
    requires
        val & (!0u64 << 57) == 0,
    ensures
        val << 7 <= u64::MAX - 0x7f,
{
    assert(val << 7 <= u64::MAX - 0x7f) by (bit_vector)
        requires val & (!0u64 << 57) == 0;
}

pub proof fn seven_bits(c: u8)
    ensures
        c & 0x7f <= 0x7f,
{
    assert(c & 0x7f <= 0x7f) by (bit_vector);
}

proof fn less_or_equal(a: Seq<u8>, b: Seq<u8>, c: Seq<u8>)
    requires
        less(a, b),
        !less(c, b),
    ensures
        less(a, c),
{
    slice_order_reversed(c, b);
    slice_order_reversed(b, c);
    slice_order_equal(b, c);
    if b != c {
        slice_order_transitive(a, b, c);
    }
}

/// There are no more records.
pub proof fn ends(e: Entries, size: Size, want: Seq<u8>, last: Seq<u8>, off: int)
    requires
        before(e, size, want, last, off),
        off >= e.restart_off,
    ensures
        found(e, size, want, last, off),
{
    let n = choose|n: int| behind(e, size, want, last, off, n);
    assert(rest(e, size, last, off).len() == 0);
    assert(all(e, size).skip(n).len() == all(e, size).len() - n);
}

/// After a step from `off` to `next`, to the record with the key `key`.
pub proof fn goes_on(e: Entries, size: Size, keeps: spec_fn(Seq<u8>) -> bool, want: Seq<u8>, last: Seq<u8>, off: int, key: Seq<u8>, next: int)
    requires
        written(e, size, keeps),
        before(e, size, want, last, off),
        step(e, size, last, off) == Some((key, next)),
    ensures
        keeps(key),
        off < next <= e.restart_off,
        less(key, want) ==> before(e, size, want, key, next),
        !less(key, want) ==> found(e, size, want, key, off),
{
    let records = all(e, size);
    let n = choose|n: int| behind(e, size, want, last, off, n);
    assert(rest(e, size, last, off).len() > 0);
    assert(records.skip(n).len() == records.len() - n);
    one_more(e, size, last, off, n);
    assert(records[n].1 == key);
    if less(key, want) {
        assert(behind(e, size, want, key, next, n + 1));
    } else {
        same_step(e, size, last, key, off);
        assert(behind(e, size, want, key, off, n));
        assert forall|i: int| n <= i < records.len() implies !less((#[trigger] records[i]).1, want) by {
            if i > n && less(records[i].1, want) {
                assert(less(records[n].1, records[i].1));
                slice_order_transitive(key, records[i].1, want);
            }
        }
    }
}

// S12

pub open spec fn factor_or_default(factor: u8) -> int {
    if factor == 0 { 2 } else { factor as int }
}

/// The size of the tables from `start` to `end`.
pub open spec fn total(sizes: Seq<u64>, start: int, end: int) -> int
    decreases end - start,
{
    if start >= end { 0 } else { sizes[start] + total(sizes, start + 1, end) }
}

/// The calculation does not leave 64 bits.
pub open spec fn fits(sizes: Seq<u64>, factor: int) -> bool {
    total(sizes, 0, sizes.len() as int) * factor <= u64::MAX && 1 <= factor
}

/// Each table from `start` on is at least `factor` times as large as the next one.
pub open spec fn geometric_from(sizes: Seq<u64>, start: int, factor: int) -> bool {
    forall|i: int| start < i < sizes.len() ==> #[trigger] sizes[i] * factor <= sizes[i - 1]
}

pub open spec fn geometric(sizes: Seq<int>, factor: int) -> bool {
    forall|i: int| 0 < i < sizes.len() ==> #[trigger] sizes[i] * factor <= sizes[i - 1]
}

/// The tables from `start` to `end` are one, which is as large as all of them.
pub open spec fn compacted(sizes: Seq<u64>, start: int, end: int) -> Seq<int> {
    Seq::new(
        (sizes.len() - (end - start) + 1) as nat,
        |i: int| if i < start { sizes[i] as int } else if i == start { total(sizes, start, end) } else { sizes[i + (end - start) - 1] as int },
    )
}

/// Each table from `from` to `start` is at least `factor` times as large as all behind it up to `end`.
pub open spec fn larger_than_rest(sizes: Seq<u64>, from: int, start: int, end: int, factor: int) -> bool {
    forall|i: int| from <= i < start ==> #[trigger] total(sizes, i + 1, end) * factor <= sizes[i]
}

proof fn total_is_part(sizes: Seq<u64>, start: int, end: int)
    requires
        0 <= start <= end <= sizes.len(),
    ensures
        0 <= total(sizes, start, end) <= total(sizes, 0, sizes.len() as int),
{
    total_grows(sizes, start, end);
    total_of_less(sizes, 0, start);
}

proof fn total_grows(sizes: Seq<u64>, start: int, end: int)
    requires
        0 <= start <= end <= sizes.len(),
    ensures
        0 <= total(sizes, start, end) <= total(sizes, start, sizes.len() as int),
    decreases sizes.len() - start,
{
    if start < end {
        total_grows(sizes, start + 1, end);
    } else if start < sizes.len() {
        total_grows(sizes, start + 1, start + 1);
    }
}

proof fn total_of_less(sizes: Seq<u64>, from: int, start: int)
    requires
        0 <= from <= start <= sizes.len(),
    ensures
        total(sizes, start, sizes.len() as int) <= total(sizes, from, sizes.len() as int),
    decreases start - from,
{
    if from < start {
        total_of_less(sizes, from + 1, start);
    }
}

/// No part of the calculation leaves 64 bits.
pub broadcast proof fn total_fits(sizes: Seq<u64>, start: int, end: int, factor: int)
    requires
        fits(sizes, factor),
        0 <= start < end <= sizes.len(),
    ensures
        #![trigger total(sizes, start, end), fits(sizes, factor)]
        0 <= total(sizes, start, end) <= u64::MAX,
        total(sizes, start, end) * factor <= u64::MAX,
{
    let (part, all) = (total(sizes, start, end), total(sizes, 0, sizes.len() as int));
    total_is_part(sizes, start, end);
    assert(part * factor <= all * factor) by (nonlinear_arith)
        requires part <= all, 1 <= factor;
    assert(part <= part * factor) by (nonlinear_arith)
        requires 0 <= part, 1 <= factor;
}

pub broadcast proof fn total_of_one(sizes: Seq<u64>, i: int, factor: int)
    requires
        fits(sizes, factor),
        0 <= i < sizes.len(),
    ensures
        #![trigger sizes[i], fits(sizes, factor)]
        sizes[i] == total(sizes, i, i + 1),
        sizes[i] * factor <= u64::MAX,
{
    reveal_with_fuel(total, 2);
    total_fits(sizes, i, i + 1, factor);
}

/// One table more in front of those that are taken together.
pub broadcast proof fn total_with_one_more(sizes: Seq<u64>, i: int, start: int, end: int, factor: int)
    requires
        fits(sizes, factor),
        0 <= i,
        start == i + 1,
        start < end <= sizes.len(),
    ensures
        #![trigger sizes[i], total(sizes, start, end), fits(sizes, factor)]
        total(sizes, i, end) == sizes[i] + total(sizes, start, end),
        total(sizes, i, end) <= u64::MAX,
{
    total_fits(sizes, i, end, factor);
}

pub broadcast proof fn compacted_is_geometric(sizes: Seq<u64>, start: int, end: int, factor: int)
    requires
        fits(sizes, factor),
        0 <= start,
        start + 1 < end <= sizes.len(),
        geometric_from(sizes, end - 1, factor),
        larger_than_rest(sizes, 0, start, end, factor),
    ensures
        #[trigger] geometric(compacted(sizes, start, end), factor),
{
    let new = compacted(sizes, start, end);
    assert forall|i: int| 0 < i < new.len() implies #[trigger] new[i] * factor <= new[i - 1] by {
        if i < start {
            assert(total(sizes, i, end) * factor <= sizes[i - 1]) by {
                assert(total(sizes, (i - 1) + 1, end) * factor <= sizes[i - 1]);
            }
            total_fits(sizes, i, end, factor);
            total_is_part(sizes, i + 1, end);
            assert(sizes[i] * factor <= total(sizes, i, end) * factor) by (nonlinear_arith)
                requires sizes[i] <= total(sizes, i, end), 1 <= factor;
        } else if i == start {
            assert(total(sizes, (i - 1) + 1, end) * factor <= sizes[i - 1]);
        } else if i == start + 1 {
            assert(sizes[end] * factor <= sizes[end - 1]);
            last_is_part(sizes, start, end);
        } else {
            let j = i + (end - start) - 1;
            assert(sizes[j] * factor <= sizes[j - 1]);
        }
    }
}

proof fn last_is_part(sizes: Seq<u64>, start: int, end: int)
    requires
        0 <= start < end <= sizes.len(),
    ensures
        sizes[end - 1] <= total(sizes, start, end),
    decreases end - start,
{
    if start + 1 < end {
        last_is_part(sizes, start + 1, end);
    } else {
        reveal_with_fuel(total, 2);
    }
}

pub broadcast group segment_laws {
    total_fits,
    total_of_one,
    total_with_one_more,
    compacted_is_geometric,
}

} // verus!
