// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

//! Sources of table data. Ported from blocksource.c and reftable-blocksource.h.

use super::error::{Error, Result};
use super::system::{self, Mmap};
use std::rc::Rc;

enum Inner {
    Buf(Vec<u8>),
    File(Mmap),
}

/// A seekable readable file. Closed when the last reference, including those
/// held by [`BlockData`], goes away.
#[derive(Clone)]
pub struct BlockSource(Rc<Inner>);

/// A contiguous segment of bytes read from a source.
#[derive(Clone, Default)]
pub enum BlockData {
    #[default]
    Empty,
    /// Part of a mapped file.
    Mapped {
        source: BlockSource,
        off: usize,
        len: usize,
    },
    Owned(Vec<u8>),
}

impl BlockData {
    pub fn as_slice(&self) -> &[u8] {
        match self {
            BlockData::Empty => &[],
            BlockData::Mapped { source, off, len } => &source.bytes()[*off..*off + *len],
            BlockData::Owned(v) => v,
        }
    }
}

impl BlockSource {
    /// `block_source_from_buf()`: an in-memory source.
    pub fn from_buf(buf: Vec<u8>) -> BlockSource {
        BlockSource(Rc::new(Inner::Buf(buf)))
    }

    /// `reftable_block_source_from_file()`.
    pub fn from_file(name: &[u8]) -> Result<BlockSource> {
        system::mmap_file(name).map(|m| BlockSource(Rc::new(Inner::File(m))))
    }

    fn bytes(&self) -> &[u8] {
        match &*self.0 {
            Inner::Buf(v) => v,
            Inner::File(m) => m.as_slice(),
        }
    }

    /// The total length of the underlying resource.
    pub fn size(&self) -> u64 {
        self.bytes().len() as u64
    }

    /// Reads a block of length `size` at `off`. As in C, in-memory sources hand
    /// out copies.
    pub fn read_data(&self, off: u64, size: u32) -> Result<BlockData> {
        let off = usize::try_from(off).map_err(|_| Error::Io)?;
        let len = size as usize;
        let end = off.checked_add(len).ok_or(Error::Io)?;
        let bytes = self.bytes().get(off..end).ok_or(Error::Io)?;
        Ok(match &*self.0 {
            Inner::Buf(_) => BlockData::Owned(bytes.to_vec()),
            Inner::File(_) => BlockData::Mapped { source: self.clone(), off, len },
        })
    }
}
