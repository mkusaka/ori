//! Streaming sidecars for a spilled catalog. The records are replayable in
//! ID order. Split the reverse permutation into fixed-size blocks rather
//! than keeping four bytes of RAM for every object in an unbounded input.
use super::{Run, failure, invalid};
use fori_core::{FileDigest, FileMode, HashKind, Id, Result, TempFile};
use std::io::{BufWriter, Write};
use std::path::Path;

struct Sidecar<H: HashKind> {
    writer: BufWriter<TempFile>,
    hash: H::File,
}
impl<H: HashKind> Sidecar<H> {
    fn new(dir: &Path) -> Result<Self> {
        let file = TempFile::new(dir, FileMode::ReadOnly)?;
        Ok(Self { writer: BufWriter::with_capacity(65536, file), hash: Default::default() })
    }
    fn push(&mut self, bytes: &[u8]) -> Result<()> {
        self.writer.write_all(bytes).map_err(failure)?;
        self.hash.update(bytes);
        Ok(())
    }
    fn finish(mut self, checksum: Id<H>) -> Result<TempFile> {
        self.push(checksum.as_bytes())?;
        self.writer.write_all(self.hash.finish().as_bytes()).map_err(failure)?;
        self.writer.into_inner().map_err(|e| failure(e.into_error()))
    }
}
impl Run {
    pub(super) fn index<H: HashKind>(
        &mut self,
        dir: &Path,
        checksum: Id<H>,
        mut v1: bool,
        limit: u64,
    ) -> Result<TempFile> {
        let mut buckets = [0u32; 256];
        for record in self.iter()? {
            let record = record?;
            let bucket = usize::from(*record.0.first().ok_or_else(invalid)?);
            let n = buckets.get_mut(bucket).ok_or_else(invalid)?;
            *n = n.checked_add(1).ok_or_else(invalid)?;
            v1 &= record.slot()?.offset <= limit;
        }
        let mut output = Sidecar::<H>::new(dir)?;
        if !v1 {
            output.push(b"\xfftOc\0\0\0\x02")?;
        }
        let mut total = 0u32;
        for count in buckets {
            total = total.checked_add(count).ok_or_else(invalid)?;
            output.push(&total.to_be_bytes())?;
        }
        for row in self.iter()? {
            let row = row?;
            if v1 {
                output.push(&(row.slot()?.offset as u32).to_be_bytes())?;
            }
            output.push(row.id::<H>()?.as_bytes())?;
        }
        if !v1 {
            for row in self.iter()? {
                output.push(&row?.slot()?.crc.to_be_bytes())?;
            }
            let mut large = 0u32;
            for row in self.iter()? {
                let offset = row?.slot()?.offset;
                let word = if offset <= limit {
                    offset as u32
                } else {
                    if large >= 0x8000_0000 {
                        return Err(invalid());
                    }
                    let word = large | 0x8000_0000;
                    large += 1;
                    word
                };
                output.push(&word.to_be_bytes())?;
            }
            if large != 0 {
                for row in self.iter()? {
                    let offset = row?.slot()?.offset;
                    if offset > limit {
                        output.push(&offset.to_be_bytes())?;
                    }
                }
            }
        }
        output.finish(checksum)
    }
    pub(super) fn reverse<H: HashKind>(&mut self, dir: &Path, checksum: Id<H>) -> Result<TempFile> {
        let mut output = Sidecar::<H>::new(dir)?;
        output.push(b"RIDX\0\0\0\x01")?;
        output.push(&(if H::LEN == 20 { 1u32 } else { 2 }).to_be_bytes())?;
        let mut begin = 0u32;
        let mut order = Vec::new();
        while begin < self.count {
            let end = begin.saturating_add(1 << 22).min(self.count);
            order.clear();
            order.resize((end - begin) as usize, u32::MAX);
            for (i, row) in self.iter()?.enumerate() {
                let pos = row?.slot()?.order;
                if (begin..end).contains(&pos) {
                    *order.get_mut((pos - begin) as usize).ok_or_else(invalid)? =
                        u32::try_from(i).map_err(|_| invalid())?;
                }
            }
            for &pos in &order {
                if pos == u32::MAX {
                    return Err(invalid());
                }
                output.push(&pos.to_be_bytes())?;
            }
            begin = end;
        }
        output.finish(checksum)
    }
}
