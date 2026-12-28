//! The steps of the heap behind the priority queue. Ported from prio-queue.c. compat/verify/heap.rs proves what the attributes for Verus
//! say, which other compilers do not see.

use std::cmp::Ordering;
#[cfg(verus_only)]
use {
    crate::{heap, heap_below, heap_but_last, heap_but_root, is_order, least_first},
    vstd::prelude::*,
};

#[cfg(verus_only)]
verus! {

broadcast use {crate::heap_laws, vstd::seq_lib::group_to_multiset_ensures};

pub trait Compare<T> {
    spec fn order(&self) -> spec_fn(T, T) -> Ordering;

    fn compare(&mut self, a: &T, b: &T) -> (ret: Ordering)
        ensures
            ret == old(self).order()(*a, *b),
            final(self).order() == old(self).order(),
    ;
}

}

/// Which of two elements comes out first. The answers have to be those of one order as long as the heap is in use.
#[cfg(not(verus_only))]
pub trait Compare<T> {
    fn compare(&mut self, a: &T, b: &T) -> Ordering;
}

/// Pushes down the element at the root.
#[cfg_attr(verus_only, verus_spec(
    requires
        is_order(old(by).order()),
        heap_but_root(old(array)@, old(by).order()),
        old(array).len() <= usize::MAX / 2,
    ensures
        final(by).order() == old(by).order(),
        least_first(final(array)@, old(by).order()),
        final(array)@.to_multiset() == old(array)@.to_multiset(),
        final(array).len() == old(array).len(),
))]
fn sift_down_root<T, C: Compare<T>>(array: &mut [T], by: &mut C) {
    let mut ix = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            is_order(old(by).order()),
            by.order() == old(by).order(),
            ix < array.len() || ix == 0,
            array.len() == old(array).len(),
            array.len() <= usize::MAX / 2,
            array@.to_multiset() == old(array)@.to_multiset(),
            heap_below(array@, ix as int, by.order()),
        ensures
            heap(array@, by.order()),
        decreases array.len() - ix,
    ))]
    while ix * 2 + 1 < array.len() {
        let mut child = ix * 2 + 1; // left
        if child + 1 < array.len() && !matches!(by.compare(&array[child], &array[child + 1]), Ordering::Less) {
            child += 1; // use right child
        }
        if !matches!(by.compare(&array[ix], &array[child]), Ordering::Greater) {
            break;
        }
        array.swap(child, ix);
        ix = child;
    }
}

/// Removes the element at the root. Its value does not matter any more.
#[cfg_attr(verus_only, verus_spec(
    requires
        is_order(old(by).order()),
        heap_but_root(old(array)@, old(by).order()),
        0 < old(array).len() <= usize::MAX / 2,
    ensures
        final(by).order() == old(by).order(),
        least_first(final(array)@, old(by).order()),
        final(array)@.to_multiset().insert(old(array)@[0]) == old(array)@.to_multiset(),
))]
pub fn remove_root<T, C: Compare<T>>(array: &mut Vec<T>, by: &mut C) {
    array.swap_remove(0);
    sift_down_root(array, by);
}

/// Puts an element in the place of the one at the root, whose value does not matter any more.
#[cfg_attr(verus_only, verus_spec(
    requires
        is_order(old(by).order()),
        heap_but_root(old(array)@, old(by).order()),
        0 < old(array).len() <= usize::MAX / 2,
    ensures
        final(by).order() == old(by).order(),
        least_first(final(array)@, old(by).order()),
        final(array)@.to_multiset() == old(array)@.to_multiset().remove(old(array)@[0]).insert(entry),
))]
pub fn replace_root<T, C: Compare<T>>(array: &mut [T], entry: T, by: &mut C) {
    array[0] = entry;
    sift_down_root(array, by);
}

/// Adds an element.
#[cfg_attr(verus_only, verus_spec(
    requires
        is_order(old(by).order()),
        heap(old(array)@, old(by).order()),
        old(array).len() < usize::MAX / 2,
    ensures
        final(by).order() == old(by).order(),
        least_first(final(array)@, old(by).order()),
        final(array)@.to_multiset() == old(array)@.to_multiset().insert(entry),
))]
pub fn push<T, C: Compare<T>>(array: &mut Vec<T>, entry: T, by: &mut C) {
    // Append at the end
    array.push(entry);

    // Bubble up the new one
    let mut ix = array.len() - 1;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            is_order(old(by).order()),
            by.order() == old(by).order(),
            ix < array.len(),
            array@.to_multiset() == old(array)@.to_multiset().insert(entry),
            heap_but_last(array@, ix as int, by.order()),
        ensures
            heap(array@, by.order()),
        decreases ix,
    ))]
    while ix > 0 {
        let parent = (ix - 1) / 2;
        if !matches!(by.compare(&array[parent], &array[ix]), Ordering::Greater) {
            break;
        }
        array.swap(parent, ix);
        ix = parent;
    }
}
