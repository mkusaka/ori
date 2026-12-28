// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

//! Reading and writing blocks. Ported from block.c, block.h and
//! reftable-block.h.

use super::basics::{binsearch, get_be16, get_be24, put_be16, put_be24, try_zeroed};
use super::blocksource::{BlockData, BlockSource};
use super::constants::*;
use super::error::{Error, Result};
use super::iter::{IterOps, RecordIterator};
use super::record::*;
use super::system::{Deflate, Inflate};

/// Size of the file header, depending on the format version.
pub const fn header_size(version: u8) -> usize {
    if version == 1 { 24 } else { 28 }
}

/// Size of the file footer, depending on the format version.
pub const fn footer_size(version: u8) -> usize {
    if version == 1 { 68 } else { 72 }
}

/// Writes reftable blocks. The writer is reused across blocks to minimize
/// allocation overhead. Unlike in C, it owns the block it writes to.
#[derive(Default)]
pub struct BlockWriter {
    zstream: Option<Deflate>,
    compressed: Vec<u8>,

    pub(super) block: Vec<u8>,

    /// Offset of the global header. Nonzero in the first block only.
    header_off: usize,

    /// How often to restart keys.
    pub(super) restart_interval: u16,
    hash_size: usize,

    /// Offset of the next byte to write.
    next: usize,
    pub(super) restarts: Vec<u32>,

    pub(super) last_key: Vec<u8>,
    /// Scratch buffer used to avoid allocations.
    scratch: Vec<u8>,
    pub(super) entries: usize,
}

impl BlockWriter {
    /// Initializes the writer to write `typ` entries.
    pub fn init(&mut self, typ: u8, block_size: usize, header_off: usize, hash_size: usize) -> Result<()> {
        // C relies on its callers for this.
        if block_size < header_off + 4 + 2 {
            return Err(Error::Api);
        }
        self.block.resize(block_size, 0);
        self.hash_size = hash_size;
        self.header_off = header_off;
        self.block[header_off] = typ;
        self.next = header_off + 4;
        self.restart_interval = 16;
        self.entries = 0;
        self.restarts.clear();
        self.last_key.clear();
        if self.zstream.is_none() {
            self.zstream = Some(Deflate::new()?);
        }
        Ok(())
    }

    /// Returns the block type (e.g. 'r' for ref records).
    pub fn typ(&self) -> u8 {
        self.block[self.header_off]
    }

    fn register_restart(&mut self, n: usize, mut is_restart: bool) -> Result<()> {
        let mut rlen = self.restarts.len();
        if rlen >= MAX_RESTARTS {
            is_restart = false;
        }
        if is_restart {
            rlen += 1;
        }
        if 2 + 3 * rlen + n > self.block.len() - self.next {
            return Err(Error::EntryTooBig);
        }
        if is_restart {
            self.restarts.push(self.next as u32);
        }

        self.next += n;

        self.last_key.clone_from(&self.scratch);
        self.entries += 1;
        Ok(())
    }

    /// Attempts to append the record.
    pub fn add(&mut self, rec: &dyn EncodeRecord) -> Result<()> {
        rec.key(&mut self.scratch);
        if self.scratch.is_empty() {
            return Err(Error::Api);
        }

        let last: &[u8] = if self.entries.is_multiple_of(self.restart_interval.into()) { &[] } else { &self.last_key };
        let out = &mut self.block[self.next..];
        let (mut n, is_restart) = encode_key(out, last, &self.scratch, rec.val_type())?;
        n += rec.encode(&mut out[n..], self.hash_size)?;

        self.register_restart(n, is_restart)
    }

    /// Appends the key restarts, and compresses the block if necessary. Returns
    /// the size of the block.
    pub fn finish(&mut self) -> Result<usize> {
        for &off in &self.restarts {
            put_be24(&mut self.block[self.next..], off);
            self.next += 3;
        }

        put_be16(&mut self.block[self.next..], self.restarts.len() as u16);
        self.next += 2;
        put_be24(&mut self.block[1 + self.header_off..], self.next as u32);

        // Log records are stored zlib-compressed. Note that the compression
        // also spans over the restart points we have just written.
        if self.typ() == BLOCK_TYPE_LOG {
            let block_header_skip = 4 + self.header_off;
            let zstream = self.zstream.as_mut().ok_or(Error::Api)?;
            zstream.compress(&self.block[block_header_skip..self.next], &mut self.compressed)?;

            // Overwrite the uncompressed data we have already written and
            // adjust `next` to point right after the compressed data.
            //
            // Refuse what does not fit into the block.
            self.next = block_header_skip + self.compressed.len();
            self.block
                .get_mut(block_header_skip..self.next)
                .ok_or(Error::EntryTooBig)?
                .copy_from_slice(&self.compressed);
        }

        Ok(self.next)
    }
}

