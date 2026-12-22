// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

//! Reading single tables. Ported from table.c, table.h and reftable-table.h.
//!
//! For an application-level interface, skip ahead to `MergedTable` and `Stack`.

use super::basics::{FORMAT_ID_SHA1, FORMAT_ID_SHA256, Hash, get_be24, get_be32, get_be64};
use super::block::{Block, BlockIter, footer_size, header_size};
use super::blocksource::BlockSource;
use super::constants::*;
use super::error::{Error, Result};
use super::iter::{FilteringRefIterator, IndexedTableRefIter, IterOps, RecordIterator};
use super::record::{EncodeRecord, IndexRecord, ObjRecord, Record};
use super::system::crc32;
use std::rc::Rc;

/// Metadata for a block type.
#[derive(Clone, Copy, Default, Debug)]
pub struct TableOffsets {
    pub is_present: bool,
    pub offset: u64,
    pub index_offset: u64,
}

/// A handle to an open reftable file.
///
/// Tables are reference counted because they may have longer lifetimes than the
/// stack they belong to. The stack may for example be reloaded while the old
/// tables are still being accessed by an iterator.
pub struct Table {
    /// For convenience, associate a name with the instance.
    name: Vec<u8>,
    source: BlockSource,

    /// Size of the file, excluding the footer.
    pub(super) size: u64,

    /// The hash function used for ref records.
    hash_id: Hash,

    pub(super) block_size: u32,
    pub(super) min_update_index: u64,
    pub(super) max_update_index: u64,
    /// Length of the OID keys in the 'o' section.
    object_id_len: usize,
    version: u8,

    pub(super) ref_offsets: TableOffsets,
    pub(super) obj_offsets: TableOffsets,
    pub(super) log_offsets: TableOffsets,
}

impl Table {
    /// Opens a reftable for reading. The name is used for creating a stack.
    /// Typically, it is the basename of the file.
    pub fn new(source: BlockSource, name: &[u8]) -> Result<Table> {
        let file_size = source.size();

        // We need one extra byte to read the type of first block. We also
        // pretend to always be reading v2 of the format because it is larger.
        let read_size = header_size(2) + 1;
        if read_size as u64 > file_size {
            return Err(Error::Format);
        }
        let header = source.read_data(0, read_size as u32)?;
        let header = header.as_slice();

        if !header.starts_with(b"REFT") {
            return Err(Error::Format);
        }
        let version = header[4];
        if version != 1 && version != 2 {
            return Err(Error::Format);
        }

        let footer_len = footer_size(version);
        let size = file_size.checked_sub(footer_len as u64).ok_or(Error::Format)?;
        if size < header_size(version) as u64 {
            return Err(Error::Format);
        }
        let footer = source.read_data(size, footer_len as u32)?;

        let mut t = Table {
            name: name.to_vec(),
            source,
            size,
            hash_id: Hash::Sha1,
            block_size: 0,
            min_update_index: 0,
            max_update_index: 0,
            object_id_len: 0,
            version,
            ref_offsets: TableOffsets::default(),
            obj_offsets: TableOffsets::default(),
            log_offsets: TableOffsets::default(),
        };
        t.parse_footer(footer.as_slice(), header)?;
        Ok(t)
    }

