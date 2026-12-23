//! Files that consist of chunks with a table of contents. Ported from
//! chunk-format.c.

use crate::bswap::{get_be32, get_be64};
use crate::csum_file::Hashfile;
use crate::hash::HashAlgo;
use crate::repository::the_repository;
use crate::trace2;
use std::ops::Range;

pub const CHUNK_TOC_ENTRY_SIZE: usize = 4 + 8;

/// Writes one chunk; nonzero reports an error.
pub type ChunkWriteFn<D> = fn(&mut Hashfile, &mut D) -> i32;

/// `struct chunkfile` for writing. The callbacks share `D`.
pub struct ChunkWriter<D> {
    chunks: Vec<(u32, u64, ChunkWriteFn<D>)>,
}

impl<D> Default for ChunkWriter<D> {
    fn default() -> Self {
        ChunkWriter { chunks: Vec::new() }
    }
}

impl<D> ChunkWriter<D> {
    /// `add_chunk()`: `size` is the number of bytes that `write` will write.
    pub fn add(&mut self, id: u32, size: u64, write: ChunkWriteFn<D>) {
        self.chunks.push((id, size, write));
    }

    /// `get_num_chunks()`
    pub fn len(&self) -> usize {
        self.chunks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }

    /// `write_chunkfile()`: writes the table of contents and all chunks.
    pub fn write(&self, f: &mut Hashfile, data: &mut D) -> i32 {
        let r = Some(the_repository());
        trace2::region_enter("chunkfile", "write", r);
        // Add the table of contents to the current offset
        let mut cur_offset = f.total() + ((self.chunks.len() + 1) * CHUNK_TOC_ENTRY_SIZE) as u64;
        for &(id, size, _) in &self.chunks {
            f.write_be32(id);
            f.write_be64(cur_offset);
            cur_offset += size;
        }
        // Trailing entry marks the end of the chunks
        f.write_be32(0);
        f.write_be64(cur_offset);

        for &(id, size, write) in &self.chunks {
            let start_offset = f.total();
            let result = write(f, data);
            if result != 0 {
                trace2::region_leave("chunkfile", "write", r);
                return result;
            }
            let written = f.total() - start_offset;
            if written != size {
                BUG!("expected to write {} bytes to chunk {:x}, but wrote {} instead", size, id, written);
            }
        }
        trace2::region_leave("chunkfile", "write", r);
        0
    }
}

/// `struct chunkfile` for reading: where the chunks are in the file.
pub struct ChunkFile {
    chunks: Vec<(u32, Range<usize>)>,
}

impl ChunkFile {
    /// `read_table_of_contents()`: checks that all chunks are within the file,
    /// before its trailing hash.
    pub fn read_table_of_contents(
        mfile: &[u8],
        algo: HashAlgo,
        toc_offset: usize,
        toc_length: usize,
        expected_alignment: u64,
    ) -> Option<ChunkFile> {
        let mut chunks: Vec<(u32, Range<usize>)> = Vec::new();
        let end = mfile.len().saturating_sub(algo.rawsz()) as u64;
        // C reads past the end of a file that is cut off, which is the rest of
        // a page of zeroes in most cases.
        let entry = |toc: usize| {
            let mut entry = [0; CHUNK_TOC_ENTRY_SIZE];
            let found = mfile.get(toc..).unwrap_or_default();
            let len = found.len().min(entry.len());
            entry[..len].copy_from_slice(&found[..len]);
            (get_be32(&entry, 0), get_be64(&entry, 4))
        };
        let mut toc = toc_offset;
        for _ in 0..toc_length {
            let (chunk_id, chunk_offset) = entry(toc);
            if chunk_id == 0 {
                error!("terminating chunk id appears earlier than expected");
                return None;
            }
            if !chunk_offset.is_multiple_of(expected_alignment) {
                error!("chunk id {:x} not {}-byte aligned", chunk_id, expected_alignment);
                return None;
            }
            toc += CHUNK_TOC_ENTRY_SIZE;
            let next_chunk_offset = entry(toc).1;
            if next_chunk_offset < chunk_offset || next_chunk_offset > end {
                error!("improper chunk offset(s) {:x} and {:x}", chunk_offset, next_chunk_offset);
                return None;
            }
            if chunks.iter().any(|(id, _)| *id == chunk_id) {
                error!("duplicate chunk ID {:x} found", chunk_id);
                return None;
            }
            chunks.push((chunk_id, chunk_offset as usize..next_chunk_offset as usize));
        }
        let chunk_id = entry(toc).0;
        if chunk_id != 0 {
            error!("final chunk has non-zero id {:x}", chunk_id);
            return None;
        }
        Some(ChunkFile { chunks })
    }

    /// `pair_chunk()` and `read_chunk()`: the range of a chunk if it exists.
    pub fn chunk(&self, chunk_id: u32) -> Option<Range<usize>> {
        self.chunks.iter().find(|(id, _)| *id == chunk_id).map(|(_, range)| range.clone())
    }
}

/// `oid_version()`: the number of the hash algorithm in chunk-based files.
pub fn oid_version(algo: HashAlgo) -> u8 {
    algo as u8
}
