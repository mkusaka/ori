//! IEOT blocks are independently readable, including the first v4 path of
//! each block. EOIE authenticates the extension headers, not their contents.
pub(super) mod block;
pub(super) mod raw;
mod records;
mod table;
use super::{
    Index,
    decode::{bad, take, word},
};
use fori_core::{FileDigest, HashKind, Result};

impl<H: HashKind> Index<H> {
    pub(super) fn blocks(&self) -> Result<Vec<usize>> {
        let Some(data) = self.extension(b"IEOT") else { return Ok(Vec::new()) };
        table::read(data, self.len(), |i, offset| self.layout.rows.get(i).is_some_and(|s| s.offset as usize == offset))
            .ok_or_else(bad)
    }
    pub(super) fn eoie(out: &mut Vec<u8>, start: usize, end: usize) -> Result<()> {
        let mut extensions = out.get(end..).ok_or_else(bad)?;
        let mut digest = H::File::default();
        while !extensions.is_empty() {
            let mut hdr = take(&mut extensions, 8)?;
            digest.update(hdr);
            take(&mut hdr, 4)?;
            take(&mut extensions, word(&mut hdr)? as usize)?;
        }
        let offset = u32::try_from(end.checked_sub(start).ok_or_else(bad)?).map_err(|_| bad())?;
        out.extend_from_slice(b"EOIE");
        out.extend_from_slice(&((H::LEN + 4) as u32).to_be_bytes());
        out.extend_from_slice(&offset.to_be_bytes());
        out.extend_from_slice(digest.finish().as_bytes());
        Ok(())
    }
}

pub(super) struct Blocks {
    width: usize,
    entries: usize,
    records: Vec<u8>,
}
impl Blocks {
    pub(super) fn new(entries: usize, count: usize) -> Self {
        Self { width: block::width(entries, count), entries, records: Vec::new() }
    }
    /// Return the next run length and whether its first name must be complete.
    pub(super) fn run(&mut self, first: usize, len: usize, offset: usize) -> Result<(usize, bool)> {
        records::run(&mut self.records, self.width, self.entries, first, len, offset).ok_or_else(bad)
    }
    pub(super) fn write(self, out: &mut Vec<u8>) -> Result<()> {
        records::write(&self.records, out).ok_or_else(bad)
    }
}