/// A block, part of a reftable. Contains records as well as some metadata
/// describing them.
#[derive(Default)]
pub struct Block {
    /// Offset of the block header; nonzero for the first block in a reftable.
    pub header_off: usize,

    /// The memory block; for log blocks, the uncompressed data.
    pub block_data: BlockData,
    hash_size: usize,

    zstream: Option<Inflate>,

    /// Restart point data. Restart points are located after the block's record
    /// data.
    pub restart_count: u16,
    pub restart_off: usize,

    /// Size of the data in the file. For log blocks, this is the compressed
    /// size.
    pub full_block_size: u32,
    pub block_type: u8,
}

fn read_block(source: &BlockSource, off: u64, mut sz: u32) -> Result<BlockData> {
    let size = source.size();
    if off >= size {
        return Ok(BlockData::Empty);
    }
    if off + u64::from(sz) > size {
        sz = (size - off) as u32;
    }
    source.read_data(off, sz)
}

impl Block {
    /// Initializes a block from the given block source. Returns false if the
    /// block is not of the wanted type.
    pub fn init(
        &mut self,
        source: &BlockSource,
        offset: u32,
        header_size: usize,
        table_block_size: u32,
        hash_size: usize,
        want_type: u8,
    ) -> Result<bool> {
        let ret = self.init_1(source, offset, header_size, table_block_size, hash_size, want_type);
        if ret.is_err() {
            self.release();
        }
        ret
    }

    fn init_1(
        &mut self,
        source: &BlockSource,
        offset: u32,
        header_size: usize,
        table_block_size: u32,
        hash_size: usize,
        want_type: u8,
    ) -> Result<bool> {
        let guess_block_size = if table_block_size != 0 { table_block_size } else { DEFAULT_BLOCK_SIZE };
        let mut full_block_size = table_block_size;
        let offset = u64::from(offset);

        let mut data = read_block(source, offset, guess_block_size)?;

        let block_type = *data.as_slice().get(header_size).ok_or(Error::Format)?;
        if !is_block_type(block_type) {
            return Err(Error::Format);
        }
        if want_type != BLOCK_TYPE_ANY && block_type != want_type {
            return Ok(false);
        }

        let block_size_u32 = get_be24(&data.as_slice()[header_size + 1..])?;
        let block_size = block_size_u32 as usize;
        if block_size_u32 > guess_block_size {
            data = read_block(source, offset, block_size_u32)?;
        }

        // Verify that the block size covers at least the table header, block
        // header and the 2 byte restart counter.
        if block_size < header_size + 4 + 2 {
            return Err(Error::Format);
        }

        if block_type == BLOCK_TYPE_LOG {
            let block_header_skip = 4 + header_size;
            let (header, src) = data.as_slice().split_at_checked(block_header_skip).ok_or(Error::Format)?;

            // Log blocks specify the *uncompressed* size in their header.
            let mut uncompressed = match std::mem::take(&mut self.block_data) {
                BlockData::Owned(mut v) if v.capacity() >= block_size => {
                    v.resize(block_size, 0);
                    v
                }
                _ => try_zeroed(block_size)?,
            };

            // Copy over the block header verbatim. It's not compressed.
            let (dst_header, dst) = uncompressed.split_at_mut(block_header_skip);
            dst_header.copy_from_slice(header);

            if self.zstream.is_none() {
                self.zstream = Some(Inflate::new()?);
            }
            let zstream = self.zstream.as_mut().ok_or(Error::Zlib)?;
            let (consumed, produced) = zstream.inflate(src, dst)?;
            if produced + block_header_skip != block_size {
                return Err(Error::Format);
            }

            // We're done with the input data.
            full_block_size = (block_header_skip + consumed) as u32;
            data = BlockData::Owned(uncompressed);
        } else if full_block_size == 0 {
            full_block_size = block_size_u32;
        } else if block_size_u32 < full_block_size && data.as_slice().get(block_size).is_some_and(|&c| c != 0) {
            // If the block is smaller than the full block size, it is padded
            // (data followed by '\0') or the next block is unaligned.
            full_block_size = block_size_u32;
        }

        // Ensure that we have sufficient data available now to satisfy the
        // claimed block size.
        let bytes = data.as_slice();
        if block_size > bytes.len() {
            return Err(Error::Format);
        }

        let restart_count = get_be16(&bytes[block_size - 2..])?;
        let restart_off = (block_size - 2)
            .checked_sub(3 * usize::from(restart_count))
            .filter(|&off| off >= header_size + 4)
            .ok_or(Error::Format)?;

        self.block_data = data;
        self.block_type = block_type;
        self.hash_size = hash_size;
        self.restart_off = restart_off;
        self.full_block_size = full_block_size;
        self.header_off = header_size;
        self.restart_count = restart_count;
        Ok(true)
    }