    fn parse_footer(&mut self, footer: &[u8], header: &[u8]) -> Result<()> {
        let hdr_len = header_size(self.version);
        if footer[..hdr_len] != header[..hdr_len] {
            return Err(Error::Format);
        }

        self.block_size = get_be24(&footer[5..])?;
        self.min_update_index = get_be64(&footer[8..])?;
        self.max_update_index = get_be64(&footer[16..])?;

        if self.version == 1 {
            self.hash_id = Hash::Sha1;
        } else {
            self.hash_id = match get_be32(&footer[24..])? {
                FORMAT_ID_SHA1 => Hash::Sha1,
                FORMAT_ID_SHA256 => Hash::Sha256,
                _ => return Err(Error::Format),
            };
        }

        let field = |i: usize| get_be64(&footer[hdr_len + 8 * i..]);
        self.ref_offsets.index_offset = field(0)?;
        let obj = field(1)?;
        self.object_id_len = (obj & ((1 << 5) - 1)) as usize;
        self.obj_offsets.offset = obj >> 5;
        self.obj_offsets.index_offset = field(2)?;
        self.log_offsets.offset = field(3)?;
        self.log_offsets.index_offset = field(4)?;

        let crc_off = hdr_len + 8 * 5;
        if crc32(&footer[..crc_off]) != get_be32(&footer[crc_off..])? {
            return Err(Error::Format);
        }

        let first_block_typ = header[hdr_len];
        self.ref_offsets.is_present = first_block_typ == BLOCK_TYPE_REF;
        self.ref_offsets.offset = 0;
        self.log_offsets.is_present = first_block_typ == BLOCK_TYPE_LOG || self.log_offsets.offset > 0;
        self.obj_offsets.is_present = self.obj_offsets.offset > 0;
        if self.obj_offsets.is_present && self.object_id_len == 0 {
            return Err(Error::Format);
        }

        Ok(())
    }

    pub fn name(&self) -> &[u8] {
        &self.name
    }

    /// Returns the hash ID used in this table.
    pub fn hash_id(&self) -> Hash {
        self.hash_id
    }

    pub fn max_update_index(&self) -> u64 {
        self.max_update_index
    }

    pub fn min_update_index(&self) -> u64 {
        self.min_update_index
    }

    fn offsets_for(&self, typ: u8) -> Result<&TableOffsets> {
        match typ {
            BLOCK_TYPE_REF => Ok(&self.ref_offsets),
            BLOCK_TYPE_LOG => Ok(&self.log_offsets),
            BLOCK_TYPE_OBJ => Ok(&self.obj_offsets),
            _ => Err(Error::Api),
        }
    }

    /// `table_init_block()`: initializes a block by reading from the given
    /// offset. Returns false if there is no block of the wanted type.
    pub(super) fn init_block(&self, block: &mut Block, next_off: u64, want_typ: u8) -> Result<bool> {
        let header_off = if next_off != 0 { 0 } else { header_size(self.version) };

        if next_off >= self.size {
            return Ok(false);
        }

        // Upstream passes the offset as a 32-bit value.
        let ret = block.init(&self.source, next_off as u32, header_off, self.block_size, self.hash_id.size(), want_typ);
        if ret == Ok(false) {
            block.release();
        }
        ret
    }

