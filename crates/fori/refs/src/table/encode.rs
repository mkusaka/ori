use crate::{Peel, Target, log};
use fori_core::{Error, HashKind, Result};
use std::{cmp::Reverse, collections::BTreeMap};
use zlib_rs::{Deflate, DeflateFlush, Status};

type LogKey = (Vec<u8>, Reverse<u64>);

#[derive(Default)]
pub(super) struct Delta<H: HashKind> {
    pub refs: BTreeMap<Vec<u8>, (u64, Option<Target<H>>)>,
    pub logs: BTreeMap<LogKey, Option<Vec<u8>>>,
}

fn too_large() -> Error {
    Error::unsupported("oversized reftable block")
}
fn u24(out: &mut Vec<u8>, n: usize) -> Result<()> {
    let [0, a, b, c] = u32::try_from(n).map_err(|_| too_large())?.to_be_bytes() else {
        return Err(too_large());
    };
    out.extend_from_slice(&[a, b, c]);
    Ok(())
}
fn var(out: &mut Vec<u8>, n: u64) {
    if n >= 128 {
        var(out, (n >> 7) - 1);
        if let Some(last) = out.last_mut() {
            *last |= 128;
        }
    }
    out.push((n & 127) as u8);
}
fn string(out: &mut Vec<u8>, value: &[u8]) {
    var(out, value.len() as u64);
    out.extend_from_slice(value);
}
fn compress(input: &[u8], dst: &mut Vec<u8>) -> Result<()> {
    let mut z = Deflate::new(6, true, 15);
    let mut scratch = [0; 8192];
    loop {
        let start = usize::try_from(z.total_in()).map_err(|_| too_large())?;
        let before = z.total_out();
        let status = z
            .compress(input.get(start..).ok_or_else(too_large)?, &mut scratch, DeflateFlush::Finish)
            .map_err(|_| Error::invalid("compress reftable log"))?;
        let n = usize::try_from(z.total_out().checked_sub(before).ok_or_else(too_large)?).map_err(|_| too_large())?;
        dst.extend_from_slice(scratch.get(..n).ok_or_else(too_large)?);
        if status == Status::StreamEnd {
            return Ok(());
        }
        if n == 0 {
            return Err(Error::invalid("reftable compression stalled"));
        }
    }
}

#[derive(Default)]
struct Block {
    data: Vec<u8>,
    offsets: Vec<u8>,
    last: Vec<u8>,
    count: usize,
}
impl Block {
    fn key(&mut self, key: &[u8], tag: u64, base: usize) -> Result<()> {
        let prefix = if self.count.is_multiple_of(16) {
            u24(&mut self.offsets, self.data.len().checked_add(base).ok_or_else(too_large)?)?;
            0
        } else {
            key.iter().zip(&self.last).take_while(|(a, b)| a == b).count()
        };
        let suffix = key.get(prefix..).ok_or_else(too_large)?;
        var(&mut self.data, prefix as u64);
        var(&mut self.data, (suffix.len() as u64).checked_mul(8).ok_or_else(too_large)? | tag);
        self.data.extend_from_slice(suffix);
        self.last.clear();
        self.last.extend_from_slice(key);
        self.count = self.count.checked_add(1).ok_or_else(too_large)?;
        Ok(())
    }
    fn finish(mut self, out: &mut Vec<u8>, kind: u8, base: usize) -> Result<()> {
        let count = u16::try_from(self.offsets.len() / 3).map_err(|_| too_large())?;
        self.data.extend_from_slice(&self.offsets);
        self.data.extend_from_slice(&count.to_be_bytes());
        out.push(kind);
        u24(out, self.data.len().checked_add(base).ok_or_else(too_large)?)?;
        if kind == b'g' {
            compress(&self.data, out)?;
        } else {
            out.extend_from_slice(&self.data);
        }
        Ok(())
    }
}

