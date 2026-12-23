//! O01 of docs/verification.md: the order of the index is total. For Verus; run
//! by run.py. The function is the one of gitcore, compiled from its source file.

use std::cmp::Ordering;
use vstd::prelude::*;
use vstd::std_specs::cmp::OrdSpec;

#[path = "../../crates/gitcore/src/read_cache/order.rs"]
mod order;

verus! {

/// The documented meaning of `<[T] as Ord>::cmp`: the first elements that differ
/// decide, and a prefix comes first.
pub open spec fn slice_order<T: Ord>(a: Seq<T>, b: Seq<T>) -> Ordering
    decreases a.len(),
{
    if a.len() == 0 || b.len() == 0 {
        number_order(a.len() as int, b.len() as int)
    } else if a[0].cmp_spec(&b[0]) != Ordering::Equal {
        a[0].cmp_spec(&b[0])
    } else {
        slice_order(a.drop_first(), b.drop_first())
    }
}

// Trusted (T2): the standard library does what it documents.
pub assume_specification<T: Ord>[ <[T] as Ord>::cmp ](a: &[T], b: &[T]) -> (ret: Ordering)
    ensures
        T::obeys_cmp_spec() ==> ret == slice_order(a@, b@),
;

pub open spec fn number_order(a: int, b: int) -> Ordering {
    if a < b {
        Ordering::Less
    } else if a == b {
        Ordering::Equal
    } else {
        Ordering::Greater
    }
}

pub open spec fn index_order(name1: Seq<u8>, stage1: u32, name2: Seq<u8>, stage2: u32) -> Ordering {
    if slice_order(name1, name2) == Ordering::Equal {
        number_order(stage1 as int, stage2 as int)
    } else {
        slice_order(name1, name2)
    }
}

proof fn slice_order_equal(a: Seq<u8>, b: Seq<u8>)
    ensures
        slice_order(a, b) == Ordering::Equal <==> a == b,
    decreases a.len(),
{
    if a.len() > 0 && b.len() > 0 {
        slice_order_equal(a.drop_first(), b.drop_first());
        if a[0] == b[0] && a.drop_first() == b.drop_first() {
            assert(a =~= seq![a[0]] + a.drop_first());
            assert(b =~= seq![b[0]] + b.drop_first());
        }
    } else if a.len() == b.len() {
        assert(a =~= b);
    }
}

proof fn slice_order_reversed(a: Seq<u8>, b: Seq<u8>)
    ensures
        slice_order(a, b) == Ordering::Less <==> slice_order(b, a) == Ordering::Greater,
    decreases a.len(),
{
    if a.len() > 0 && b.len() > 0 {
        slice_order_reversed(a.drop_first(), b.drop_first());
    }
}

proof fn slice_order_transitive(a: Seq<u8>, b: Seq<u8>, c: Seq<u8>)
    requires
        slice_order(a, b) == Ordering::Less,
        slice_order(b, c) == Ordering::Less,
    ensures
        slice_order(a, c) == Ordering::Less,
    decreases a.len(),
{
    if a.len() > 0 && b.len() > 0 && c.len() > 0 && a[0] == b[0] && b[0] == c[0] {
        slice_order_transitive(a.drop_first(), b.drop_first(), c.drop_first());
    }
}

/// Equal only for the same name and stage.
proof fn index_order_equal(n1: Seq<u8>, s1: u32, n2: Seq<u8>, s2: u32)
    ensures
        index_order(n1, s1, n2, s2) == Ordering::Equal <==> n1 == n2 && s1 == s2,
{
    slice_order_equal(n1, n2);
}

/// Of two different entries exactly one is less than the other.
proof fn index_order_reversed(n1: Seq<u8>, s1: u32, n2: Seq<u8>, s2: u32)
    ensures
        index_order(n1, s1, n2, s2) == Ordering::Less <==> index_order(n2, s2, n1, s1) == Ordering::Greater,
{
    slice_order_reversed(n1, n2);
    slice_order_equal(n1, n2);
    slice_order_equal(n2, n1);
}

proof fn index_order_transitive(n1: Seq<u8>, s1: u32, n2: Seq<u8>, s2: u32, n3: Seq<u8>, s3: u32)
    requires
        index_order(n1, s1, n2, s2) == Ordering::Less,
        index_order(n2, s2, n3, s3) == Ordering::Less,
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

} // verus!
