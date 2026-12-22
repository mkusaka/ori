// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

//! Merged tables. Ported from merged.c, merged.h and reftable-merged.h.
//!
//! A ref database is kept in a sequence of table files. The merged table
//! presents a unified view to reading (seeking, iterating) a sequence of
//! immutable tables.
//!
//! The merged tables are on purpose kept disconnected from their actual storage
//! (e.g. files on disk), because it is useful to merge tables that aren't
//! files.

use super::basics::Hash;
use super::constants::*;
use super::error::{Error, Result};
use super::iter::{IterOps, RecordIterator};
use super::pq::{MergedIterPqueue, PqEntry};
use super::record::{EncodeRecord, Record};
use super::table::Table;
use std::cmp::Ordering;
use std::rc::Rc;

/// Implements seeking and iterating over a stack of tables.
#[derive(Default)]
pub struct MergedTable {
    pub(super) tables: Vec<Rc<Table>>,
    hash_id: Hash,

    /// If unset, produce deletions. This is useful for compaction. For the full
    /// stack, deletions should be produced.
    pub(super) suppress_deletions: bool,

    min: u64,
    max: u64,
}

impl MergedTable {
    /// Creates a new merged table. Fails if a table uses another hash.
    pub fn new(tables: Vec<Rc<Table>>, hash_id: Hash) -> Result<MergedTable> {
        if tables.iter().any(|t| t.hash_id() != hash_id) {
            return Err(Error::Format);
        }
        let min = tables.iter().map(|t| t.min_update_index()).min().unwrap_or(0);
        let max = tables.iter().map(|t| t.max_update_index()).max().unwrap_or(0);
        Ok(MergedTable { tables, hash_id, suppress_deletions: false, min, max })
    }

    /// Returns the max update index covered by this merged table.
    pub fn max_update_index(&self) -> u64 {
        self.max
    }

    /// Returns the min update index covered by this merged table.
    pub fn min_update_index(&self) -> u64 {
        self.min
    }

    pub fn hash_id(&self) -> Hash {
        self.hash_id
    }

    /// `merged_table_init_iter()`.
    pub fn init_iter(&self, typ: u8) -> Result<RecordIterator<'static>> {
        let mut subiters = Vec::with_capacity(self.tables.len());
        for t in &self.tables {
            subiters.push(MergedSubiter { rec: Some(Box::new(Record::new(typ)?)), iter: t.init_iter(typ)? });
        }
        Ok(RecordIterator::new(MergedIter {
            subiters,
            typ,
            pq: MergedIterPqueue::default(),
            suppress_deletions: self.suppress_deletions,
            advance_index: None,
        }))
    }

    /// Initializes a merged table iterator for reading refs.
    pub fn init_ref_iterator(&self) -> Result<RecordIterator<'static>> {
        self.init_iter(BLOCK_TYPE_REF)
    }

    /// Initializes a merged table iterator for reading logs.
    pub fn init_log_iterator(&self) -> Result<RecordIterator<'static>> {
        self.init_iter(BLOCK_TYPE_LOG)
    }
}

struct MergedSubiter {
    iter: RecordIterator<'static>,
    /// Absent while it is queued.
    rec: Option<Box<Record>>,
}

struct MergedIter {
    subiters: Vec<MergedSubiter>,
    typ: u8,
    pq: MergedIterPqueue,
    suppress_deletions: bool,
    advance_index: Option<usize>,
}

impl MergedIter {
    /// Queues the next record of a subiterator. Returns false if it has none.
    fn advance_subiter(&mut self, index: usize) -> Result<bool> {
        let sub = &mut self.subiters[index];
        let mut rec = match sub.rec.take() {
            Some(rec) => rec,
            None => Box::new(Record::new(self.typ)?),
        };
        let ret = sub.iter.next(&mut rec);
        if ret == Ok(true) {
            self.pq.add(PqEntry { index, rec });
        } else {
            sub.rec = Some(rec);
        }
        ret
    }

    fn next_entry(&mut self, rec: &mut Record) -> Result<bool> {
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
                return self.subiters[index].iter.next(rec);
            }

            self.advance_subiter(index)?;
            self.advance_index = None;
        }

        let Some(mut entry) = self.pq.remove()? else { return Ok(false) };

        // One can also use reftable as datacenter-local storage, where the ref
        // database is maintained in globally consistent database (e.g.
        // CockroachDB or Spanner). In this scenario, replication delays
        // together with compaction may cause newer tables to contain older
        // entries. In such a deployment, the loop below must be changed to
        // collect all entries for the same key, and return new the newest one.
        while let Some(top) = self.pq.top() {
            if top.rec.compare(&entry.rec)? == Ordering::Greater {
                break;
            }
            if let Some(top) = self.pq.remove()? {
                self.subiters[top.index].rec = Some(top.rec);
                self.advance_subiter(top.index)?;
            }
        }

        self.advance_index = Some(entry.index);
        std::mem::swap(rec, &mut *entry.rec);
        self.subiters[entry.index].rec = Some(entry.rec);
        Ok(true)
    }
}

impl IterOps for MergedIter {
    fn seek(&mut self, want: &Record) -> Result<bool> {
        self.advance_index = None;
        for e in self.pq.heap.drain(..) {
            self.subiters[e.index].rec = Some(e.rec);
        }

        for i in 0..self.subiters.len() {
            if self.subiters[i].iter.seek(want)? {
                self.advance_subiter(i)?;
            }
        }
        Ok(true)
    }

    fn next(&mut self, rec: &mut Record) -> Result<bool> {
        if rec.typ() != self.typ {
            return Err(Error::Api);
        }
        while self.next_entry(rec)? {
            if !(self.suppress_deletions && rec.is_deletion()) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
