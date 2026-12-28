//! A pinned table and a lending cursor. A lookup never inflates the log section.
use super::{Input, Peel, RefName, Target, bad};
use fori_core::{Error, HashKind, Result};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::PathBuf,
};

pub(in crate::table) struct Table {
    path: PathBuf,
    file: File,
    header: usize,
    end: u64,
    size: u64,
    index: u64,
    min: u64,
    max: u64,
}
impl Table {
    fn read(&self, pos: u64, out: &mut [u8]) -> Result<()> {
        let mut file = &self.file;
        file.seek(SeekFrom::Start(pos))
            .and_then(|_| file.read_exact(out))
            .map_err(|e| Error::io("read reftable block", &self.path, e))
    }
    pub(in crate::table) fn open<H: HashKind>(path: PathBuf, file: File) -> Result<Self> {
        let len = file.metadata().map_err(|e| Error::io("inspect table", &path, e))?.len();
        let mut table = Self { path, file, header: 0, end: len, size: 0, index: 0, min: 0, max: 0 };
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
        Ok(table)
    }
}

#[derive(Default)]
pub(in crate::table) struct Cursor<H: HashKind> {
    buf: Vec<u8>,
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
        self.buf.resize(len.checked_sub(base).ok_or_else(bad)?, 0);
        t.read(pos.checked_add(base as u64).ok_or_else(bad)?, &mut self.buf)?;
        let (body, count) = self.buf.split_last_chunk::<2>().ok_or_else(bad)?;
        let n = usize::from(u16::from_be_bytes(*count));
        self.end = body.len().checked_sub(n.checked_mul(3).ok_or_else(bad)?).ok_or_else(bad)?;
        let mut offsets = Input(body.get(self.end..).ok_or_else(bad)?);
        let mut prev = None;
        for _ in 0..n {
            let p = offsets.u24()?.checked_sub(base).ok_or_else(bad)?;
            if prev.map_or(p != 0, |old| p <= old) || p >= self.end || body.get(p) != Some(&0) {
                return Err(bad());
            }
            prev = Some(p);
        }
        if n == 0 {
            return Err(bad());
        }
        self.key.clear();
        self.at = 0;
        Ok(kind)
    }
    fn record(&mut self, t: &Table, index: bool) -> Result<u64> {
        let mut input = Input(self.buf.get(self.at..self.end).ok_or_else(bad)?);
        let prefix = input.len()?;
        let value = input.len()?;
        let suffix = input.take(value >> 3)?;
        if prefix > self.key.len() || prefix.saturating_add(suffix.len()) > 65536 {
            return Err(bad());
        }
        self.key.truncate(prefix);
        self.key.extend_from_slice(suffix);
        let tag = value & 7;
        let delta = input.var()?;
        if index {
            if tag != 0 {
                return Err(bad());
            }
        } else {
            RefName::new(&self.key)?;
            if t.min.checked_add(delta).ok_or_else(bad)? > t.max {
                return Err(bad());
            }
            self.target = match tag {
                0 => None,
                1 => Some(Target::Direct(input.id()?, Peel::Unknown)),
                2 => Some(Target::Direct(input.id()?, Peel::Peeled(input.id()?))),
                3 => Some(Target::Symbolic(RefName::new(input.string()?)?.as_bytes().to_vec())),
                _ => return Err(bad()),
            };
        }
        self.at = self.end.checked_sub(input.0.len()).ok_or_else(bad)?;
        Ok(delta)
    }
    pub(in crate::table) fn seek(&mut self, t: &Table, key: &[u8]) -> Result<bool> {
        let mut pos = t.index;
        loop {
            match self.load(t, pos)? {
                b'r' => break,
                b'g' if pos == 0 => return Ok(false),
                b'i' if pos != 0 => {}
                _ => return Err(bad()),
            }
            loop {
                if self.at == self.end {
                    return Ok(false);
                }
                let child = self.record(t, true)?;
                if child >= pos {
                    return Err(bad());
                }
                if self.key.as_slice() >= key {
                    pos = child;
                    break;
                }
            }
        }
        while self.advance(t)? {
            if self.key.as_slice() >= key {
                return Ok(true);
            }
        }
        Ok(false)
    }
    pub(in crate::table) fn advance(&mut self, t: &Table) -> Result<bool> {
        if self.at == self.end {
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
            if kind != *b"r" {
                return Ok(false);
            }
            self.load(t, pos)?;
        }
        self.record(t, false)?;
        Ok(true)
    }
}
