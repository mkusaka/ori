//! The order of slices, for the files beside it.

use std::cmp::Ordering;
use vstd::prelude::*;
use vstd::std_specs::cmp::OrdSpec;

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

pub broadcast proof fn slice_order_equal(a: Seq<u8>, b: Seq<u8>)
    ensures
        #[trigger] slice_order(a, b) == Ordering::Equal <==> a == b,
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

pub proof fn slice_order_reversed(a: Seq<u8>, b: Seq<u8>)
    ensures
        slice_order(a, b) == Ordering::Less <==> slice_order(b, a) == Ordering::Greater,
    decreases a.len(),
{
    if a.len() > 0 && b.len() > 0 {
        slice_order_reversed(a.drop_first(), b.drop_first());
    }
}

pub proof fn slice_order_transitive(a: Seq<u8>, b: Seq<u8>, c: Seq<u8>)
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

} // verus!