    /// `table_init_iter()`.
    pub fn init_iter(self: &Rc<Self>, typ: u8) -> Result<RecordIterator<'static>> {
        if !self.offsets_for(typ)?.is_present {
            return Ok(RecordIterator::empty());
        }
        Ok(RecordIterator::new(TableIter::new(self)))
    }

    /// Initializes an iterator for reading refs.
    pub fn init_ref_iterator(self: &Rc<Self>) -> Result<RecordIterator<'static>> {
        self.init_iter(BLOCK_TYPE_REF)
    }

    /// Initializes an iterator for reading logs.
    pub fn init_log_iterator(self: &Rc<Self>) -> Result<RecordIterator<'static>> {
        self.init_iter(BLOCK_TYPE_LOG)
    }

    fn refs_for_indexed(self: &Rc<Self>, oid: &[u8]) -> Result<RecordIterator<'static>> {
        let prefix = oid.get(..self.object_id_len).ok_or(Error::Format)?;
        let want = Record::Obj(ObjRecord { hash_prefix: prefix.to_vec(), offsets: Vec::new() });
        let mut got = Record::Obj(ObjRecord::default());

        // Look through the reverse index.
        let mut oit = self.init_iter(BLOCK_TYPE_OBJ)?;

        // Read out the object record. Upstream reports a failed index lookup as
        // a positive value without an iterator.
        if !oit.seek(&want)? || !oit.next(&mut got)? {
            return Ok(RecordIterator::empty());
        }
        match got {
            Record::Obj(got) if got.hash_prefix.get(..self.object_id_len) == Some(prefix) => {
                Ok(RecordIterator::new(IndexedTableRefIter::new(self.clone(), oid, got.offsets)?))
            }
            // Didn't find it.
            _ => Ok(RecordIterator::empty()),
        }
    }

    fn refs_for_unindexed(self: &Rc<Self>, oid: &[u8]) -> Result<RecordIterator<'static>> {
        let mut ti = TableIter::new(self);
        ti.seek_start(BLOCK_TYPE_REF, false)?;
        Ok(RecordIterator::new(FilteringRefIterator { oid: oid.to_vec(), it: RecordIterator::new(ti) }))
    }

    /// Returns an iterator for the refs pointing to `oid`.
    pub fn refs_for(self: &Rc<Self>, oid: &[u8]) -> Result<RecordIterator<'static>> {
        let oid = oid.get(..self.hash_id.size()).ok_or(Error::Api)?;
        if self.obj_offsets.is_present { self.refs_for_indexed(oid) } else { self.refs_for_unindexed(oid) }
    }

    /// Iterates through the blocks contained in the table.
    pub fn block_iterator(self: &Rc<Self>) -> TableBlockIterator {
        TableBlockIterator(TableIter::new(self))
    }
}

struct TableIter {
    table: Rc<Table>,
    typ: u8,
    block_off: u64,
    block: Block,
    bi: BlockIter,
    is_finished: bool,
}

impl TableIter {
    fn new(table: &Rc<Table>) -> TableIter {
        TableIter {
            table: table.clone(),
            typ: 0,
            block_off: 0,
            block: Block::default(),
            bi: BlockIter::default(),
            is_finished: false,
        }
    }

    fn next_in_block(&mut self, rec: &mut Record) -> Result<bool> {
        let res = self.bi.next(&self.block, rec)?;
        if res {
            if let Record::Ref(r) = rec {
                r.update_index = r.update_index.wrapping_add(self.table.min_update_index);
            }
        }
        Ok(res)
    }

    fn next_block_off(&self) -> Result<u64> {
        self.block_off.checked_add(self.block.full_block_size.into()).ok_or(Error::Format)
    }

    fn next_block(&mut self) -> Result<bool> {
        let next_block_off = self.next_block_off()?;
        if !self.table.init_block(&mut self.block, next_block_off, self.typ)? {
            self.is_finished = true;
            return Ok(false);
        }
        self.block_off = next_block_off;
        self.is_finished = false;
        self.bi.seek_start(&self.block);
        Ok(true)
    }

    fn seek_to(&mut self, off: u64, typ: u8) -> Result<()> {
        if !self.table.init_block(&mut self.block, off, typ)? {
            return Err(Error::Format);
        }
        self.typ = self.block.typ();
        self.block_off = off;
        self.bi.seek_start(&self.block);
        self.is_finished = false;
        Ok(())
    }

    /// The caller must know that there is an index if it asks for it.
    fn seek_start(&mut self, typ: u8, index: bool) -> Result<()> {
        let offs = *self.table.offsets_for(typ)?;
        if index { self.seek_to(offs.index_offset, BLOCK_TYPE_INDEX) } else { self.seek_to(offs.offset, typ) }
    }