    /// Releases all resources and resets the block.
    pub fn release(&mut self) {
        *self = Block::default();
    }

    /// Returns the block type (e.g. 'r' for refs).
    pub fn typ(&self) -> u8 {
        self.block_type
    }

    /// The part of the block with records, from `off` on.
    fn records_from(&self, off: usize) -> Option<&[u8]> {
        self.block_data.as_slice().get(off..self.restart_off)
    }

    /// Decodes the first key in the block.
    pub fn first_key(&self, key: &mut Vec<u8>) -> Result<()> {
        key.clear();
        decode_key(key, self.records_from(self.header_off + 4).ok_or(Error::Format)?)?;
        if key.is_empty() {
            return Err(Error::Format);
        }
        Ok(())
    }

    fn restart_offset(&self, idx: usize) -> Result<usize> {
        let p = self.block_data.as_slice().get(self.restart_off + 3 * idx..).ok_or(Error::Format)?;
        Ok(get_be24(p)? as usize)
    }

    fn restart_needle_less(&self, idx: usize, needle: &[u8]) -> Result<bool> {
        // The restart offset must point to a record, which is stored before the
        // restart table. Verify that this is the case.
        let off = self.restart_offset(idx)?;
        let buf = self.records_from(off).filter(|b| !b.is_empty()).ok_or(Error::Format)?;

        // Records at restart points are stored without prefix compression, so
        // there is no need to fully decode the record key here. This removes
        // the need for allocating memory.
        let k = decode_keylen(buf).map_err(|_| Error::Format)?;
        if k.prefix_len != 0 {
            return Err(Error::Format);
        }
        let suffix_len = usize::try_from(k.suffix_len).map_err(|_| Error::Format)?;
        let key = buf[k.consumed..].get(..suffix_len).ok_or(Error::Format)?;

        Ok(needle < key)
    }

    /// `reftable_block_init_iterator()`: a generic record iterator.
    pub fn iterator(&self) -> RecordIterator<'_> {
        let mut bi = BlockIter::default();
        bi.seek_start(self);
        RecordIterator::new(BlockRecordIter { block: self, bi })
    }
}

/// Iterator for records contained in a single block, which is passed to each
/// call.
#[derive(Default)]
pub struct BlockIter {
    /// Offset within the block of the next entry to read.
    next_off: usize,
    /// Key for the last entry we read.
    last_key: Vec<u8>,
}

impl BlockIter {
    /// Positions the iterator at the first record of the block.
    pub fn seek_start(&mut self, block: &Block) {
        self.last_key.clear();
        self.next_off = block.header_off + 4;
    }

    pub fn reset(&mut self) {
        self.last_key.clear();
        self.next_off = 0;
    }

    /// Reads the next record. Returns false at the end of the block.
    pub fn next(&mut self, block: &Block, rec: &mut Record) -> Result<bool> {
        self.next_with(block, |key, extra, src, hash_size| rec.decode(key, extra, src, hash_size))
    }

    /// The step itself; `decode` reads the record for a key, and returns the number of its bytes.
    fn next_with(
        &mut self,
        block: &Block,
        decode: impl FnOnce(&[u8], u8, &[u8], usize) -> Result<usize>,
    ) -> Result<bool> {
        if self.next_off >= block.restart_off {
            return Ok(false);
        }
        let buf = block.records_from(self.next_off).ok_or(Error::Format)?;

        let (mut n, extra) = decode_key(&mut self.last_key, buf).map_err(|_| Error::General)?;
        if self.last_key.is_empty() {
            return Err(Error::Format);
        }
        n += decode(&self.last_key, extra, &buf[n..], block.hash_size).map_err(|_| Error::General)?;

        self.next_off += n;
        Ok(true)
    }