// Unaligned sections need an index as soon as a second block is written.
struct Section {
    kind: u8,
    base: usize,
    block: Block,
    index: Block,
}
impl Section {
    fn new(kind: u8, base: usize) -> Self {
        Self { kind, base, block: Block::default(), index: Block::default() }
    }
    fn flush(&mut self, out: &mut Vec<u8>) -> Result<()> {
        let pos = if self.base > 4 { 0 } else { out.len() as u64 };
        self.index.key(&self.block.last, 0, 4)?;
        var(&mut self.index.data, pos);
        std::mem::take(&mut self.block).finish(out, self.kind, self.base)?;
        self.base = 4;
        Ok(())
    }
    fn record(&mut self, out: &mut Vec<u8>, key: &[u8], tag: u64) -> Result<&mut Vec<u8>> {
        if self.block.data.len() >= 4096 {
            self.flush(out)?;
        }
        self.block.key(key, tag, self.base)?;
        Ok(&mut self.block.data)
    }
    fn finish(mut self, out: &mut Vec<u8>) -> Result<u64> {
        if self.index.count == 0 {
            self.block.finish(out, self.kind, self.base)?;
            return Ok(0);
        }
        self.flush(out)?;
        let pos = out.len() as u64;
        self.index.finish(out, b'i', 4)?;
        Ok(pos)
    }
}

fn log_value<H: HashKind>(out: &mut Vec<u8>, line: &[u8]) -> Result<()> {
    let invalid = || Error::invalid("invalid reflog identity");
    let entry = log::parse::<H>(line.strip_suffix(b"\n").unwrap_or(line)).ok_or_else(invalid)?;
    let mut parts = entry.committer.strip_suffix(b">").ok_or_else(invalid)?.rsplitn(2, |b| *b == b'<');
    let email = parts.next().ok_or_else(invalid)?;
    let name = parts.next().ok_or_else(invalid)?.trim_ascii_end();
    let zone = std::str::from_utf8(entry.timezone).map_err(|_| invalid())?.parse::<i16>().map_err(|_| invalid())?;
    let minutes = (zone / 100) * 60 + zone % 100;
    out.extend_from_slice(entry.old.as_bytes());
    out.extend_from_slice(entry.new.as_bytes());
    string(out, name);
    string(out, email);
    var(out, entry.timestamp);
    out.extend_from_slice(&minutes.to_be_bytes());
    let mut msg = entry.message.to_vec();
    msg.push(b'\n');
    string(out, &msg);
    Ok(())
}

impl<H: HashKind> Delta<H> {
    pub(super) fn encode(&self, min: u64, max: u64) -> Result<Vec<u8>> {
        let mut out = b"REFT".to_vec();
        out.push(if H::LEN == 20 { 1 } else { 2 });
        out.extend_from_slice(&[0; 3]);
        out.extend_from_slice(&min.to_be_bytes());
        out.extend_from_slice(&max.to_be_bytes());
        if H::LEN != 20 {
            out.extend_from_slice(b"s256");
        }
        let mut footer = out.clone();
        let mut base = out.len() + 4;
        let mut ref_index = 0u64;
        let mut log_index = 0u64;
        if !self.refs.is_empty() {
            let mut section = Section::new(b'r', base);
            for (key, (index, value)) in &self.refs {
                let tag = match value {
                    None => 0,
                    Some(Target::Direct(_, Peel::Peeled(_))) => 2,
                    Some(Target::Direct(..)) => 1,
                    Some(Target::Symbolic(_)) => 3,
                };
                let data = section.record(&mut out, key, tag)?;
                var(data, index.checked_sub(min).ok_or_else(too_large)?);
                match value {
                    None => (),
                    Some(Target::Direct(id, peel)) => {
                        data.extend_from_slice(id.as_bytes());
                        if let Peel::Peeled(target) = peel {
                            data.extend_from_slice(target.as_bytes());
                        }
                    }
                    Some(Target::Symbolic(dest)) => string(data, dest),
                }
            }
            ref_index = section.finish(&mut out)?;
            base = 4;
        }
        let mut log_pos = 0u64;
        if !self.logs.is_empty() {
            if base == 4 {
                log_pos = out.len() as u64;
            }
            let mut section = Section::new(b'g', base);
            let mut key = Vec::new();
            for ((name, Reverse(index)), line) in &self.logs {
                key.clear();
                key.extend_from_slice(name);
                key.push(0);
                key.extend_from_slice(&(!index).to_be_bytes());
                let data = section.record(&mut out, &key, u64::from(line.is_some()))?;
                if let Some(line) = line {
                    log_value::<H>(data, line)?;
                }
            }
            log_index = section.finish(&mut out)?;
        }
        footer.extend_from_slice(&ref_index.to_be_bytes());
        footer.extend_from_slice(&[0; 16]);
        footer.extend_from_slice(&log_pos.to_be_bytes());
        footer.extend_from_slice(&log_index.to_be_bytes());
        footer.extend_from_slice(&crc32fast::hash(&footer).to_be_bytes());
        out.extend_from_slice(&footer);
        Ok(out)
    }
}
