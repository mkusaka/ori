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
use super::merge::{Merge, MergedSubiter, Source};
use super::pq::{Keyed, MergedIterPqueue};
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
            let rec = Some(Box::new(Record::new(typ)?));
            subiters.push(MergedSubiter { rec, iter: TableRecords { iter: t.init_iter(typ)?, typ } });
        }
        Ok(RecordIterator::new(MergedIter {
            merge: Merge { subiters, pq: MergedIterPqueue::default(), advance_index: None },
            typ,
            suppress_deletions: self.suppress_deletions,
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

/// The records of one table.
struct TableRecords {
    iter: RecordIterator<'static>,
    typ: u8,
}

impl Keyed for Record {
    fn compare(&self, b: &Record) -> Result<Ordering> {
        self.compare(b)
    }
    fn is_deletion(&self) -> bool {
        self.is_deletion()
    }
}

impl Source for TableRecords {
    type Record = Record;
    type Want = Record;

    fn seek(&mut self, want: &Record) -> Result<bool> {
        self.iter.seek(want)
    }
    fn next(&mut self, rec: &mut Record) -> Result<bool> {
        self.iter.next(rec)
    }
    fn new_record(&self) -> Result<Record> {
        Record::new(self.typ)
    }
}

struct MergedIter {
    merge: Merge<TableRecords>,
    typ: u8,
    suppress_deletions: bool,
}

impl IterOps for MergedIter {
    fn seek(&mut self, want: &Record) -> Result<bool> {
        self.merge.seek(want)?;
        Ok(true)
    }

    fn next(&mut self, rec: &mut Record) -> Result<bool> {
        if rec.typ() != self.typ {
            return Err(Error::Api);
        }
        self.merge.next(rec, self.suppress_deletions)
    }
}

#[cfg(kani)]
mod proofs {
    use super::super::key::compare_log_keys;
    use super::super::record::{LogRecord, RefRecord};
    use super::*;

    fn name(bytes: [u8; 2], len: usize) -> Vec<u8> {
        let mut name = Vec::with_capacity(2);
        name.extend_from_slice(&bytes[..len]);
        name
    }

    /// What the proof of merging takes from the records: the comparison is that of their names, a total order.
    #[kani::proof]
    #[kani::unwind(6)]
    fn o13_refs_are_ordered_by_name() {
        let (a, b): ([u8; 2], [u8; 2]) = (kani::any(), kani::any());
        let (m, n): (usize, usize) = (kani::any_where(|&len| len <= 2), kani::any_where(|&len| len <= 2));
        let x = Record::Ref(RefRecord { refname: name(a, m), ..RefRecord::default() });
        let y = Record::Ref(RefRecord { refname: name(b, n), ..RefRecord::default() });
        assert!(matches!(Keyed::compare(&x, &y), Ok(got) if got == a[..m].cmp(&b[..n])), "the order of the names");
        kani::cover!(true, "the end is reached");
    }

    /// The same for the log, where it is that of the keys (O10).
    #[kani::proof]
    #[kani::unwind(6)]
    fn o13_logs_are_ordered_by_key() {
        let (a, b): ([u8; 2], [u8; 2]) = (kani::any(), kani::any());
        let (m, n): (usize, usize) = (kani::any_where(|&len| len <= 2), kani::any_where(|&len| len <= 2));
        let (i, j): (u64, u64) = (kani::any_where(|&i| i < 1 << 31), kani::any_where(|&j| j < 1 << 31));
        let x = Record::Log(LogRecord { refname: name(a, m), update_index: i, ..LogRecord::default() });
        let y = Record::Log(LogRecord { refname: name(b, n), update_index: j, ..LogRecord::default() });
        assert!(
            matches!(Keyed::compare(&x, &y), Ok(got) if got == compare_log_keys(&a[..m], i, &b[..n], j)),
            "the order of the keys"
        );
        kani::cover!(true, "the end is reached");
    }
}
