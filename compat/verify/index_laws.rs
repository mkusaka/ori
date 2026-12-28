//! The order of the index (O01) and what a search in it finds (O02), for the files beside it.

use crate::slices::*;
use std::cmp::Ordering;
use vstd::prelude::*;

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

} // verus!
