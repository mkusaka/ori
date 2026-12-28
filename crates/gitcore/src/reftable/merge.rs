// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

//! Merging the records of several tables. Ported from merged.c. compat/verify/merged.rs proves what the attributes for Verus say, which
//! other compilers do not see.

use super::error::Result;
use super::pq::{Keyed, MergedIterPqueue, PqEntry};
use std::cmp::Ordering;
#[cfg(verus_only)]
use {crate::*, vstd::prelude::*};

#[cfg(verus_only)]
verus! {

pub trait Source {
    type Record: Keyed;

    type Want;

    /// The records that are still to come.
    spec fn left(&self) -> Seq<Self::Record>;

    /// The records that come after a call of `seek()`.
    spec fn sought(&self, want: Self::Want) -> Seq<Self::Record>;

    fn seek(&mut self, want: &Self::Want) -> (ret: Result<bool>)
        ensures
            ret matches Ok(found) ==> final(self).left() == old(self).sought(*want) && (!found ==> final(self).left().len() == 0),
    ;

    fn next(&mut self, rec: &mut Self::Record) -> (ret: Result<bool>)
        ensures
            match ret {
                Ok(true) => {
                    &&& old(self).left().len() > 0
                    &&& *final(rec) == old(self).left()[0]
                    &&& final(self).left() == old(self).left().skip(1)
                },
                Ok(false) => old(self).left().len() == 0 && final(self).left() == old(self).left(),
                Err(_) => true,
            },
    ;

    fn new_record(&self) -> Result<Self::Record>;
}

}

/// The iterator over one table.
#[cfg(not(verus_only))]
pub trait Source {
    type Record: Keyed;
    type Want;
    /// Positions the iterator; returns false if there is no record at or after the wanted one.
    fn seek(&mut self, want: &Self::Want) -> Result<bool>;
    /// Yields the next record. Returns false at the end.
    fn next(&mut self, rec: &mut Self::Record) -> Result<bool>;
    /// An empty record for `next()`.
    fn new_record(&self) -> Result<Self::Record>;
}

#[cfg_attr(verus_only, verus_verify)]
pub struct MergedSubiter<S: Source> {
    pub iter: S,
    /// Absent while it is queued.
    pub rec: Option<Box<S::Record>>,
}

#[cfg_attr(verus_only, verus_verify)]
pub struct Merge<S: Source> {
    pub subiters: Vec<MergedSubiter<S>>,
    pub pq: MergedIterPqueue<S::Record>,
    pub advance_index: Option<usize>,
}

