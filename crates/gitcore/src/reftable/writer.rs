// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

//! Writing single reftables. Ported from writer.c, writer.h and
//! reftable-writer.h.

use super::basics::{FORMAT_ID_SHA256, Hash, common_prefix_size, put_be24, put_be32, put_be64};
use super::block::{BlockWriter, footer_size, header_size};
use super::constants::*;
use super::error::{Error, Result};
use super::key::take_next_key;
use super::record::{EncodeRecord, IndexRecord, LogRecord, LogValue, LogView, ObjView, RefRecord, RefView};
use super::system::crc32;
use super::tree::Tree;

/// Options for writing a single reftable.
#[derive(Clone, Debug, Default)]
pub struct WriteOptions {
    /// Do not pad out blocks to block size.
    pub unpadded: bool,

    /// The block size. Should be less than 2^24. Defaults to 4096 if 0.
    pub block_size: u32,

    /// Do not generate an object ID => ref index.
    pub skip_index_objects: bool,

    /// How often to write complete keys in each block. Defaults to 16 if 0.
    pub restart_interval: u16,

    /// Mode for creating files. If 0, use 0666 (+umask) for "tables.list" and
    /// 0600 for tables.
    pub default_permissions: u32,

    /// Copy log messages exactly. If unset, check that the message is a single
    /// line, and add '\n' if missing.
    pub exact_log_message: bool,

    /// Prevent auto-compaction of tables.
    pub disable_auto_compact: bool,

    /// Geometric sequence factor used by auto-compaction to decide which tables
    /// to compact. Defaults to 2 if 0.
    pub auto_compaction_factor: u8,

    /// The number of milliseconds to wait when trying to lock "tables.list".
    /// Note that this does not apply to locking individual tables, as these
    /// should only ever be locked when already holding the "tables.list" lock.
    ///
    /// Passing 0 will fail immediately when the file is locked, passing a
    /// negative value will cause us to block indefinitely.
    pub lock_timeout_ms: i64,
}

/// Statistics for a single block type.
#[derive(Clone, Copy, Debug, Default)]
pub struct BlockStats {
    /// Total number of entries written.
    pub entries: usize,
    /// Total number of key restarts.
    pub restarts: usize,
    /// Total number of blocks.
    pub blocks: usize,
    /// Total number of index blocks.
    pub index_blocks: usize,
    /// Depth of the index.
    pub max_index_level: usize,

    /// Offset of the first block for this type.
    pub offset: u64,
    /// Offset of the top level index block for this type, or 0 if not present.
    pub index_offset: u64,
}

/// Overall statistics for a single reftable.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    /// Total number of blocks written.
    pub blocks: usize,
    /// Stats for ref data.
    pub ref_stats: BlockStats,
    /// Stats for the object ID to ref map.
    pub obj_stats: BlockStats,
    /// Stats for index blocks.
    pub idx_stats: BlockStats,
    /// Stats for log blocks.
    pub log_stats: BlockStats,

    /// Disambiguation length of shortened object IDs.
    pub object_id_len: usize,
}

impl Stats {
    fn block_stats(&mut self, typ: u8) -> &mut BlockStats {
        match typ {
            BLOCK_TYPE_REF => &mut self.ref_stats,
            BLOCK_TYPE_OBJ => &mut self.obj_stats,
            BLOCK_TYPE_INDEX => &mut self.idx_stats,
            _ => &mut self.log_stats,
        }
    }
}

/// Where a table is written to.
pub trait Output {
    /// Writes all of `data`.
    fn write(&mut self, data: &[u8]) -> Result<()>;
    /// Makes the written data durable.
    fn flush(&mut self) -> Result<()>;
}

impl Output for Vec<u8> {
    fn write(&mut self, data: &[u8]) -> Result<()> {
        self.extend_from_slice(data);
        Ok(())
    }
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

struct ObjIndexTreeNode {
    hash: Vec<u8>,
    offsets: Vec<u64>,
}

pub struct Writer<'a> {
    out: &'a mut dyn Output,
    pending_padding: usize,
    last_key: Vec<u8>,
    /// Scratch buffer used to avoid allocations.
    scratch: Vec<u8>,

    /// Offset of next block to write.
    next: u64,
    pub(super) min_update_index: u64,
    pub(super) max_update_index: u64,
    opts: WriteOptions,
    hash_id: Hash,