    fn seek_linear(&mut self, want_key: &[u8]) -> Result<()> {
        let mut got_key = Vec::new();

        // First we need to locate the block that must contain our record. To do
        // so we scan through blocks linearly until we find the first block
        // whose first key is bigger than our wanted key. Once we have found
        // that block we know that the key must be contained in the preceding
        // block.
        //
        // This algorithm is somewhat unfortunate because it means that we
        // always have to seek one block too far and then back up. But as we can
        // only decode the _first_ key of a block but not its _last_ key we have
        // no other way to do this.
        loop {
            // We must be careful to not modify underlying data of `self`
            // because we may find that `next` does not contain our desired
            // block, but that `self` does. In that case, we would discard
            // `next` and continue with `self`.
            let mut next = Block::default();
            let next_off = self.next_block_off()?;
            if !self.table.init_block(&mut next, next_off, self.typ)? {
                break;
            }

            next.first_key(&mut got_key)?;
            if *got_key > *want_key {
                break;
            }

            self.block = next;
            self.block_off = next_off;
            self.is_finished = false;
        }

        // We have located the block that must contain our record, so we seek the
        // wanted key inside of it. If the block does not contain our key we
        // know that the corresponding record does not exist.
        self.bi.seek_start(&self.block);
        self.bi.seek_key(&self.block, want_key)
    }

    fn seek_indexed(&mut self, want_key: &[u8], want_typ: u8) -> Result<bool> {
        let mut index_result = Record::Index(IndexRecord::default());

        // The index may consist of multiple levels, where each level may have
        // multiple index blocks. We start by doing a linear search in the
        // highest layer that identifies the relevant index block as well as the
        // record inside that block that corresponds to our wanted key.
        self.seek_linear(want_key)?;

        // Traverse down the levels until we find a non-index entry.
        loop {
            // In case we seek a record that does not exist the index iter will
            // tell us that the iterator is over. This works because the last
            // index entry of the current level will contain the last key it
            // knows about. So in case our seeked key is larger than the last
            // indexed key we know that it won't exist.
            //
            // There is one subtlety in the layout of the index section that
            // makes this work as expected: the highest-level index is at end of
            // the section and will point backwards and thus we start reading
            // from the end of the index section, not the beginning.
            //
            // If that wasn't the case and the order was reversed then the
            // linear seek would seek into the lower levels and traverse all
            // levels of the index only to find out that the key does not exist.
            if !self.next(&mut index_result)? {
                return Ok(false);
            }
            let Record::Index(idx) = &index_result else { return Err(Error::Api) };

            let parent_off = self.block_off;
            self.seek_to(idx.offset, BLOCK_TYPE_ANY)?;
            self.bi.seek_key(&self.block, want_key)?;

            if self.typ == want_typ {
                return Ok(true);
            }
            // As the index points backwards, anything else would be a corrupt
            // table that could make us loop forever. Upstream lacks the second
            // check.
            if self.typ != BLOCK_TYPE_INDEX || self.block_off >= parent_off {
                return Err(Error::Format);
            }
        }
    }
}

impl IterOps for TableIter {
    fn seek(&mut self, want: &Record) -> Result<bool> {
        let typ = want.typ();
        let indexed = self.table.offsets_for(typ)?.index_offset != 0;
        self.seek_start(typ, indexed)?;

        let mut want_key = Vec::new();
        want.key(&mut want_key);
        if indexed {
            self.seek_indexed(&want_key, typ)
        } else {
            self.seek_linear(&want_key)?;
            Ok(true)
        }
    }

    fn next(&mut self, rec: &mut Record) -> Result<bool> {
        if rec.typ() != self.typ {
            return Err(Error::Api);
        }

        loop {
            if self.is_finished {
                return Ok(false);
            }

            // Check whether the current block still has more records. If so,
            // return it.
            if self.next_in_block(rec)? {
                return Ok(true);
            }

            // Otherwise, we need to continue to the next block in the table and
            // retry. If there are no more blocks then the iterator is drained.
            let ret = self.next_block();
            if ret != Ok(true) {
                self.is_finished = true;
                return ret;
            }
        }
    }
}

/// Iterates through the blocks of a table, whatever their type.
pub struct TableBlockIterator(TableIter);

impl TableBlockIterator {
    pub fn next_block(&mut self) -> Result<Option<&Block>> {
        Ok(if self.0.next_block()? { Some(&self.0.block) } else { None })
    }
}
