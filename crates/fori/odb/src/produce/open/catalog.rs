//! The pack is not yet readable through its final index. Keep a bounded
//! insertion table and sorted runs; equal-size runs merge like a binary
//! counter. This caps open descriptors at log2(pack count / batch size).
mod index;
#[cfg(test)]
mod tests;
use super::{Slot, failure, invalid};
use crate::DraftWriter;
use crate::{
    ReceiveOptions, ReceivedPack,
    receive::{Row, install_index_files, install_rows},
};
use fori_core::{FileMode, HashKind, Id, Result, TempFile};
use std::collections::HashMap;
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::FileExt;
use std::path::Path;

const BATCH: usize = 1 << 18;
const FILTER_WORDS: usize = 1 << 21;
const RECORD: usize = 48;

// Internal scratch records are fixed width for either object format. The
// on-disk Git index is built separately by the receiver.
#[derive(Clone, Copy, Ord, PartialOrd, Eq, PartialEq)]
pub(super) struct Record([u8; RECORD]);
impl Record {
    fn new<H: HashKind>(id: Id<H>, slot: Slot) -> Result<Self> {
        let mut bytes = [0; RECORD];
        bytes.get_mut(..H::LEN).ok_or_else(invalid)?.copy_from_slice(id.as_bytes());
        bytes[32..40].copy_from_slice(&slot.offset.to_be_bytes());
        bytes[40..44].copy_from_slice(&slot.crc.to_be_bytes());
        bytes[44..48].copy_from_slice(&slot.order.to_be_bytes());
        Ok(Self(bytes))
    }
    pub(super) fn id<H: HashKind>(&self) -> Result<Id<H>> {
        Id::from_bytes(self.0.get(..H::LEN).ok_or_else(invalid)?).ok_or_else(invalid)
    }
    pub(super) fn slot(&self) -> Result<Slot> {
        Ok(Slot {
            offset: u64::from_be_bytes(self.0[32..40].try_into().map_err(|_| invalid())?),
            crc: u32::from_be_bytes(self.0[40..44].try_into().map_err(|_| invalid())?),
            order: u32::from_be_bytes(self.0[44..48].try_into().map_err(|_| invalid())?),
        })
    }
}

struct Run {
    file: TempFile,
    count: u32,
}
impl Run {
    fn find<H: HashKind>(&self, id: &Id<H>) -> Result<Option<Slot>> {
        let (mut lo, mut hi) = (0, self.count);
        let mut row = Record([0; RECORD]);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            self.file.file().read_exact_at(&mut row.0, u64::from(mid) * RECORD as u64).map_err(failure)?;
            match row.id::<H>()?.cmp(id) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return row.slot().map(Some),
            }
        }
        Ok(None)
    }
    fn iter(&mut self) -> Result<Rows<'_>> {
        self.file.file_mut().seek(SeekFrom::Start(0)).map_err(failure)?;
        Ok(Rows { reader: BufReader::with_capacity(65536, self.file.file()), remaining: self.count })
    }
    fn merge(mut self, mut other: Self, dir: &Path) -> Result<Self> {
        let count = self.count.checked_add(other.count).ok_or_else(invalid)?;
        let mut out = TempFile::new(dir, FileMode::Private)?;
        let mut left = self.iter()?;
        let mut right = other.iter()?;
        let mut a = left.next().transpose()?;
        let mut b = right.next().transpose()?;
        let mut writer = DraftWriter::with_capacity(65536, out.file_mut());
        loop {
            let row = match (a, b) {
                (None, None) => break,
                (Some(x), Some(y)) if x < y => {
                    a = left.next().transpose()?;
                    x
                }
                (_, Some(y)) => {
                    b = right.next().transpose()?;
                    y
                }
                (Some(x), None) => {
                    a = left.next().transpose()?;
                    x
                }
            };
            writer.write_all(&row.0).map_err(failure)?;
        }
        writer.flush().map_err(failure)?;
        drop(writer);
        crate::discard_pack_draft(self.file)?;
        crate::discard_pack_draft(other.file)?;
        Ok(Self { file: out, count })
    }
}
struct Rows<'a> {
    reader: BufReader<&'a std::fs::File>,
    remaining: u32,
}
impl Iterator for Rows<'_> {
    type Item = Result<Record>;
    fn next(&mut self) -> Option<Self::Item> {
        self.remaining = self.remaining.checked_sub(1)?;
        let mut row = Record([0; RECORD]);
        Some(self.reader.read_exact(&mut row.0).map(|()| row).map_err(failure))
    }
}

