//! I05 of docs/verification.md, for Verus; run by run.py. The functions are those of gitcore, compiled from their source file.

#![feature(proc_macro_hygiene)]

use std::cmp::Ordering;
use vstd::prelude::*;

#[path = "../../crates/gitcore/src/prio_queue/heap.rs"]
mod prio_queue_heap;

verus! {

pub type Order<T> = spec_fn(T, T) -> Ordering;

pub open spec fn not_after<T>(order: Order<T>, a: T, b: T) -> bool {
    order(a, b) != Ordering::Greater
}

/// A total order, in which elements may be equal.
pub open spec fn is_order<T>(order: Order<T>) -> bool {
    &&& forall|a: T, b: T| #[trigger] order(a, b) == Ordering::Less <==> order(b, a) == Ordering::Greater
    &&& forall|a: T, b: T, c: T|
        #![trigger order(a, b), order(b, c)]
        not_after(order, a, b) && not_after(order, b, c) ==> not_after(order, a, c)
}

pub open spec fn parent(i: int) -> int {
    (i - 1) / 2
}

pub open spec fn heap<T>(s: Seq<T>, order: Order<T>) -> bool {
    forall|i: int| 0 < i < s.len() ==> not_after(order, s[parent(i)], #[trigger] s[i])
}

/// The element at the root can be any.
pub open spec fn heap_but_root<T>(s: Seq<T>, order: Order<T>) -> bool {
    forall|i: int| 0 < i < s.len() && parent(i) > 0 ==> not_after(order, s[parent(i)], #[trigger] s[i])
}

/// The element at `at` may be too large for its place.
pub open spec fn heap_below<T>(s: Seq<T>, at: int, order: Order<T>) -> bool {
    &&& forall|i: int| 0 < i < s.len() && parent(i) != at ==> not_after(order, s[parent(i)], #[trigger] s[i])
    &&& forall|i: int| 0 < i < s.len() && parent(i) == at && at > 0 ==> not_after(order, s[parent(at)], #[trigger] s[i])
}

/// The element at `at` may be too small for its place.
pub open spec fn heap_but_last<T>(s: Seq<T>, at: int, order: Order<T>) -> bool {
    &&& forall|i: int| 0 < i < s.len() && i != at ==> not_after(order, s[parent(i)], #[trigger] s[i])
    &&& forall|i: int| 0 < i < s.len() && parent(i) == at && at > 0 ==> not_after(order, s[parent(at)], #[trigger] s[i])
}

/// What the queue needs: none is before the element at the root.
pub open spec fn least_first<T>(s: Seq<T>, order: Order<T>) -> bool {
    heap(s, order) && forall|i: int| 0 <= i < s.len() ==> not_after(order, s[0], #[trigger] s[i])
}

pub broadcast proof fn root_is_least<T>(s: Seq<T>, order: Order<T>)
    requires
        is_order(order),
        heap(s, order),
    ensures
        #[trigger] least_first(s, order),
{
    assert forall|i: int| 0 <= i < s.len() implies not_after(order, s[0], #[trigger] s[i]) by {
        root_is_before(s, order, i);
    }
}

proof fn root_is_before<T>(s: Seq<T>, order: Order<T>, i: int)
    requires
        is_order(order),
        heap(s, order),
        0 <= i < s.len(),
    ensures
        not_after(order, s[0], s[i]),
    decreases i,
{
    if i > 0 {
        root_is_before(s, order, parent(i));
        assert(not_after(order, s[parent(i)], s[i]));
    }
}

/// The last element takes the place of the first one, which is removed.
pub broadcast proof fn others_stay<T>(s: Seq<T>)
    requires
        s.len() > 0,
    ensures
        #[trigger] s.update(0, s.last()).drop_last().to_multiset().insert(s[0]) == s.to_multiset(),
{
    broadcast use vstd::seq_lib::group_to_multiset_ensures;

    let t = s.update(0, s.last());
    assert(t.drop_last().push(t.last()) =~= t);
    assert(t.to_multiset() =~= s.to_multiset().insert(s.last()).remove(s[0]));
    assert(t.drop_last().to_multiset().insert(s.last()) =~= t.to_multiset());
    assert(t.drop_last().to_multiset().insert(s[0]) =~= s.to_multiset());
}

/// Whether the element at `at` is not after those below it.
pub open spec fn before_children<T>(s: Seq<T>, at: int, order: Order<T>) -> bool {
    &&& 2 * at + 1 < s.len() ==> not_after(order, s[at], s[2 * at + 1])
    &&& 2 * at + 2 < s.len() ==> not_after(order, s[at], s[2 * at + 2])
}

/// The way down ends.
pub broadcast proof fn down_ends<T>(s: Seq<T>, at: int, order: Order<T>)
    requires
        0 <= at,
        heap_below(s, at, order),
        before_children(s, at, order),
    ensures
        #![trigger heap_below(s, at, order), heap(s, order)]
        heap(s, order),
{
    assert forall|i: int| 0 < i < s.len() implies not_after(order, s[parent(i)], #[trigger] s[i]) by {
        assert(parent(i) == at ==> i == 2 * at + 1 || i == 2 * at + 2);
    }
}

pub open spec fn swapped<T>(s: Seq<T>, t: Seq<T>, a: int, b: int) -> bool {
    &&& s.len() == t.len() && t[a] == s[b] && t[b] == s[a]
    &&& forall|i: int| 0 <= i < s.len() && i != a && i != b ==> #[trigger] t[i] == s[i]
}

/// A step down, to the child that comes first.
pub broadcast proof fn down<T>(s: Seq<T>, t: Seq<T>, at: int, child: int, order: Order<T>)
    requires
        is_order(order),
        0 <= at,
        child == 2 * at + 1 || child == 2 * at + 2,
        child < s.len(),
        swapped(s, t, at, child),
        heap_below(s, at, order),
        order(s[at], s[child]) == Ordering::Greater,
        2 * at + 1 < s.len() ==> not_after(order, s[child], s[2 * at + 1]),
        2 * at + 2 < s.len() ==> not_after(order, s[child], s[2 * at + 2]),
    ensures
        #![trigger heap_below(s, at, order), heap_below(t, child, order)]
        heap_below(t, child, order),
{
    assert(order(s[child], s[at]) == Ordering::Less);
    assert forall|i: int| 0 < i < t.len() && parent(i) != child implies not_after(order, t[parent(i)], #[trigger] t[i]) by {
        if parent(i) == at {
            assert(i == 2 * at + 1 || i == 2 * at + 2);
        } else {
            assert(not_after(order, s[parent(i)], s[i]));
            if i == at {
                assert(not_after(order, s[parent(at)], s[child]));
            }
        }
    }
    assert forall|i: int| 0 < i < t.len() && parent(i) == child implies not_after(order, t[parent(child)], #[trigger] t[i]) by {
        assert(not_after(order, s[parent(i)], s[i]));
    }
}

/// The way up ends.
pub broadcast proof fn up_ends<T>(s: Seq<T>, at: int, order: Order<T>)
    requires
        0 <= at < s.len(),
        heap_but_last(s, at, order),
        at > 0 ==> not_after(order, s[parent(at)], s[at]),
    ensures
        #![trigger heap_but_last(s, at, order), heap(s, order)]
        heap(s, order),
{
}

/// A step up.
pub broadcast proof fn up<T>(s: Seq<T>, t: Seq<T>, at: int, to: int, order: Order<T>)
    requires
        is_order(order),
        0 < at < s.len(),
        to == parent(at),
        swapped(s, t, to, at),
        heap_but_last(s, at, order),
        order(s[to], s[at]) == Ordering::Greater,
    ensures
        #![trigger heap_but_last(s, at, order), heap_but_last(t, to, order)]
        heap_but_last(t, to, order),
{
    assert(order(s[at], s[to]) == Ordering::Less);
    assert forall|i: int| 0 < i < t.len() && i != to implies not_after(order, t[parent(i)], #[trigger] t[i]) by {
        if i != at {
            assert(not_after(order, s[parent(i)], s[i]));
            if parent(i) == to {
                assert(not_after(order, s[at], s[to]));
            }
        }
    }
    assert forall|i: int| 0 < i < t.len() && parent(i) == to && to > 0 implies not_after(order, t[parent(to)], #[trigger] t[i]) by {
        assert(not_after(order, s[parent(to)], s[to]));
        if i != at {
            assert(not_after(order, s[parent(i)], s[i]));
        }
    }
}

/// How the queue uses it: elements with a number that no other one has, which decides among equals. This is an order too, and with
/// `least_first()` the element at the root is the one that was added first of those that the order of the caller puts first.
pub open spec fn then_by_number<T>(order: Order<T>) -> Order<(T, int)> {
    |a: (T, int), b: (T, int)|
        if order(a.0, b.0) != Ordering::Equal {
            order(a.0, b.0)
        } else if a.1 < b.1 {
            Ordering::Less
        } else if a.1 == b.1 {
            Ordering::Equal
        } else {
            Ordering::Greater
        }
}

proof fn insertion_order_among_equals<T>(s: Seq<(T, int)>, order: Order<T>)
    requires
        is_order(order),
        least_first(s, then_by_number(order)),
        forall|i: int, j: int| 0 <= i < j < s.len() ==> (#[trigger] s[i]).1 != (#[trigger] s[j]).1,
    ensures
        is_order(then_by_number(order)),
        forall|i: int| 0 < i < s.len() ==> order(s[0].0, (#[trigger] s[i]).0) == Ordering::Less
            || order(s[0].0, s[i].0) == Ordering::Equal && s[0].1 < s[i].1,
{
    let by = then_by_number(order);
    assert forall|a: (T, int), b: (T, int)| #[trigger] by(a, b) == Ordering::Less <==> by(b, a) == Ordering::Greater by {
        assert(order(a.0, b.0) == Ordering::Less <==> order(b.0, a.0) == Ordering::Greater);
        assert(order(b.0, a.0) == Ordering::Less <==> order(a.0, b.0) == Ordering::Greater);
    }
    assert forall|a: (T, int), b: (T, int), c: (T, int)|
        #![trigger by(a, b), by(b, c)]
        not_after(by, a, b) && not_after(by, b, c) implies not_after(by, a, c) by {
        let _ = (order(a.0, b.0), order(b.0, c.0), order(a.0, c.0));
        assert(not_after(order, a.0, c.0));
        if order(a.0, c.0) == Ordering::Equal {
            assert(order(c.0, a.0) != Ordering::Less && order(c.0, a.0) != Ordering::Greater);
            if order(a.0, b.0) == Ordering::Less {
                assert(not_after(order, b.0, a.0)) by {
                    assert(not_after(order, b.0, c.0) && not_after(order, c.0, a.0));
                }
            }
            if order(b.0, c.0) == Ordering::Less {
                assert(not_after(order, c.0, b.0)) by {
                    assert(not_after(order, c.0, a.0) && not_after(order, a.0, b.0));
                }
            }
        }
    }
    assert forall|i: int| 0 < i < s.len() implies order(s[0].0, (#[trigger] s[i]).0) == Ordering::Less
        || order(s[0].0, s[i].0) == Ordering::Equal && s[0].1 < s[i].1 by {
        assert(not_after(by, s[0], s[i]));
    }
}

pub broadcast group heap_laws {
    down,
    down_ends,
    up,
    up_ends,
    others_stay,
    root_is_least,
}

} // verus!