    /// Positions the iterator at the desired record key. It is not an error in
    /// case the record cannot be found. If so, a subsequent call to `next()`
    /// will yield the record after it, or the end of the block.
    pub fn seek_key(&mut self, block: &Block, want: &[u8]) -> Result<()> {
        let mut rec = Record::new(block.typ())?;

        // Perform a binary search over the block's restart points, which avoids
        // doing a linear scan over the whole block. Like this, we identify the
        // section of the block that should contain our key.
        //
        // Note that we explicitly search for the first restart point _greater_
        // than the sought-after record, not _greater or equal_ to it. In case
        // the sought-after record is located directly at the restart point we
        // would otherwise start doing the linear search at the preceding
        // restart point. While that works alright, we would end up scanning too
        // many records.
        let i = binsearch(block.restart_count.into(), |idx| block.restart_needle_less(idx, want))?;

        // Now there are multiple cases:
        //
        //   - `i == 0`: The wanted record is smaller than the record found at
        //     the first restart point. As the first restart point is the first
        //     record in the block, our wanted record cannot be located in this
        //     block at all. We still need to position the iterator so that the
        //     next call to `next()` will yield an end-of-iterator signal.
        //
        //   - `i == restart_count`: The wanted record was not found at any of
        //     the restart points. As there is no restart point at the end of
        //     the section the record may thus be contained in the last block.
        //
        //   - `i > 0`: The wanted record must be contained in the section
        //     before the found restart point. We thus do a linear search
        //     starting from the preceding restart point.
        self.next_off = if i > 0 { block.restart_offset(i - 1)? } else { block.header_off + 4 };

        // We're looking for the last entry less than the wanted key so that the
        // next call to `next()` would yield the wanted record. We thus don't
        // want to position our iterator at the sought after record, but one
        // before. To do so, we have to go one entry too far and then back up.
        loop {
            let prev_off = self.next_off;

            if !self.next(block, &mut rec)? {
                self.next_off = prev_off;
                return Ok(());
            }

            rec.key(&mut self.last_key);

            // Check whether the current key is greater or equal to the
            // sought-after key. In case it is greater we know that the record
            // does not exist in the block and can thus abort early. In case it
            // is equal to the sought-after key we have found the desired
            // record.
            //
            // Note that we store the next record's key directly in `last_key`
            // without restoring the key of the preceding record in case we need
            // to go one record back. This is safe to do as `next()` would
            // return the ref whose key is equal to `last_key` now, and
            // naturally all keys share a prefix with themselves.
            if *self.last_key >= *want {
                self.next_off = prev_off;
                return Ok(());
            }
        }
    }
}

struct BlockRecordIter<'a> {
    block: &'a Block,
    bi: BlockIter,
}

impl IterOps for BlockRecordIter<'_> {
    fn seek(&mut self, want: &Record) -> Result<bool> {
        if self.block.block_type != want.typ() {
            return Err(Error::Api);
        }
        let mut key = Vec::new();
        want.key(&mut key);
        self.bi.seek_key(self.block, &key)?;
        Ok(true)
    }

    fn next(&mut self, rec: &mut Record) -> Result<bool> {
        self.bi.next(self.block, rec)
    }
}

#[cfg(kani)]
mod proofs {
    use super::super::record::{IndexRecord, RefRecord};
    use super::*;

    const ROOM: usize = 12;

    /// What `init()` promises: the records lie behind the header, and the restart points and their number behind the records.
    fn is_sound(block: &Block) -> bool {
        block.header_off + 4 <= block.restart_off
            && block.restart_off + 3 * usize::from(block.restart_count) + 2 <= block.block_data.as_slice().len()
    }

    /// Blocks of the log are read like the others once zlib has unpacked them (T4).
    #[kani::proof]
    #[kani::unwind(8)]
    fn e23_block_init_is_total() {
        let bytes: [u8; ROOM] = kani::any();
        kani::assume(bytes[0] != BLOCK_TYPE_LOG);
        let mut buf = Vec::with_capacity(ROOM);
        buf.extend_from_slice(&bytes);
        let source = BlockSource::from_buf(buf);
        let mut block = Block::default();
        let got = block.init(&source, 0, 0, ROOM as u32, 4, BLOCK_TYPE_ANY);
        if let Ok(found) = got {
            assert!(found && is_sound(&block), "a sound block");
        }
        kani::cover!(got.is_ok() && block.restart_count == 2, "a block");
        kani::cover!(got.is_err(), "refused");
        kani::cover!(true, "the end is reached");
    }

