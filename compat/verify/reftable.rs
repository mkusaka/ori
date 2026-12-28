//! O10, O12 and S12 of docs/verification.md, for Verus; run by run.py. The functions are those of gitcore, compiled from their source
//! files.

#![feature(proc_macro_hygiene)]

use vstd::prelude::*;

#[path = "../../crates/gitcore/src/reftable/constants.rs"]
mod constants;
#[path = "../../crates/gitcore/src/reftable/error.rs"]
mod error;
#[path = "../../crates/gitcore/src/reftable/search.rs"]
mod search;
#[path = "../../crates/gitcore/src/reftable/segment.rs"]
mod segment;
use error::Result;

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
