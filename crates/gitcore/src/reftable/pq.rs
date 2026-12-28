// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

//! The priority queue behind merged iterators. Ported from pq.c. compat/verify/merged.rs proves what the attributes for Verus say, which other
//! compilers do not see.

use super::error::Result;
use std::cmp::Ordering;
#[cfg(verus_only)]
use {
    crate::{entry_order, heap, heap_below, heap_but_last, is_kin, is_order, least_first, order_is_total, orders_kin},
    vstd::prelude::*,
};

#[cfg(verus_only)]
verus! {

broadcast use {crate::heap_laws::heap_laws, vstd::seq_lib::group_to_multiset_ensures};

pub trait Keyed: Sized {
    /// The records of the tables at hand, or any others for which the comparison is a total order.
    spec fn kin(&self) -> bool;

    spec fn compared(a: Self, b: Self) -> Result<Ordering>;

    fn compare(&self, b: &Self) -> (ret: Result<Ordering>)
        ensures
            ret == Self::compared(*self, *b),
    ;

    /// It says that the records with this key in older tables are deleted.
    spec fn deletes(&self) -> bool;

    fn is_deletion(&self) -> (ret: bool)
        ensures
            ret == self.deletes(),
    ;
}

}

/// What merging needs from a record.
#[cfg(not(verus_only))]
pub trait Keyed {
    /// Compares the keys of two records.
    fn compare(&self, b: &Self) -> Result<Ordering>;
    fn is_deletion(&self) -> bool;
}

/// An entry owns its record while queued; it goes back to the subiterator with
/// number `index` afterwards.
#[cfg_attr(verus_only, verus_verify)]
pub struct PqEntry<R> {
    pub index: usize,
    pub rec: Box<R>,
}

#[cfg_attr(verus_only, verus_verify)]
pub struct MergedIterPqueue<R> {
    pub heap: Vec<PqEntry<R>>,
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        orders_kin::<R>(),
        is_kin(*a),
        is_kin(*b),
    ensures
        ret == Ok::<bool, super::error::Error>(entry_order::<R>()(*a, *b) == Ordering::Less),
))]
pub fn pq_less<R: Keyed>(a: &PqEntry<R>, b: &PqEntry<R>) -> Result<bool> {
    Ok(match a.rec.compare(&b.rec)? {
        Ordering::Equal => a.index > b.index,
        c => matches!(c, Ordering::Less),
    })
}

impl<R> Default for MergedIterPqueue<R> {
    fn default() -> Self {
        MergedIterPqueue { heap: Vec::new() }
    }
}

impl<R: Keyed> MergedIterPqueue<R> {
    #[cfg_attr(verus_only, verus_spec(ret => ensures ret == (self.heap@.len() == 0)))]
    pub fn is_empty(&self) -> bool {
        self.heap.is_empty()
    }

    #[cfg_attr(verus_only, verus_spec(ret =>
        ensures match ret {
            Some(e) => self.heap@.len() > 0 && *e == self.heap@[0],
            None => self.heap@.len() == 0,
        },
    ))]
    pub fn top(&self) -> Option<&PqEntry<R>> {
        self.heap.first()
    }

    /// Removes the top entry, if there is one.
    #[cfg_attr(verus_only, verus_spec(ret =>
        requires
            orders_kin::<R>(),
            old(self).heap@.all(|e| is_kin(e)),
            heap(old(self).heap@, entry_order::<R>()),
            old(self).heap@.len() <= usize::MAX / 2,
        ensures
            ret is Ok,
            final(self).heap@.all(|e| is_kin(e)),
            least_first(final(self).heap@, entry_order::<R>()),
            match ret->Ok_0 {
                Some(e) => {
                    &&& old(self).heap@.len() > 0
                    &&& e == old(self).heap@[0]
                    &&& final(self).heap@.to_multiset().insert(e) == old(self).heap@.to_multiset()
                    &&& final(self).heap@.len() == old(self).heap@.len() - 1
                },
                None => old(self).heap@.len() == 0 && *final(self) == *old(self),
            },
    ))]
    pub fn remove(&mut self) -> Result<Option<PqEntry<R>>> {
        #[cfg(verus_only)]
        proof! { order_is_total::<R>(); }
        if self.heap.is_empty() {
            return Ok(None);
        }
        let e = self.heap.swap_remove(0);
        let len = self.heap.len();
        let mut i = 0;

        #[cfg_attr(verus_only, verus_spec(
            invariant
                orders_kin::<R>(),
                is_order(entry_order::<R>()),
                self.heap@.all(|e| is_kin(e)),
                len == self.heap.len(),
                len == old(self).heap@.len() - 1,
                len <= usize::MAX / 2,
                i < len || i == 0,
                self.heap@.to_multiset().insert(e) == old(self).heap@.to_multiset(),
                heap_below(self.heap@, i as int, entry_order::<R>()),
            ensures
                heap(self.heap@, entry_order::<R>()),
            decreases len - i,
        ))]
        while i < len {
            let mut min = i;
            let j = 2 * i + 1;
            let k = 2 * i + 2;

            if j < len && pq_less(&self.heap[j], &self.heap[i])? {
                min = j;
            }
            if k < len && pq_less(&self.heap[k], &self.heap[min])? {
                min = k;
            }
            if min == i {
                break;
            }
            self.heap.swap(i, min);
            i = min;
        }

        Ok(Some(e))
    }

    #[cfg_attr(verus_only, verus_spec(
        requires
            orders_kin::<R>(),
            is_kin(e),
            old(self).heap@.all(|e| is_kin(e)),
            heap(old(self).heap@, entry_order::<R>()),
            old(self).heap@.len() < usize::MAX / 2,
        ensures
            final(self).heap@.all(|e| is_kin(e)),
            least_first(final(self).heap@, entry_order::<R>()),
            final(self).heap@.to_multiset() == old(self).heap@.to_multiset().insert(e),
            final(self).heap@.len() == old(self).heap@.len() + 1,
    ))]
    pub fn add(&mut self, e: PqEntry<R>) {
        #[cfg(verus_only)]
        proof! { order_is_total::<R>(); }
        self.heap.push(e);

        let mut i = self.heap.len() - 1;
        #[cfg_attr(verus_only, verus_spec(
            invariant
                orders_kin::<R>(),
                is_order(entry_order::<R>()),
                self.heap@.all(|e| is_kin(e)),
                i < self.heap.len(),
                self.heap@.len() == old(self).heap@.len() + 1,
                self.heap@.to_multiset() == old(self).heap@.to_multiset().insert(e),
                heap_but_last(self.heap@, i as int, entry_order::<R>()),
            ensures
                heap(self.heap@, entry_order::<R>()),
            decreases i,
        ))]
        while i > 0 {
            let j = (i - 1) / 2;
            if pq_less(&self.heap[j], &self.heap[i]).unwrap_or(true) {
                break;
            }
            self.heap.swap(j, i);
            i = j;
        }
    }
}