    /// Any sound block.
    fn any_block(typ: u8) -> Block {
        let bytes: [u8; ROOM] = kani::any();
        let mut buf = Vec::with_capacity(ROOM);
        buf.extend_from_slice(&bytes);
        let block = Block {
            block_data: BlockData::Owned(buf),
            block_type: typ,
            hash_size: 2,
            restart_off: kani::any_where(|&off| off <= ROOM),
            restart_count: kani::any_where(|&count| count <= 4),
            ..Block::default()
        };
        kani::assume(is_sound(&block));
        block
    }

    /// One step from any position, within the block or not, behind any key of `KEY` bytes. With this all sequences of steps stay in the
    /// block and end. Only what lies between the position and the end of the records counts, so that the end can stay where it is.
    fn next<const KEY: usize>(typ: u8, decode: impl FnOnce(&[u8], u8, &[u8], usize) -> Result<usize>) {
        let bytes: [u8; ROOM] = kani::any();
        let mut buf = Vec::with_capacity(ROOM);
        buf.extend_from_slice(&bytes);
        let block = Block {
            block_data: BlockData::Owned(buf),
            block_type: typ,
            hash_size: 2,
            restart_off: ROOM - 2,
            restart_count: 0,
            ..Block::default()
        };
        assert!(is_sound(&block), "a sound block");
        let key: [u8; KEY] = kani::any();
        let mut last_key = Vec::with_capacity(32);
        last_key.extend_from_slice(&key);
        let next_off: usize = kani::any();
        let mut it = BlockIter { next_off, last_key };
        let got = it.next_with(&block, decode);
        if matches!(got, Ok(true)) {
            assert!(it.next_off > next_off && it.next_off <= block.restart_off, "it goes on within the block");
        } else {
            assert!(it.next_off == next_off, "it stays");
        }
        kani::cover!(matches!(got, Ok(true)), "a record");
        kani::cover!(got.is_err(), "refused");
    }

    #[kani::proof]
    #[kani::unwind(14)]
    fn e23_block_next_of_index_first() {
        next::<0>(BLOCK_TYPE_INDEX, |key, _, src, _| IndexRecord::default().decode(key, src));
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(14)]
    fn e23_block_next_of_index_behind_1_byte() {
        next::<1>(BLOCK_TYPE_INDEX, |key, _, src, _| IndexRecord::default().decode(key, src));
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(14)]
    fn e23_block_next_of_index_behind_2_bytes() {
        next::<2>(BLOCK_TYPE_INDEX, |key, _, src, _| IndexRecord::default().decode(key, src));
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(14)]
    fn e23_block_next_of_refs_first() {
        next::<0>(BLOCK_TYPE_REF, |key, extra, src, hash_size| RefRecord::default().decode(key, extra, src, hash_size));
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(14)]
    fn e23_block_next_of_refs_behind_1_byte() {
        next::<1>(BLOCK_TYPE_REF, |key, extra, src, hash_size| RefRecord::default().decode(key, extra, src, hash_size));
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(14)]
    fn e23_block_next_of_refs_behind_2_bytes() {
        next::<2>(BLOCK_TYPE_REF, |key, extra, src, hash_size| RefRecord::default().decode(key, extra, src, hash_size));
        kani::cover!(true, "the end is reached");
    }

    /// The step of the search over the restart points, with any key.
    #[kani::proof]
    #[kani::unwind(14)]
    fn e23_block_restart_points_are_total() {
        let block = any_block(BLOCK_TYPE_INDEX);
        let idx: usize = kani::any_where(|&idx| idx < usize::from(block.restart_count));
        assert!(block.restart_offset(idx).is_ok(), "the restart point is in the block");
        let want: [u8; 2] = kani::any();
        let got = block.restart_needle_less(idx, &want);
        kani::cover!(matches!(got, Ok(true)), "less");
        kani::cover!(got.is_err(), "refused");
        kani::cover!(true, "the end is reached");
    }
}
