//! A pinned table and a lending cursor. A lookup never inflates the log section.
pub(super) mod block;
mod pin;
use super::{Input, Peel, RefName, Target, bad};
use fori_core::{Error, HashKind, Result};
pub(in crate::table) use pin::Pins;
use pin::Source;
use std::{fs::File, path::PathBuf};

pub(in crate::table) struct Table {
    path: PathBuf,
    file: Source,
    header: usize,
    end: u64,
    size: u64,
    index: u64,
    min: u64,
    max: u64,
}
impl Table {
    pub(in crate::table) fn after(&self, previous: Option<u64>) -> Result<u64> {
        super::check_range(previous, self.min, self.max)?;
        Ok(self.max)
    }
    fn read(&self, pos: u64, out: &mut [u8]) -> Result<()> {
        self.file.read_exact_at(out, pos).map_err(|e| Error::io("read reftable block", &self.path, e))
    }
    pub(in crate::table) fn open<H: HashKind>(
        path: PathBuf,
        file: File,
        len: u64,
        pins: Option<&mut Pins>,
    ) -> Result<Self> {
        let mut table = Self { path, file: Source::File(file), header: 0, end: len, size: 0, index: 0, min: 0, max: 0 };
        let mut head = [0; 28];
        table.read(0, &mut head)?;
        let mut data = Input(&head);
        if data.take(4)? != b"REFT" {
            return Err(bad());
        }
        let version = data.byte()?;
        table.size = data.u24()? as u64;
        table.min = u64::from_be_bytes(data.array()?);
        table.max = u64::from_be_bytes(data.array()?);
        if table.min > table.max {
            return Err(bad());
        }
        table.header = match version {
            1 if H::LEN == 20 => 24,
            2 if data.take(4)? == if H::LEN == 20 { b"sha1" } else { b"s256" } => 28,
            _ => return Err(bad()),
        };
        let mut footer = [0; 72];
        let tail = footer.get_mut(..table.header + 44).ok_or_else(bad)?;
        table.end = len.checked_sub(tail.len() as u64).ok_or_else(bad)?;
        table.read(table.end, tail)?;
        let (fields, crc) = tail.split_last_chunk::<4>().ok_or_else(bad)?;
        if fields.get(..table.header) != head.get(..table.header) || crc32fast::hash(fields) != u32::from_be_bytes(*crc)
        {
            return Err(bad());
        }
        let mut fields = Input(fields.get(table.header..).ok_or_else(bad)?);
        table.index = u64::from_be_bytes(fields.array()?);
        if table.index >= table.end {
            return Err(bad());
        }
        if let Some(pins) = pins
            && let Source::File(file) = &table.file
        {
            let objects = u64::from_be_bytes(fields.array()?) >> 5;
            let _object_index = fields.array::<8>()?;
            let logs = u64::from_be_bytes(fields.array()?);
            // Keep the type byte that terminates the ref scan, not the object and log payloads.
            let mut limit = table.end;
            for offset in [objects, logs] {
                if offset != 0 && offset < limit {
                    limit = offset + 1;
                }
            }
            let mut kind = [0];
            table.read(table.header as u64, &mut kind)?;
            if kind == *b"g" && table.index == 0 {
                limit = table.header as u64 + 4;
            }
            // A missing scratch directory is not a missing table (display tolerates the latter).
            table.file = pins.copy(file, &table.path, limit).map_err(|e| {
                if e.is_not_found() { Error::invalid(format!("cannot buffer reftable: {e}")) } else { e }
            })?;
        }
        Ok(table)
    }
}

const WINDOW: usize = 4096;

// Only spilled reference records can be windowed. Keep decoding and validation in record().
fn framed<H: HashKind>(bytes: &[u8]) -> bool {
    let mut input = Input(bytes);
    let Ok(value) = input.len().and_then(|_| input.len()) else { return false };
    if input.take(value >> 3).is_err() || input.var().is_err() {
        return false;
    }
    match value & 7 {
        1 => input.0.len() >= H::LEN,
        2 => input.0.len() >= 2 * H::LEN,
        3 => input.string().is_ok(),
        _ => true,
    }
}

