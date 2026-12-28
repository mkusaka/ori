//! IEOT blocks are independently readable, including the first v4 path of
//! each block. EOIE authenticates the extension headers, not their contents.
use super::{
    Index,
    decode::{bad, take, word},
};
use fori_core::{FileDigest, HashKind, Result};

impl<H: HashKind> Index<H> {
    pub(super) fn blocks(&self) -> Result<Vec<usize>> {
        let Some(mut data) = self.extension(b"IEOT") else { return Ok(Vec::new()) };
        if word(&mut data)? != 1 || data.is_empty() || !data.len().is_multiple_of(8) {
            return Err(bad());
        }
        let mut blocks = Vec::new();
        let mut pos = 0usize;
        while !data.is_empty() {
            let offset = word(&mut data)? as usize;
            let n = word(&mut data)? as usize;
            if n == 0 || offset != self.offset(pos)? {
                return Err(bad());
            }
            blocks.push(pos);
            pos = pos.checked_add(n).ok_or_else(bad)?;
        }
        if pos != self.len() {
            return Err(bad());
        }
        Ok(blocks)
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
        let count = count.min(entries);
        Self { width: if count > 1 { entries.div_ceil(count) } else { 0 }, entries, records: Vec::new() }
    }
    /// Return the next run length and whether its first name must be complete.
    pub(super) fn run(&mut self, first: usize, len: usize, offset: usize) -> Result<(usize, bool)> {
        if self.width == 0 {
            return Ok((len, false));
        }
        let within = first % self.width;
        if within == 0 {
            let nr = self.width.min(self.entries.checked_sub(first).ok_or_else(bad)?);
            for v in [offset, nr] {
                self.records.extend_from_slice(&u32::try_from(v).map_err(|_| bad())?.to_be_bytes());
            }
        }
        Ok((len.min(self.width - within), within == 0))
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
