// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

//! Generic record iterators. Ported from iter.c, iter.h and
//! reftable-iterator.h.

use super::block::{Block, BlockIter};
use super::constants::*;
use super::error::{Error, Result};
use super::record::{LogRecord, Record, RefRecord, RefValue};
use super::table::Table;
use std::rc::Rc;

/// The operations of a generic iterator.
pub trait IterOps {
    /// Positions the iterator at the wanted record such that a call to `next()`
    /// would return that record, if it exists. Returns false if there is no
    /// record at or after that position.
    fn seek(&mut self, want: &Record) -> Result<bool>;
    /// Yields the next record. Returns false at the end.
    fn next(&mut self, rec: &mut Record) -> Result<bool>;
}

/// The generic interface for walking over data stored in a reftable. An
/// iterator keeps the tables it reads alive, so it remains usable after the
/// stack it came from has been reloaded.
pub struct RecordIterator<'a>(Box<dyn IterOps + 'a>);

impl<'a> RecordIterator<'a> {
    pub fn new(ops: impl IterOps + 'a) -> RecordIterator<'a> {
        RecordIterator(Box::new(ops))
    }

    /// `iterator_set_empty()`: an iterator with no entries.
    pub fn empty() -> RecordIterator<'a> {
        RecordIterator::new(EmptyIterator)
    }

    /// An iterator that could not be initialized.
    pub fn failed(err: Error) -> RecordIterator<'a> {
        RecordIterator::new(FailedIterator(err))
    }

    pub fn seek(&mut self, want: &Record) -> Result<bool> {
        self.0.seek(want)
    }

    pub fn next(&mut self, rec: &mut Record) -> Result<bool> {
        self.0.next(rec)
    }

    /// Positions the iterator at the ref record with the given name such that
    /// the next call to `next_ref()` would yield the record.
    pub fn seek_ref(&mut self, name: &[u8]) -> Result<bool> {
        self.seek(&Record::Ref(RefRecord { refname: name.to_vec(), ..Default::default() }))
    }

    /// Reads the next ref record. Returns false at the end of iteration. The
    /// memory of `rec` is reused.
    pub fn next_ref(&mut self, rec: &mut RefRecord) -> Result<bool> {
        let mut r = Record::Ref(std::mem::take(rec));
        let ret = self.next(&mut r);
        let Record::Ref(r) = r else { return Err(Error::Api) };
        *rec = r;
        ret
    }

    /// Positions the iterator at the log record with the given name and update
    /// index such that the next call to `next_log()` would yield the record.
    pub fn seek_log_at(&mut self, name: &[u8], update_index: u64) -> Result<bool> {
        self.seek(&Record::Log(LogRecord { refname: name.to_vec(), update_index, ..Default::default() }))
    }

    /// Positions the iterator at the newest log record with the given name such
    /// that the next call to `next_log()` would yield the record.
    pub fn seek_log(&mut self, name: &[u8]) -> Result<bool> {
        self.seek_log_at(name, u64::MAX)
    }

    /// Reads the next log record. Returns false at the end of iteration. The
    /// memory of `rec` is reused.
    pub fn next_log(&mut self, rec: &mut LogRecord) -> Result<bool> {
        let mut r = Record::Log(std::mem::take(rec));
        let ret = self.next(&mut r);
        let Record::Log(r) = r else { return Err(Error::Api) };
        *rec = r;
        ret
    }
}

struct EmptyIterator;

struct FailedIterator(Error);

impl IterOps for FailedIterator {
    fn seek(&mut self, _want: &Record) -> Result<bool> {
        Err(self.0)
    }

    fn next(&mut self, _rec: &mut Record) -> Result<bool> {
        Err(self.0)
    }
}

impl IterOps for EmptyIterator {
    fn seek(&mut self, _want: &Record) -> Result<bool> {
        Ok(true)
    }
    fn next(&mut self, _rec: &mut Record) -> Result<bool> {
        Ok(false)
    }
}

/// Produces only ref records that point to `oid`.
pub(super) struct FilteringRefIterator<'a> {
    pub oid: Vec<u8>,
    pub it: RecordIterator<'a>,
}

impl IterOps for FilteringRefIterator<'_> {
    fn seek(&mut self, want: &Record) -> Result<bool> {
        self.it.seek(want)
    }

    fn next(&mut self, rec: &mut Record) -> Result<bool> {
        let Record::Ref(rec) = rec else { return Err(Error::Api) };
        let n = self.oid.len();
        while self.it.next_ref(rec)? {
            let found = match &rec.value {
                RefValue::Val2 { value, target_value } => target_value[..n] == *self.oid || value[..n] == *self.oid,
                RefValue::Val1(v) => v[..n] == *self.oid,
                _ => false,
            };
            if found {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// Produces only ref records that point to `oid`, but using the object index.
pub(super) struct IndexedTableRefIter {
    table: Rc<Table>,
    oid: Vec<u8>,

    offsets: Vec<u64>,
    /// Points to the next offset to read.
    offset_idx: usize,
    block: Block,
    cur: BlockIter,
}

impl IndexedTableRefIter {
    pub fn new(table: Rc<Table>, oid: &[u8], offsets: Vec<u64>) -> Result<IndexedTableRefIter> {
        let mut itr = IndexedTableRefIter {
            table,
            oid: oid.to_vec(),
            offsets,
            offset_idx: 0,
            block: Block::default(),
            cur: BlockIter::default(),
        };
        itr.next_block()?;
        Ok(itr)
    }

    fn next_block(&mut self) -> Result<bool> {
        let Some(&off) = self.offsets.get(self.offset_idx) else { return Ok(false) };
        self.offset_idx += 1;
        if !self.table.init_block(&mut self.block, off, BLOCK_TYPE_REF)? {
            // Indexed block does not exist.
            return Err(Error::Format);
        }
        self.cur.seek_start(&self.block);
        Ok(true)
    }
}

impl IterOps for IndexedTableRefIter {
    fn seek(&mut self, _want: &Record) -> Result<bool> {
        Err(Error::Api)
    }

    fn next(&mut self, rec: &mut Record) -> Result<bool> {
        if !matches!(rec, Record::Ref(_)) {
            return Err(Error::Api);
        }
        loop {
            if !self.cur.next(&self.block, rec)? {
                if !self.next_block()? {
                    return Ok(false);
                }
                continue;
            }
            // Upstream marks this comparison, which ignores the type of the
            // record, as a bug.
            if let Record::Ref(r) = &*rec {
                if r.matches_oid_unchecked(&self.oid) {
                    return Ok(true);
                }
            }
        }
    }
}
