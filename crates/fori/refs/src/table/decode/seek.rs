//! A pinned table and a lending cursor. A lookup never inflates the log section.
pub(super) mod block;
mod pin;
use super::{Input, RefName, Target, bad};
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
    logs: u64,
    log_index: u64,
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
        let mut table = Self {
            path,
            file: Source::File(file),
            header: 0,
            end: len,
            size: 0,
            index: 0,
            logs: 0,
            log_index: 0,
            min: 0,
            max: 0,
        };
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
        let objects = u64::from_be_bytes(fields.array()?) >> 5;
        let _object_index = fields.array::<8>()?;
        table.logs = u64::from_be_bytes(fields.array()?);
        table.log_index = u64::from_be_bytes(fields.array()?);
        if [table.index, table.logs, table.log_index].into_iter().any(|offset| offset >= table.end) {
            return Err(bad());
        }
        if let Some(pins) = pins
            && let Source::File(file) = &table.file
        {
            // Keep the type byte that terminates the ref scan, not the object and log payloads.
            let mut limit = table.end;
            for offset in [objects, table.logs] {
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

    pub(in crate::table) fn reopen(&mut self, stamp: std::fs::Metadata) {
        self.file = Source::Checked { path: self.path.clone(), stamp };
    }
}

const WINDOW: usize = 4096;

fn inflate(t: &Table, pos: u64, len: usize, out: &mut Vec<u8>) -> Result<u64> {
    use zlib_rs::{Inflate, InflateFlush, Status};
    if len as u64 > t.end.checked_sub(pos).ok_or_else(bad)?.saturating_mul(1032) {
        return Err(bad());
    }
    out.resize(len.checked_add(1).ok_or_else(bad)?, 0);
    let mut z = Inflate::new(true, 15);
    let mut buf = [0; WINDOW];
    loop {
        let start = pos.checked_add(z.total_in()).ok_or_else(bad)?;
        let n = (t.end.checked_sub(start).ok_or_else(bad)?.min(WINDOW as u64)) as usize;
        t.read(start, &mut buf[..n])?;
        let made = usize::try_from(z.total_out()).map_err(|_| bad())?;
        let tail = out.get_mut(made..).ok_or_else(bad)?;
        let status = z.decompress(&buf[..n], tail, InflateFlush::NoFlush).map_err(|_| bad())?;
        if status == Status::StreamEnd {
            if z.total_out() != len as u64 {
                return Err(bad());
            }
            out.truncate(len);
            return pos.checked_add(z.total_in()).ok_or_else(bad);
        }
        if z.total_out() > len as u64 || (start - pos == z.total_in() && z.total_out() == made as u64) {
            return Err(bad());
        }
    }
}

// Only spilled reference records can be windowed. Keep decoding and validation in record().
fn framed<H: HashKind>(bytes: &[u8]) -> bool {
    let mut input = Input(bytes);
    if input.len().is_err() {
        return false;
    }
    let Some((_, tag)) = block::suffix(&mut input.0) else { return false };
    if input.var().is_err() {
        return false;
    }
    match tag {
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
    Log(bool),
}

#[derive(Default)]
pub(in crate::table) struct Cursor<H: HashKind> {
    buf: Vec<u8>,
    start: u64,
    body: u64,
    window: usize,
    at: usize,
    end: usize,
    next: u64,
    pub(in crate::table) key: Vec<u8>,
    pub(in crate::table) target: Option<Target<H>>,
    pub(in crate::table) index: u64,
    pub(in crate::table) live_log: bool,
    pub(in crate::table) log: Option<Vec<u8>>,
}
impl<H: HashKind> Cursor<H> {
    fn load(&mut self, t: &Table, pos: u64, logs: bool) -> Result<u8> {
        let skip = if pos == 0 { t.header } else { 0 };
        let base = skip.checked_add(4).ok_or_else(bad)?;
        let mut head = [0; 4];
        t.read(pos.checked_add(skip as u64).ok_or_else(bad)?, &mut head)?;
        let mut h = Input(&head);
        let kind = h.byte()?;
        if !(matches!(kind, b'r' | b'i') || logs && kind == b'g') {
            return Ok(kind);
        }
        let len = h.u24()?;
        self.start = pos;
        self.body = pos.checked_add(base as u64).ok_or_else(bad)?;
        self.window = 0;
        let len = len.checked_sub(base).filter(|n| *n != 0).ok_or_else(bad)?;
        let bytes = if kind == b'g' {
            self.next = inflate(t, self.body, len, &mut self.buf)?;
            &self.buf
        } else if let Source::Bytes(bytes) = &t.file {
            self.next = self.body.checked_add(len as u64).filter(|&end| end <= t.end).ok_or_else(bad)?;
            let start = usize::try_from(self.body).map_err(|_| bad())?;
            bytes.get(start..).and_then(|s| s.get(..len)).ok_or_else(bad)?
        } else {
            self.next = self.body.checked_add(len as u64).filter(|&end| end <= t.end).ok_or_else(bad)?;
            self.buf.resize(len, 0);
            t.read(self.body, &mut self.buf)?;
            &self.buf
        };
        let (records, offsets) = block::frame(bytes).ok_or_else(bad)?;
        self.end = records.len();
        block::validate(records, offsets, base).ok_or_else(bad)?;
        self.at = 0;
        Ok(kind)
    }
    // A heap entry may wait for every other layer. Don't keep an entire spill block
    // behind it. The full block and restart trailer were checked at load time.
    pub(in crate::table) fn park(&mut self, t: &Table) -> Result<()> {
        if self.at == self.end {
            self.buf = Vec::new();
        } else if matches!(t.file, Source::Shared { .. } | Source::Checked { .. }) && self.buf.capacity() > WINDOW {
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
        let bytes = if matches!(kind, Record::Log(_)) {
            self.buf.get(self.at..self.end).ok_or_else(bad)?
        } else if let Source::Bytes(bytes) = &t.file {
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
        let tag = super::next_key(&mut self.key, prefix, &mut input)?;
        let delta = if let Record::Log(retain) = kind {
            let (_, index) = super::log_key(&self.key)?;
            self.index = index;
            (self.live_log, self.log) = super::log_payload::<H>(tag, &mut input, retain)?;
            0
        } else if matches!(kind, Record::Index) {
            if tag != 0 {
                return Err(bad());
            }
            input.var()?
        } else {
            RefName::stored(&self.key)?;
            self.index = block::update(t.min, t.max, input.var()?).ok_or_else(bad)?;
            self.target = match input.payload::<H>(tag)? {
                // Consume a broken main HEAD without exposing it in another worktree's display.
                block::Payload::Symbolic(_) if matches!(kind, Record::DisplayOtherThanHead) && self.key == b"HEAD" => {
                    None
                }
                payload => super::target(payload)?,
            };
            0
        };
        self.at = self.at.checked_add(bytes.len().checked_sub(input.0.len()).ok_or_else(bad)?).ok_or_else(bad)?;
        Ok(delta)
    }
    pub(in crate::table) fn seek(&mut self, t: &Table, key: &[u8], display_exact: bool) -> Result<bool> {
        let record = if display_exact && key != b"HEAD" { Record::DisplayOtherThanHead } else { Record::Reference };
        self.seek_section(t, key, b'r', t.index, record)
    }

    pub(in crate::table) fn seek_log(&mut self, t: &Table, key: &[u8], retain: bool) -> Result<bool> {
        self.seek_section(t, key, b'g', t.log_index.max(t.logs), Record::Log(retain))
    }

    fn seek_section(&mut self, t: &Table, key: &[u8], leaf: u8, root: u64, record: Record) -> Result<bool> {
        if t.end == t.header as u64 {
            return Ok(false);
        }
        let mut pos = root;
        loop {
            // Reset on a fresh seek or descent, not a sequential block transition.
            self.key.clear();
            match self.load(t, pos, leaf == b'g')? {
                kind if kind == leaf => break,
                b'g' | b'r' if pos == 0 => return Ok(false),
                b'i' if pos != 0 => (),
                _ => return Err(bad()),
            }
            loop {
                // The highest level may span several adjacent blocks. Keep pos at
                // its first block so even a later sibling must descend below it.
                if self.at == self.end && (pos != root || !self.next_block(t, b'i')?) {
                    return Ok(false);
                }
                let child = self.record(t, Record::Index)?;
                if block::descend(&mut pos, child, || self.key.as_slice().cmp(key)).ok_or_else(bad)? {
                    break;
                }
            }
        }
        while self.next_record(t, record, leaf)? {
            if self.key.as_slice() >= key {
                return Ok(true);
            }
        }
        Ok(false)
    }
    pub(in crate::table) fn advance(&mut self, t: &Table) -> Result<bool> {
        self.next_record(t, Record::Reference, b'r')
    }
    pub(in crate::table) fn advance_checked(&mut self, t: &Table) -> Result<bool> {
        let body = self.body;
        let more = self.advance(t)?;
        if more && body != self.body {
            self.validate_ref_tail(t)?;
        }
        Ok(more)
    }
    pub(in crate::table) fn advance_log(&mut self, t: &Table, retain: bool) -> Result<bool> {
        self.next_record(t, Record::Log(retain), b'g')
    }
    pub(in crate::table) fn validate_ref_tail(&mut self, t: &Table) -> Result<()> {
        let at = self.at;
        let key = self.key.clone();
        let target = self.target.clone();
        let index = self.index;
        while self.at != self.end {
            self.record(t, Record::Reference)?;
        }
        (self.at, self.key, self.target, self.index) = (at, key, target, index);
        Ok(())
    }
    fn next_record(&mut self, t: &Table, kind: Record, leaf: u8) -> Result<bool> {
        if self.at == self.end && !self.next_block(t, leaf)? {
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
            // Padding fills a block from its own start. Index blocks that follow
            // unpadded log blocks do not begin at a multiple of the block size.
            pos = self.start.checked_add(t.size).filter(|&next| next > pos).ok_or_else(bad)?;
            if pos >= t.end {
                return Ok(false);
            }
            t.read(pos, &mut kind)?;
        }
        if kind != [expected] {
            return Ok(false);
        }
        if self.load(t, pos, expected == b'g')? != expected {
            return Err(bad());
        }
        Ok(true)
    }
}