impl<S: Source> Merge<S> {
    /// Queues the next record of a subiterator. Returns false if it has none.
    #[cfg_attr(verus_only, verus_spec(ret =>
        requires
            index < old(self).subiters.len() <= usize::MAX / 2,
            old(self).pq.heap.len() < old(self).subiters.len(),
            queue_is_sound(old(self).pq.heap@, old(self).subiters.len() as int),
            queued(old(self).pq.heap@, index as int) is None,
            ordered(old(self).subiters@[index as int].iter.left()),
        ensures
            final(self).subiters.len() == old(self).subiters.len(),
            final(self).advance_index == old(self).advance_index,
            ret is Ok ==> advanced(*old(self), *final(self), index as int),
    ))]
    fn advance_subiter(&mut self, index: usize) -> Result<bool> {
        let sub = &mut self.subiters[index];
        let mut rec = match sub.rec.take() {
            Some(rec) => rec,
            None => Box::new(sub.iter.new_record()?),
        };
        let ret = sub.iter.next(&mut rec);
        if matches!(ret, Ok(true)) {
            self.pq.add(PqEntry { index, rec });
        } else {
            sub.rec = Some(rec);
        }
        #[cfg(verus_only)]
        proof! {
            if ret is Ok {
                advances(*old(self), *self, index as int, ret == Ok::<bool, super::error::Error>(true));
            }
        }
        ret
    }

    /// Yields the next record of all subiterators: the one with the least key, from the newest table that has it. The records of other
    /// tables with this key are passed.
    #[cfg_attr(verus_only, verus_spec(ret =>
        requires
            is_sound(*old(self)),
        ensures
            match ret {
                Ok(true) => is_sound(*final(self)) && yields(*old(self), *final(self), *final(rec))
                    && 0 <= size(*final(self)) < size(*old(self)),
                Ok(false) => is_sound(*final(self)) && at_end(*old(self)) && at_end(*final(self)),
                Err(_) => true,
            },
    ))]
    pub fn next_entry(&mut self, rec: &mut S::Record) -> Result<bool> {
        #[cfg(verus_only)]
        proof_decl! { let ghost mut moved = *self; }
        if let Some(index) = self.advance_index {
            // When there are no pqueue entries then we only have a single
            // subiter left. There is no need to use the pqueue in that case
            // anymore as we know that the subiter will return entries in the
            // correct order already.
            //
            // While this may sound like a very specific edge case, it may
            // happen more frequently than you think. Most repositories will end
            // up having a single large base table that contains most of the
            // refs. It's thus likely that we exhaust all subiters but the one
            // from that base ref.
            if self.pq.is_empty() {
                let ret = self.subiters[index].iter.next(rec);
                #[cfg(verus_only)]
                proof! {
                    if ret is Ok {
                        only_one(*old(self), *self, index as int, *rec, ret == Ok::<bool, super::error::Error>(true));
                    }
                }
                return ret;
            }

            #[cfg(verus_only)]
            proof! { assert(ordered(remaining(*self, index as int))); }
            self.advance_subiter(index)?;
            #[cfg(verus_only)]
            proof! { moved = *self; }
            self.advance_index = None;
        }
        #[cfg(verus_only)]
        proof_decl! { let ghost start = *self; }
        #[cfg(verus_only)]
        proof! { all_queued(*old(self), moved, start); }

        let Some(mut entry) = self.pq.remove()? else {
            #[cfg(verus_only)]
            proof! { nothing_queued(*old(self), start); }
            return Ok(false);
        };
        #[cfg(verus_only)]
        proof! { begins(*old(self), start, *self, entry); }

        // One can also use reftable as datacenter-local storage, where the ref
        // database is maintained in globally consistent database (e.g.
        // CockroachDB or Spanner). In this scenario, replication delays
        // together with compaction may cause newer tables to contain older
        // entries. In such a deployment, the loop below must be changed to
        // collect all entries for the same key, and return new the newest one.
        #[cfg_attr(verus_only, verus_spec(
            invariant
                passing(*old(self), *self, entry),
            ensures
                passing(*old(self), *self, entry),
                self.pq.heap@.len() > 0 ==> S::Record::compared(*self.pq.heap@[0].rec, *entry.rec) == Ok::<Ordering, super::error::Error>(Ordering::Greater),
            decreases size(*self),
        ))]
        while let Some(top) = self.pq.top() {
            if matches!(top.rec.compare(&entry.rec)?, Ordering::Greater) {
                break;
            }
            #[cfg(verus_only)]
            proof_decl! { let ghost before = *self; }
            if let Some(top) = self.pq.remove()? {
                #[cfg(verus_only)]
                proof! { taken(before.pq.heap@, self.pq.heap@, top, self.subiters.len() as int); }
                self.subiters[top.index].rec = Some(top.rec);
                #[cfg(verus_only)]
                proof_decl! { let ghost middle = *self; }
                #[cfg(verus_only)]
                proof! { passes(*old(self), before, middle, entry, top); }
                self.advance_subiter(top.index)?;
                #[cfg(verus_only)]
                proof! { passed(*old(self), middle, *self, entry, top.index as int); }
            }
        }

        #[cfg(verus_only)]
        proof_decl! { let ghost last = *self; let ghost taken_out = entry; }
        self.advance_index = Some(entry.index);
        std::mem::swap(rec, &mut *entry.rec);
        self.subiters[entry.index].rec = Some(entry.rec);
        #[cfg(verus_only)]
        proof! { found(*old(self), last, *self, taken_out); }
        Ok(true)
    }

    /// Positions all subiterators at the wanted record.
    #[cfg_attr(verus_only, verus_spec(ret =>
        requires
            can_seek(*old(self), *want),
        ensures
            ret is Ok ==> is_sound(*final(self)) && starts(*old(self), *final(self), *want),
    ))]
    pub fn seek(&mut self, want: &S::Want) -> Result<()> {
        self.advance_index = None;
        #[cfg_attr(verus_only, verus_spec(
            invariant
                can_seek(*old(self), *want),
                self.advance_index is None,
                self.subiters@.len() == old(self).subiters@.len(),
                forall|i: int| 0 <= i < self.subiters@.len() ==> (#[trigger] self.subiters@[i]).iter == old(self).subiters@[i].iter,
                forall|a: int| 0 <= a < self.pq.heap@.len() ==> (#[trigger] self.pq.heap@[a]).index < self.subiters@.len(),
            ensures
                self.pq.heap@.len() == 0,
            decreases self.pq.heap@.len(),
        ))]
        while let Some(e) = self.pq.heap.pop() {
            self.subiters[e.index].rec = Some(e.rec);
        }

        let count = self.subiters.len();
        #[cfg_attr(verus_only, verus_spec(
            invariant
                can_seek(*old(self), *want),
                self.advance_index is None,
                count == self.subiters@.len(),
                self.subiters@.len() == old(self).subiters@.len(),
                queue_is_sound(self.pq.heap@, self.subiters@.len() as int),
                self.pq.heap@.len() <= i,
                forall|j: int| 0 <= j < i ==> #[trigger] remaining(*self, j) == old(self).subiters@[j].iter.sought(*want),
                forall|j: int| 0 <= j < i && #[trigger] queued(self.pq.heap@, j) is None ==> self.subiters@[j].iter.left().len() == 0,
                forall|j: int| i <= j < self.subiters@.len() ==>
                    #[trigger] queued(self.pq.heap@, j) is None && self.subiters@[j].iter == old(self).subiters@[j].iter,
        ))]
        for i in 0..count {
            #[cfg(verus_only)]
            proof_decl! { let ghost before = *self; }
            #[cfg(verus_only)]
            proof! { assert(queued(self.pq.heap@, i as int) is None); }
            if self.subiters[i].iter.seek(want)? {
                #[cfg(verus_only)]
                proof_decl! { let ghost middle = *self; }
                self.advance_subiter(i)?;
                #[cfg(verus_only)]
                proof! { one_table(before, middle, *self, i as int); }
            } else {
                #[cfg(verus_only)]
                proof! { one_table(before, *self, *self, i as int); }
            }
        }
        #[cfg(verus_only)]
        proof! { all_started(*old(self), *self, *want); }
        Ok(())
    }

    /// Yields the next record, without those that say that others are deleted if they are not wanted.
    #[cfg_attr(verus_only, verus_spec(ret =>
        requires
            is_sound(*old(self)),
        ensures
            match ret {
                Ok(true) => {
                    &&& is_sound(*final(self))
                    &&& !(suppress_deletions && final(rec).deletes())
                    &&& exists|states: Seq<Merge<S>>| #[trigger] all_deletions(states) && states[0] == *old(self)
                        && yields(states.last(), *final(self), *final(rec)) && (states.len() > 1 ==> suppress_deletions)
                },
                Ok(false) => {
                    &&& is_sound(*final(self)) && at_end(*final(self))
                    &&& exists|states: Seq<Merge<S>>| #[trigger] all_deletions(states) && states[0] == *old(self)
                        && at_end(states.last()) && (states.len() > 1 ==> suppress_deletions)
                },
                Err(_) => true,
            },
    ))]
    pub fn next(&mut self, rec: &mut S::Record, suppress_deletions: bool) -> Result<bool> {
        #[cfg(verus_only)]
        proof_decl! { let ghost mut states = seq![*self]; }
        #[cfg_attr(verus_only, verus_spec(
            invariant
                is_sound(*self),
                all_deletions(states),
                states[0] == *old(self),
                states.len() > 1 ==> suppress_deletions,
            invariant_except_break
                states.last() == *self,
            ensures
                is_sound(*self),
                at_end(*self),
                at_end(states.last()),
                all_deletions(states),
                states[0] == *old(self),
                states.len() > 1 ==> suppress_deletions,
            decreases size(*self),
        ))]
        while self.next_entry(rec)? {
            if !(suppress_deletions && rec.is_deletion()) {
                return Ok(true);
            }
            #[cfg(verus_only)]
            proof! {
                assert(one_deletion(states.last(), *self));
                states = states.push(*self);
            }
        }
        Ok(false)
    }
}
