//! IEOT blocks are independently readable, including the first v4 path of
//! each block. EOIE authenticates the extension headers, not their contents.
pub(super) mod block;
pub(super) mod raw;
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
        let (len, restart) = block::run(self.width, first, len);
        if restart {
            let nr = block::rows(self.width, self.entries, first).ok_or_else(bad)?;
            for v in [offset, nr] {
                self.records.extend_from_slice(&u32::try_from(v).map_err(|_| bad())?.to_be_bytes());
            }
        }
        Ok((len, restart))
    }
    pub(super) fn write(self, out: &mut Vec<u8>) -> Result<()> {
        if !self.records.is_empty() {
            let size = u32::try_from(self.records.len()).ok().and_then(|n| n.checked_add(4)).ok_or_else(bad)?;
            out.extend_from_slice(b"IEOT");
            out.extend_from_slice(&size.to_be_bytes());
            out.extend_from_slice(&1u32.to_be_bytes());
            out.extend_from_slice(&self.records);
        }
        Ok(())
    }
}