#[derive(Default)]
pub(super) struct Catalog<H: HashKind> {
    hot: HashMap<Id<H>, Slot>,
    runs: Vec<Run>,
    filter: Vec<u64>,
    count: u32,
}
// Object IDs are already uniformly distributed. The filter only saves
// negative lookups; positive answers always require an exact ID match.
fn bits<H: HashKind>(id: &Id<H>) -> impl Iterator<Item = (usize, u64)> + '_ {
    id.as_bytes().as_chunks::<4>().0.iter().take(4).map(|&c| {
        let n = u32::from_be_bytes(c) as usize;
        ((n >> 6) % FILTER_WORDS, 1u64 << (n & 63))
    })
}
impl<H: HashKind> Catalog<H> {
    pub(super) fn len(&self) -> u32 {
        self.count
    }
    pub(super) fn visit(self, mut visit: impl FnMut(Id<H>, u64) -> Result<()>) -> Result<()> {
        // Only independent, content-addressed loose writes; no observable order.
        #[allow(clippy::iter_over_hash_type)]
        for (id, slot) in self.hot {
            visit(id, slot.offset)?;
        }
        for mut run in self.runs {
            for record in run.iter()? {
                let row = record?;
                visit(row.id()?, row.slot()?.offset)?;
            }
            crate::discard_pack_draft(run.file)?;
        }
        Ok(())
    }
    pub(super) fn install(
        mut self,
        temp: TempFile,
        checksum: Id<H>,
        dir: &Path,
        options: &ReceiveOptions,
        mode: i32,
    ) -> Result<ReceivedPack<H>> {
        if self.runs.is_empty() {
            let rows = self
                .hot
                .into_iter()
                .map(|(id, slot)| Row {
                    id,
                    offset: slot.offset,
                    order: slot.order as usize,
                    crc: slot.crc,
                    redundant: false,
                })
                .collect();
            return install_rows(Some(temp), rows, checksum, dir, options, mode);
        }
        self.spill(dir)?;
        drop(self.hot);
        drop(self.filter);
        let mut run = self.runs.pop().ok_or_else(invalid)?;
        while let Some(other) = self.runs.pop() {
            run = run.merge(other, dir)?;
        }
        if run.count != self.count {
            return Err(invalid());
        }
        install_index_files(Some((temp, false)), self.count, checksum, dir, options, mode, |_, _| {
            let index = run.index(dir, checksum, options.index_v1, options.inline_limit())?;
            let reverse = if options.no_reverse_index { None } else { Some(run.reverse(dir, checksum)?) };
            crate::discard_pack_draft(run.file)?;
            Ok((index, reverse, None))
        })
    }
    pub(super) fn get(&self, id: &Id<H>) -> Result<Option<Slot>> {
        if let Some(&slot) = self.hot.get(id) {
            return Ok(Some(slot));
        }
        if self.runs.is_empty() || bits(id).any(|(word, mask)| self.filter.get(word).is_none_or(|w| w & mask == 0)) {
            return Ok(None);
        }
        for run in self.runs.iter().rev() {
            if let Some(slot) = run.find(id)? {
                return Ok(Some(slot));
            }
        }
        Ok(None)
    }
    pub(super) fn insert(&mut self, dir: &Path, id: Id<H>, offset: u64, crc: u32) -> Result<()> {
        if self.hot.len() == BATCH {
            self.spill(dir)?;
        }
        self.hot.insert(id, Slot { offset, crc, order: self.count });
        self.count = self.count.checked_add(1).ok_or_else(invalid)?;
        Ok(())
    }
    fn spill(&mut self, dir: &Path) -> Result<()> {
        if self.hot.is_empty() {
            return Ok(());
        }
        self.filter.resize(FILTER_WORDS, 0);
        let mut rows = Vec::with_capacity(self.hot.len());
        self.hot.drain().try_for_each(|(id, slot)| -> Result<()> {
            for (word, mask) in bits(&id) {
                *self.filter.get_mut(word).ok_or_else(invalid)? |= mask;
            }
            rows.push(Record::new(id, slot)?);
            Ok(())
        })?;
        rows.sort_unstable();
        let mut file = TempFile::new(dir, FileMode::Private)?;
        let mut writer = DraftWriter::with_capacity(65536, file.file_mut());
        for row in &rows {
            writer.write_all(&row.0).map_err(failure)?;
        }
        writer.flush().map_err(failure)?;
        drop(writer);
        let mut run = Run { file, count: u32::try_from(rows.len()).map_err(|_| invalid())? };
        drop(rows);
        while self.runs.last().is_some_and(|r| r.count == run.count) {
            run = self.runs.pop().ok_or_else(invalid)?.merge(run, dir)?;
        }
        self.runs.push(run);
        Ok(())
    }
}