#[derive(Clone, Copy)]
enum Record {
    Index,
    Reference,
    DisplayOtherThanHead,
}

#[derive(Default)]
pub(in crate::table) struct Cursor<H: HashKind> {
    buf: Vec<u8>,
    body: u64,
    window: usize,
    at: usize,
    end: usize,
    next: u64,
    pub(in crate::table) key: Vec<u8>,
    pub(in crate::table) target: Option<Target<H>>,
}
impl<H: HashKind> Cursor<H> {
    fn load(&mut self, t: &Table, pos: u64) -> Result<u8> {
        let skip = if pos == 0 { t.header } else { 0 };
        let base = skip.checked_add(4).ok_or_else(bad)?;
        let mut head = [0; 4];
        t.read(pos.checked_add(skip as u64).ok_or_else(bad)?, &mut head)?;
        let mut h = Input(&head);
        let kind = h.byte()?;
        if !matches!(kind, b'r' | b'i') {
            return Ok(kind);
        }
        let len = h.u24()?;
        self.next = pos.checked_add(len as u64).ok_or_else(bad)?;
        if self.next > t.end || len <= base {
            return Err(bad());
        }
        self.body = pos.checked_add(base as u64).ok_or_else(bad)?;
        self.window = 0;
        let len = len.checked_sub(base).ok_or_else(bad)?;
        let bytes = if let Source::Bytes(bytes) = &t.file {
            let start = usize::try_from(self.body).map_err(|_| bad())?;
            bytes.get(start..).and_then(|s| s.get(..len)).ok_or_else(bad)?
        } else {
            self.buf.resize(len, 0);
            t.read(self.body, &mut self.buf)?;
            &self.buf
        };
        let (body, count) = bytes.split_last_chunk::<2>().ok_or_else(bad)?;
        let n = usize::from(u16::from_be_bytes(*count));
        self.end = block::records_end(body.len(), n).ok_or_else(bad)?;
        let mut offsets = Input(body.get(self.end..).ok_or_else(bad)?);
        let mut prev = None;
        for _ in 0..n {
            prev = Some(block::restart(body, self.end, prev, base, offsets.u24()?).ok_or_else(bad)?);
        }
        self.at = 0;
        Ok(kind)
    }
    // A heap entry may wait for every other layer. Don't keep an entire spill block
    // behind it. The full block and restart trailer were checked at load time.
    pub(in crate::table) fn park(&mut self, t: &Table) -> Result<()> {
        if self.at == self.end {
            self.buf = Vec::new();
        } else if matches!(t.file, Source::Shared { .. }) && self.buf.capacity() > WINDOW {
            let skip = self.at.checked_sub(self.window).ok_or_else(bad)?;
            let tail = self.buf.get(skip..).ok_or_else(bad)?;
            let n = self.end.checked_sub(self.at).ok_or_else(bad)?.min(WINDOW).min(tail.len());
            self.buf = tail.get(..n).ok_or_else(bad)?.to_vec();
            self.window = self.at;
        }
        Ok(())
    }
    fn record(&mut self, t: &Table, kind: Record) -> Result<u64> {
        let remaining = self.end.checked_sub(self.at).ok_or_else(bad)?;
        let bytes = if let Source::Bytes(bytes) = &t.file {
            let start = usize::try_from(self.body).map_err(|_| bad())?.checked_add(self.at).ok_or_else(bad)?;
            bytes.get(start..).and_then(|s| s.get(..remaining)).ok_or_else(bad)?
        } else {
            let mut skip = self.at.checked_sub(self.window).ok_or_else(bad)?;
            if self.buf.len().saturating_sub(skip) < remaining {
                // Refill only at a record boundary. A long key or symbolic value may
                // span windows; grow up to the validated block end, never past it.
                while !framed::<H>(self.buf.get(skip..).ok_or_else(bad)?) {
                    let available = self.buf.len().checked_sub(skip).ok_or_else(bad)?;
                    if available == remaining {
                        return Err(bad());
                    }
                    let n = remaining.min(WINDOW.max(available.saturating_mul(2)));
                    self.buf.resize(n, 0);
                    t.read(self.body.checked_add(self.at as u64).ok_or_else(bad)?, &mut self.buf)?;
                    self.window = self.at;
                    skip = 0;
                }
            }
            let bytes = self.buf.get(skip..).ok_or_else(bad)?;
            bytes.get(..remaining.min(bytes.len())).ok_or_else(bad)?
        };
        let mut input = Input(bytes);
        let prefix = input.len()?;
        let value = input.len()?;
        let suffix = input.take(value >> 3)?;
        super::next_key(&mut self.key, prefix, suffix)?;
        let tag = value & 7;
        let delta = input.var()?;
        if matches!(kind, Record::Index) {
            if tag != 0 {
                return Err(bad());
            }
        } else {
            RefName::stored(&self.key)?;
            if t.min.checked_add(delta).ok_or_else(bad)? > t.max {
                return Err(bad());
            }
            self.target = match tag {
                0 => None,
                1 => Some(Target::Direct(input.id()?, Peel::Unknown)),
                2 => Some(Target::Direct(input.id()?, Peel::Peeled(input.id()?))),
                // A broken main HEAD must not mask another worktree's branch.
                // Consume its framing but never expose the unrequested target.
                3 if matches!(kind, Record::DisplayOtherThanHead) && self.key == b"HEAD" => {
                    input.string()?;
                    None
                }
                3 => Some(Target::Symbolic(RefName::stored(input.string()?)?.to_vec())),
                _ => return Err(bad()),
            };
        }
        self.at = self.at.checked_add(bytes.len().checked_sub(input.0.len()).ok_or_else(bad)?).ok_or_else(bad)?;
        Ok(delta)
    }
    pub(in crate::table) fn seek(&mut self, t: &Table, key: &[u8], display_exact: bool) -> Result<bool> {
        let mut pos = t.index;
        loop {
            // Reset on a fresh seek or descent, not a sequential block transition.
            self.key.clear();
            match self.load(t, pos)? {
                b'r' => break,
                b'g' if pos == 0 => return Ok(false),
                b'i' if pos != 0 => {}
                _ => return Err(bad()),
            }
            loop {
                // The highest level may span several adjacent blocks. Keep pos at
                // its first block so even a later sibling must descend below it.
                if self.at == self.end && (pos != t.index || !self.next_block(t, b'i')?) {
                    return Ok(false);
                }
                let child = self.record(t, Record::Index)?;
                if block::descend(&mut pos, child, || self.key.as_slice().cmp(key)).ok_or_else(bad)? {
                    break;
                }
            }
        }
        let kind = if display_exact && key != b"HEAD" { Record::DisplayOtherThanHead } else { Record::Reference };
        while self.next_record(t, kind)? {
            if self.key.as_slice() >= key {
                return Ok(true);
            }
        }
        Ok(false)
    }
    pub(in crate::table) fn advance(&mut self, t: &Table) -> Result<bool> {
        self.next_record(t, Record::Reference)
    }
    fn next_record(&mut self, t: &Table, kind: Record) -> Result<bool> {
        if self.at == self.end && !self.next_block(t, b'r')? {
            return Ok(false);
        }
        self.record(t, kind)?;
        Ok(true)
    }
    fn next_block(&mut self, t: &Table, expected: u8) -> Result<bool> {
        let mut pos = self.next;
        if pos >= t.end {
            return Ok(false);
        }
        let mut kind = [0];
        t.read(pos, &mut kind)?;
        if kind == [0] && t.size != 0 {
            pos = pos.div_ceil(t.size).checked_mul(t.size).ok_or_else(bad)?;
            if pos >= t.end {
                return Ok(false);
            }
            t.read(pos, &mut kind)?;
        }
        if kind != [expected] {
            return Ok(false);
        }
        if self.load(t, pos)? != expected {
            return Err(bad());
        }
        Ok(true)
    }
}