    block_writer: BlockWriter,
    /// Whether `block_writer` is set up for the current section.
    block_writer_active: bool,
    closed: bool,

    /// Pending index records for the current section.
    index: Vec<IndexRecord>,

    /// Used to populate the 'o' inverse OID map.
    obj_index_tree: Tree<ObjIndexTreeNode>,

    stats: Stats,
}

impl<'a> Writer<'a> {
    pub fn new(out: &'a mut dyn Output, hash_id: Hash, opts: &WriteOptions) -> Result<Writer<'a>> {
        let mut opts = opts.clone();
        if opts.restart_interval == 0 {
            opts.restart_interval = 16;
        }
        if opts.block_size == 0 {
            opts.block_size = DEFAULT_BLOCK_SIZE;
        }
        if opts.block_size >= 1 << 24 {
            return Err(Error::Api);
        }

        let mut w = Writer {
            out,
            pending_padding: 0,
            last_key: Vec::new(),
            scratch: Vec::new(),
            next: 0,
            min_update_index: 0,
            max_update_index: 0,
            opts,
            hash_id,
            block_writer: BlockWriter::default(),
            block_writer_active: false,
            closed: false,
            index: Vec::new(),
            obj_index_tree: Tree::default(),
            stats: Stats::default(),
        };
        w.reinit_block_writer(BLOCK_TYPE_REF)?;
        Ok(w)
    }

    /// Sets the range of update indices for the records we will add. When
    /// writing a table into a stack, the min should be at least
    /// `Stack::next_update_index()`, or `Error::Api` is returned.
    ///
    /// For transactional updates to a stack, typically min==max, and the update
    /// index can be obtained by inspecting the stack. When converting an
    /// existing ref database into a single reftable, this would be a range of
    /// update-index timestamps.
    ///
    /// The function should be called before adding any records to the writer. If
    /// not it will fail with `Error::Api`.
    pub fn set_limits(&mut self, min: u64, max: u64) -> Result<()> {
        // This must be called before adding any records, since:
        // - The 'next' field gets set after writing the first block.
        // - The 'last_key' field updates with each new record (but resets after
        //   sections).
        if self.next != 0 || !self.last_key.is_empty() {
            return Err(Error::Api);
        }
        self.min_update_index = min;
        self.max_update_index = max;
        Ok(())
    }

    /// Returns the statistics on the reftable being written.
    pub fn stats(&self) -> &Stats {
        &self.stats
    }

    fn version(&self) -> u8 {
        match self.hash_id {
            Hash::Sha1 => 1,
            Hash::Sha256 => 2,
        }
    }

    /// Writes data, queuing the padding for the next write.
    fn padded_write(&mut self, data: &[u8], padding: usize) -> Result<()> {
        if self.pending_padding > 0 {
            self.out.write(&vec![0; self.pending_padding])?;
        }
        self.pending_padding = padding;
        self.out.write(data)
    }

    /// `writer_write_header()`.
    fn header(&self) -> ([u8; 28], usize) {
        let mut h = [0; 28];
        h[..4].copy_from_slice(b"REFT");
        h[4] = self.version();
        put_be24(&mut h[5..], self.opts.block_size);
        put_be64(&mut h[8..], self.min_update_index);
        put_be64(&mut h[16..], self.max_update_index);
        if self.version() == 2 {
            put_be32(&mut h[24..], FORMAT_ID_SHA256);
        }
        (h, header_size(self.version()))
    }

    fn reinit_block_writer(&mut self, typ: u8) -> Result<()> {
        let block_start = if self.next == 0 { header_size(self.version()) } else { 0 };
        self.last_key.clear();
        self.block_writer.init(typ, self.opts.block_size as usize, block_start, self.hash_id.size())?;
        self.block_writer.restart_interval = self.opts.restart_interval;
        self.block_writer_active = true;
        Ok(())
    }

    /// Adds the block with the record that is about to be written to the
    /// offsets of the object whose ID is in `scratch`.
    fn index_hash(&mut self, hash: &[u8]) {
        let off = self.next;
        let node = match self.obj_index_tree.search(|k| hash.cmp(&k.hash)) {
            Some(node) => node,
            None => self
                .obj_index_tree
                .insert(ObjIndexTreeNode { hash: hash.to_vec(), offsets: Vec::new() }, |a, b| a.hash.cmp(&b.hash)),
        };
        let offsets = &mut self.obj_index_tree.key_mut(node).offsets;
        if offsets.last() != Some(&off) {
            offsets.push(off);
        }
    }

    /// Tries to add the record to the block writer. If the block writer has hit
    /// the block size limit, flushes it to start writing the next block, and
    /// tries again. If this still fails then the record does not fit into the
    /// block size.
    fn block_add(&mut self, rec: &dyn EncodeRecord) -> Result<()> {
        match self.block_writer.add(rec) {
            Err(Error::EntryTooBig) => {}
            ret => return ret,
        }
        self.flush_block()?;
        self.reinit_block_writer(rec.typ())?;
        self.block_writer.add(rec)
    }

    fn add_record(&mut self, rec: &dyn EncodeRecord) -> Result<()> {
        if self.closed {
            return Err(Error::Api);
        }
        rec.key(&mut self.scratch);
        if !take_next_key(&mut self.last_key, &self.scratch) {
            return Err(Error::Api);
        }

        if !self.block_writer_active {
            self.reinit_block_writer(rec.typ())?;
        }
        if self.block_writer.typ() != rec.typ() {
            return Err(Error::Api);
        }
        self.block_add(rec)
    }

    /// Adds a ref record. The record should have a name that comes after
    /// already added records.
    ///
    /// The update index must be within the limits set by `set_limits()`, or
    /// `Error::Api` is returned. It is an error to write a ref record after a
    /// log record.
    pub fn add_ref(&mut self, rec: &RefRecord) -> Result<()> {
        if rec.refname.is_empty()
            || rec.update_index < self.min_update_index
            || rec.update_index > self.max_update_index
        {
            return Err(Error::Api);
        }

        self.add_record(&RefView { rec, update_index: rec.update_index - self.min_update_index })?;

        if !self.opts.skip_index_objects {
            let hash_size = self.hash_id.size();
            for hash in [rec.val1(), rec.val2()].into_iter().flatten() {
                self.index_hash(&hash[..hash_size]);
            }
        }
        Ok(())
    }

    /// Sorts the records and adds them.
    pub fn add_refs(&mut self, refs: &mut [RefRecord]) -> Result<()> {
        refs.sort_by(|a, b| a.refname.cmp(&b.refname));
        refs.iter().try_for_each(|r| self.add_ref(r))
    }

    fn add_log_verbatim(&mut self, rec: &LogRecord, message: Option<&[u8]>) -> Result<()> {
        if self.block_writer_active && self.block_writer.typ() == BLOCK_TYPE_REF {
            self.finish_public_section()?;
        }

        self.next -= self.pending_padding as u64;
        self.pending_padding = 0;
        self.add_record(&LogView { rec, message })
    }

    /// Adds a log record. Log records are keyed by (refname, decreasing update
    /// index). The key for the record added must come after the already added
    /// log records.
    pub fn add_log(&mut self, log: &LogRecord) -> Result<()> {
        if self.closed || log.refname.is_empty() {
            return Err(Error::Api);
        }
        let LogValue::Update(update) = &log.value else { return self.add_log_verbatim(log, None) };

        // Verify only the upper limit of the update_index. Each reflog entry is
        // tied to a specific update_index. Entries in the reflog can be
        // replaced by adding a new entry with the same update_index,
        // effectively canceling the old one.
        //
        // Consequently, reflog updates may include update_index values lower
        // than the writer's min_update_index.
        if log.update_index > self.max_update_index {
            return Err(Error::Api);
        }

        match update.message.as_deref() {
            Some(message) if !self.opts.exact_log_message => {
                let len = message.iter().rposition(|&c| c != b'\n').map_or(0, |i| i + 1);
                let mut cleaned = message[..len].to_vec();
                if cleaned.contains(&b'\n') {
                    // Multiple lines not allowed.
                    return Err(Error::Api);
                }
                cleaned.push(b'\n');
                self.add_log_verbatim(log, Some(&cleaned))
            }
            message => self.add_log_verbatim(log, message),
        }
    }

    /// Sorts the records and adds them.
    pub fn add_logs(&mut self, logs: &mut [LogRecord]) -> Result<()> {
        logs.sort_by(LogRecord::compare_key);
        logs.iter().try_for_each(|l| self.add_log(l))
    }

    fn finish_section(&mut self) -> Result<()> {
        let typ = self.block_writer.typ();
        let mut index_start = 0;
        let mut max_level = 0;
        let threshold = if self.opts.unpadded { 1 } else { 3 };
        let before_blocks = self.stats.idx_stats.blocks;

        self.flush_block()?;

        // When the section we are about to index has a lot of blocks then the
        // index itself may span across multiple blocks, as well. This would
        // require a linear scan over index blocks only to find the desired
        // indexed block, which is inefficient. Instead, we write a multi-level
        // index where index records of level N+1 will refer to index blocks of
        // level N. This isn't constant time, either, but at least logarithmic.
        //
        // This loop handles writing this multi-level index. Note that we write
        // the lowest-level index pointing to the indexed blocks first. We then
        // continue writing additional index levels until the current level has
        // less blocks than the threshold so that the highest level will be at
        // the end of the index section.
        //
        // Readers are thus required to start reading the index section from its
        // end, which is why we set `index_start` to the beginning of the last
        // index section.
        while self.index.len() > threshold {
            max_level += 1;
            index_start = self.next;
            self.reinit_block_writer(BLOCK_TYPE_INDEX)?;

            for rec in std::mem::take(&mut self.index) {
                self.add_record(&rec)?;
            }

            self.flush_block()?;
        }

        // The index may still contain a number of index blocks lower than the
        // threshold. Clear it so that these entries don't leak into the next
        // index section.
        self.index.clear();

        let index_blocks = self.stats.idx_stats.blocks - before_blocks;
        let bstats = self.stats.block_stats(typ);
        bstats.index_blocks = index_blocks;
        bstats.index_offset = index_start;
        bstats.max_index_level = max_level;

        // Reinit lastKey, as the next section can start with any key.
        self.last_key.clear();

        Ok(())
    }

    fn write_object_record(&mut self, entry: &ObjIndexTreeNode) -> Result<()> {
        let hash_prefix = &entry.hash[..self.stats.object_id_len];
        match self.block_add(&ObjView { hash_prefix, offsets: &entry.offsets }) {
            // If this still fails then we may need to reset the record's offset
            // length to reduce the data size to be written. We should be able
            // to write that into a fresh block.
            Err(Error::EntryTooBig) => self.block_writer.add(&ObjView { hash_prefix, offsets: &[] }),
            ret => ret,
        }
    }

    fn dump_object_index(&mut self, tree: &Tree<ObjIndexTreeNode>) -> Result<()> {
        let mut max = 1; // obj_id_len should be >= 2.
        let mut last: Option<&[u8]> = None;
        tree.infix_walk(|entry| {
            if let Some(last) = last {
                max = max.max(common_prefix_size(&entry.hash, last));
            }
            last = Some(&entry.hash);
        });
        self.stats.object_id_len = max + 1;

        self.reinit_block_writer(BLOCK_TYPE_OBJ)?;

        let mut ret = Ok(());
        tree.infix_walk(|entry| {
            if ret.is_ok() {
                ret = self.write_object_record(entry);
            }
        });
        ret?;
        self.finish_section()
    }

    /// Finishes writing a 'r' (refs) or 'g' (reflogs) section.
    fn finish_public_section(&mut self) -> Result<()> {
        if !self.block_writer_active {
            return Ok(());
        }

        let typ = self.block_writer.typ();
        self.finish_section()?;
        let tree = std::mem::take(&mut self.obj_index_tree);
        if typ == BLOCK_TYPE_REF && !self.opts.skip_index_objects && self.stats.ref_stats.index_blocks > 0 {
            self.dump_object_index(&tree)?;
        }

        self.block_writer_active = false;
        Ok(())
    }

    fn close_1(&mut self) -> Result<()> {
        self.finish_public_section()?;
        let empty_table = self.next == 0;
        self.pending_padding = 0;
        let (header, header_len) = self.header();
        if empty_table {
            // Empty tables need a header anyway.
            self.padded_write(&header[..header_len], 0)?;
        }

        let mut footer = [0; 72];
        footer[..header_len].copy_from_slice(&header[..header_len]);
        let mut p = header_len;
        for v in [
            self.stats.ref_stats.index_offset,
            self.stats.obj_stats.offset << 5 | self.stats.object_id_len as u64,
            self.stats.obj_stats.index_offset,
            self.stats.log_stats.offset,
            self.stats.log_stats.index_offset,
        ] {
            put_be64(&mut footer[p..], v);
            p += 8;
        }
        let crc = crc32(&footer[..p]);
        put_be32(&mut footer[p..], crc);

        self.padded_write(&footer[..footer_size(self.version())], 0)?;
        self.out.flush().map_err(|_| Error::Io)?;

        if empty_table { Err(Error::EmptyTable) } else { Ok(()) }
    }

    /// Finalizes the reftable. The writer is retained so statistics can be
    /// inspected.
    pub fn close(&mut self) -> Result<()> {
        if self.closed {
            return Err(Error::Api);
        }
        let ret = self.close_1();
        self.closed = true;
        self.block_writer = BlockWriter::default();
        self.block_writer_active = false;
        self.index.clear();
        ret
    }

    fn flush_nonempty_block(&mut self) -> Result<()> {
        let typ = self.block_writer.typ();

        // Finish the current block. This will cause the block writer to emit
        // restart points and potentially compress records in case we are
        // writing a log block.
        //
        // Note that this is still happening in memory.
        let raw_bytes = self.block_writer.finish()?;

        // By default, all records except for log records are padded to the block
        // size.
        let padding =
            if !self.opts.unpadded && typ != BLOCK_TYPE_LOG { self.opts.block_size as usize - raw_bytes } else { 0 };

        let next = self.next;
        let bstats = self.stats.block_stats(typ);
        if bstats.blocks == 0 && next > 0 {
            bstats.offset = next;
        }
        bstats.entries += self.block_writer.entries;
        bstats.restarts += self.block_writer.restarts.len();
        bstats.blocks += 1;
        self.stats.blocks += 1;

        // If this is the first block we're writing to the table then we need to
        // also write the reftable header.
        if self.next == 0 {
            let (header, len) = self.header();
            self.block_writer.block[..len].copy_from_slice(&header[..len]);
        }

        let block = std::mem::take(&mut self.block_writer.block);
        let ret = self.padded_write(&block[..raw_bytes], padding);
        self.block_writer.block = block;
        ret?;

        // Add an index record for every block that we're writing. If we end up
        // having more than a threshold of index records we will end up writing
        // an index section in `finish_section()`. Each index record contains
        // the last record key of the block it is indexing as well as the offset
        // of that block.
        //
        // Note that this also applies when flushing index blocks, in which case
        // we will end up with a multi-level index.
        self.index.push(IndexRecord { offset: self.next, last_key: self.block_writer.last_key.clone() });

        self.next += (padding + raw_bytes) as u64;
        self.block_writer_active = false;

        Ok(())
    }

    /// Finishes a block, and writes it to storage.
    fn flush_block(&mut self) -> Result<()> {
        if !self.block_writer_active || self.block_writer.entries == 0 {
            return Ok(());
        }
        self.flush_nonempty_block()
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    /// There is room for both records, which this shows.
    fn not_reached<'a: 'a>(_: &mut Writer<'a>) -> Result<()> {
        panic!("the block is full")
    }

    /// Two records after another in one block, with any keys.
    #[kani::proof]
    #[kani::stub(Writer::flush_nonempty_block, not_reached)]
    #[kani::unwind(6)]
    fn o11_second_key_is_greater_or_refused() {
        let mut out = Vec::new();
        let mut w = Writer {
            out: &mut out,
            pending_padding: 0,
            last_key: Vec::with_capacity(2),
            scratch: Vec::with_capacity(2),
            next: 0,
            min_update_index: 0,
            max_update_index: 0,
            opts: WriteOptions { block_size: 64, ..WriteOptions::default() },
            hash_id: Hash::Sha1,
            block_writer: BlockWriter::for_proofs(BLOCK_TYPE_INDEX, 64),
            block_writer_active: true,
            closed: false,
            index: Vec::new(),
            obj_index_tree: Tree::default(),
            stats: Stats::default(),
        };
        let (a, b): ([u8; 2], [u8; 2]) = (kani::any(), kani::any());
        assert!(w.add_record(&IndexRecord { offset: 0, last_key: a.to_vec() }).is_ok(), "the first one");
        let i = kani::any_where(|&i| i < 64);
        let before = w.block_writer.state(i);
        let got = w.add_record(&IndexRecord { offset: 0, last_key: b.to_vec() });
        assert!(got.is_ok() == (a < b), "a greater key");
        assert!(got.is_ok() || got == Err(Error::Api) && w.block_writer.entries == 1, "refused");
        assert!(got.is_ok() || w.block_writer.state(i) == before, "the block stays");
        kani::cover!(got.is_ok(), "taken");
        kani::cover!(got.is_err(), "refused");
        kani::cover!(true, "the end is reached");
    }
}
