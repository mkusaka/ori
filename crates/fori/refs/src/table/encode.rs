use crate::{Peel, Target, log};
use fori_core::{Error, HashKind, Id, Result};
use std::{cmp::Reverse, collections::BTreeMap};
use zlib_rs::{Deflate, DeflateFlush, Status};

type LogKey = (Vec<u8>, Reverse<u64>);

#[derive(Default)]
pub(super) struct Delta<H: HashKind> {
    pub refs: BTreeMap<Vec<u8>, (u64, Option<Target<H>>)>,
    pub logs: BTreeMap<LogKey, Option<Vec<u8>>>,
}

fn too_large() -> Error {
    Error::invalid("entry too large")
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
    let mut z = Deflate::new(9, true, 15);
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

use super::Settings;

type WriteBlock<'a> = &'a mut dyn FnMut(&[u8]) -> Result<()>;

#[derive(Default)]
pub(super) struct Output<'a> {
    pending: Vec<u8>,
    written: usize,
    write: Option<WriteBlock<'a>>,
}
impl<'a> Output<'a> {
    pub(super) fn stream(write: WriteBlock<'a>) -> Self {
        Self { write: Some(write), ..Self::default() }
    }
    fn len(&self) -> usize {
        self.written + self.pending.len()
    }
    fn resize(&mut self, size: usize) -> Result<()> {
        self.pending.resize(size.checked_sub(self.written).ok_or_else(too_large)?, 0);
        Ok(())
    }
    fn flush(&mut self) -> Result<()> {
        if let Some(write) = &mut self.write {
            write(&self.pending)?;
            self.written = self.written.checked_add(self.pending.len()).ok_or_else(too_large)?;
            self.pending.clear();
        }
        Ok(())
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
    fn try_record(
        &mut self,
        key: &[u8],
        tag: u64,
        base: usize,
        settings: Settings,
        value: &impl Fn(&mut Vec<u8>) -> Result<()>,
    ) -> Result<bool> {
        let start = self.data.len();
        let prefix = if self.count.is_multiple_of(settings.restart_interval) {
            0
        } else {
            key.iter().zip(&self.last).take_while(|(a, b)| a == b).count()
        };
        let suffix = key.get(prefix..).ok_or_else(too_large)?;
        var(&mut self.data, prefix as u64);
        var(&mut self.data, (suffix.len() as u64).checked_mul(8).ok_or_else(too_large)? | tag);
        self.data.extend_from_slice(suffix);
        value(&mut self.data)?;
        let total = self
            .data
            .len()
            .saturating_add(base)
            .saturating_add(self.offsets.len())
            .saturating_add(if prefix == 0 { 5 } else { 2 });
        if total > settings.block_size || (prefix == 0 && self.offsets.len() / 3 >= usize::from(u16::MAX)) {
            self.data.truncate(start);
            return Ok(false);
        }
        if prefix == 0 {
            u24(&mut self.offsets, start.checked_add(base).ok_or_else(too_large)?)?;
        }
        self.last.clear();
        self.last.extend_from_slice(key);
        self.count = self.count.checked_add(1).ok_or_else(too_large)?;
        Ok(true)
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

// Padding is only emitted when another block follows in the same section.
struct Section {
    settings: Settings,
    kind: u8,
    base: usize,
    block: Block,
    index: Vec<(Vec<u8>, u64)>,
}
impl Section {
    fn new(kind: u8, base: usize, settings: Settings) -> Self {
        Self { settings, kind, base, block: Block::default(), index: Vec::new() }
    }
    fn flush(&mut self, out: &mut Output<'_>, pad: bool) -> Result<()> {
        let pos = if self.base > 4 { 0 } else { out.len() };
        self.index.push((std::mem::take(&mut self.block.last), pos as u64));
        std::mem::take(&mut self.block).finish(&mut out.pending, self.kind, self.base)?;
        if pad && self.kind != b'g' {
            out.resize(pos.checked_add(self.settings.block_size).ok_or_else(too_large)?)?;
        }
        if out.pending.len() >= 65536 {
            out.flush()?;
        }
        self.base = 4;
        Ok(())
    }
    fn record(
        &mut self,
        out: &mut Output<'_>,
        key: &[u8],
        tag: u64,
        value: impl Fn(&mut Vec<u8>) -> Result<()>,
    ) -> Result<()> {
        if !self.block.try_record(key, tag, self.base, self.settings, &value)? {
            if self.block.count == 0 {
                return Err(too_large());
            }
            self.flush(out, true)?;
            if !self.block.try_record(key, tag, self.base, self.settings, &value)? {
                return Err(too_large());
            }
        }
        Ok(())
    }
    fn finish(mut self, out: &mut Output<'_>) -> Result<u64> {
        let mut pos = 0;
        while self.index.len() >= 3 {
            self.flush(out, true)?;
            let entries = std::mem::take(&mut self.index);
            self.kind = b'i';
            pos = out.len() as u64;
            for (key, offset) in &entries {
                self.record(out, key, 0, |buf| {
                    var(buf, *offset);
                    Ok(())
                })?;
            }
            if self.index.len().saturating_add(1) >= entries.len() {
                return Err(too_large());
            }
        }
        self.block.finish(&mut out.pending, self.kind, self.base)?;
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
    // Expiry creates a marker with a null message (no separator). Compaction
    // reads it back as an empty string and writes the usual terminating LF.
    if entry.old.is_null()
        && entry.new.is_null()
        && entry.timestamp == 0
        && entry.committer == b" <>"
        && !line.contains(&b'\t')
    {
        var(out, 0);
        return Ok(());
    }
    var(out, (entry.message.len() as u64).checked_add(1).ok_or_else(too_large)?);
    out.extend_from_slice(entry.message);
    out.push(b'\n');
    Ok(())
}

fn object_blocks<H: HashKind>(
    out: &mut Output<'_>,
    mut objects: Vec<(Id<H>, u64)>,
    settings: Settings,
) -> Result<(u64, u64)> {
    if objects.is_empty() {
        return Ok((0, 0));
    }
    objects.sort_unstable();
    objects.dedup();
    let mut width = 2;
    for pair in objects.windows(2) {
        if let [(a, _), (b, _)] = pair
            && a != b
        {
            width =
                width.max(a.as_bytes().iter().zip(b.as_bytes()).take_while(|(x, y)| x == y).count().saturating_add(1));
        }
    }
    // The footer reserves five bits for the abbreviation length.
    if width > 31 {
        return Ok((0, 0));
    }
    let start = out.len().checked_next_multiple_of(settings.block_size).ok_or_else(too_large)?;
    out.resize(start)?;
    let position = (start as u64).checked_mul(32).ok_or_else(too_large)? | width as u64;
    let mut section = Section::new(b'o', 4, settings);
    let mut offsets = Vec::new();
    for group in objects.chunk_by(|a, b| a.0 == b.0) {
        let key = group.first().and_then(|(id, _)| id.as_bytes().get(..width)).ok_or_else(too_large)?;
        let mut previous = 0;
        offsets.clear();
        for (_, pos) in group {
            var(&mut offsets, pos.checked_sub(previous).ok_or_else(too_large)?);
            previous = *pos;
        }
        // Zero count tells readers to scan if the posting list cannot fit.
        let count = if offsets.len() > settings.block_size.saturating_sub(64) {
            offsets.clear();
            0
        } else {
            group.len() as u64
        };
        let tag = if count < 8 { count } else { 0 };
        section.record(out, key, tag, |data| {
            if tag == 0 {
                var(data, count);
            }
            data.extend_from_slice(&offsets);
            Ok(())
        })?;
    }
    Ok((position, section.finish(out)?))
}

type RefRow<H> = (Vec<u8>, u64, Option<Target<H>>);
type LogRow = (Vec<u8>, Option<Vec<u8>>);

impl<H: HashKind> Delta<H> {
    pub(super) fn encode(&self, min: u64, max: u64, settings: Settings) -> Result<Vec<u8>> {
        let refs = self.refs.iter().map(|(key, (index, target))| Ok((key.clone(), *index, target.clone())));
        let logs = self.logs.iter().map(|((name, Reverse(index)), line)| {
            let mut key = name.clone();
            key.push(0);
            key.extend_from_slice(&(!index).to_be_bytes());
            Ok((key, line.clone()))
        });
        let mut out = Output::default();
        Self::records(min, max, settings, refs, logs, &mut out)?;
        Ok(out.pending)
    }

    pub(super) fn records(
        min: u64,
        max: u64,
        settings: Settings,
        refs: impl IntoIterator<Item = Result<RefRow<H>>>,
        logs: impl IntoIterator<Item = Result<LogRow>>,
        out: &mut Output<'_>,
    ) -> Result<()> {
        let mut footer = b"REFT".to_vec();
        footer.push(if H::LEN == 20 { 1 } else { 2 });
        u24(&mut footer, settings.block_size)?;
        footer.extend_from_slice(&min.to_be_bytes());
        footer.extend_from_slice(&max.to_be_bytes());
        if H::LEN != 20 {
            footer.extend_from_slice(b"s256");
        }
        out.pending.extend_from_slice(&footer);
        let mut base = out.len() + 4;
        let mut objects = Vec::new();
        let mut ref_index = 0u64;
        let mut object_pos = 0u64;
        let mut object_index = 0u64;
        let mut log_index = 0u64;
        let mut refs = refs.into_iter().peekable();
        if refs.peek().is_some() {
            let mut section = Section::new(b'r', base, settings);
            for record in refs {
                let (key, index, value) = record?;
                let tag = match &value {
                    None => 0,
                    Some(Target::Direct(_, Peel::Peeled(_))) => 2,
                    Some(Target::Direct(..)) => 1,
                    Some(Target::Symbolic(_)) => 3,
                };
                section.record(out, &key, tag, |data| {
                    var(data, index.checked_sub(min).ok_or_else(too_large)?);
                    match &value {
                        None => (),
                        Some(Target::Direct(id, peel)) => {
                            data.extend_from_slice(id.as_bytes());
                            if let Peel::Peeled(target) = peel {
                                data.extend_from_slice(target.as_bytes());
                            }
                        }
                        Some(Target::Symbolic(dest)) => string(data, dest),
                    }
                    Ok(())
                })?;
                if settings.index_objects
                    && let Some(Target::Direct(id, peel)) = value
                {
                    let pos = if section.base > 4 { 0 } else { out.len() as u64 };
                    objects.push((id, pos));
                    if let Peel::Peeled(target) = peel {
                        objects.push((target, pos));
                    }
                }
            }
            ref_index = section.finish(out)?;
            if ref_index != 0 {
                (object_pos, object_index) = object_blocks(out, objects, settings)?;
            }
            base = 4;
        }
        let mut log_pos = 0u64;
        let mut logs = logs.into_iter().peekable();
        if logs.peek().is_some() {
            if base == 4 {
                log_pos = out.len() as u64;
            }
            let mut section = Section::new(b'g', base, settings);
            for record in logs {
                let (key, line) = record?;
                section.record(out, &key, u64::from(line.is_some()), |data| {
                    if let Some(line) = &line {
                        log_value::<H>(data, line)?;
                    }
                    Ok(())
                })?;
            }
            log_index = section.finish(out)?;
        }
        footer.extend_from_slice(&ref_index.to_be_bytes());
        footer.extend_from_slice(&object_pos.to_be_bytes());
        footer.extend_from_slice(&object_index.to_be_bytes());
        footer.extend_from_slice(&log_pos.to_be_bytes());
        footer.extend_from_slice(&log_index.to_be_bytes());
        footer.extend_from_slice(&crc32fast::hash(&footer).to_be_bytes());
        out.pending.extend_from_slice(&footer);
        out.flush()
    }
}

#[test]
fn log_order_uses_the_whole_key_across_compressed_blocks() -> Result<()> {
    use super::Snapshot;
    use fori_core::Sha1;

    // Bypass Delta's sorted map to exercise malformed on-disk log streams.
    // A log-only table has the same zero footer offsets with one or two blocks.
    for size in [64, 256] {
        let settings =
            Settings { block_size: size, restart_interval: if size == 64 { 1 } else { 16 }, ..Settings::default() };
        for (indices, valid) in [([2u64, 1], true), ([2, 2], false), ([1, 2], false)] {
            let mut bytes = Delta::<Sha1>::default().encode(1, 2, settings)?;
            let footer = bytes.split_off(24);
            let mut bytes = Output { pending: bytes, ..Output::default() };
            let mut section = Section::new(b'g', 28, settings);
            for index in indices {
                let mut key = b"refs/heads/topic\0".to_vec();
                key.extend_from_slice(&(!index).to_be_bytes());
                section.record(&mut bytes, &key, 0, |_| Ok(()))?;
            }
            assert_eq!(section.index.len(), usize::from(size == 64));
            assert_eq!(section.finish(&mut bytes)?, 0);
            bytes.pending.extend_from_slice(&footer);
            let result = Snapshot::<Sha1>::default().apply(&bytes.pending);
            if valid {
                result?;
            } else {
                let error = result.expect_err("accepted duplicate or reversed log key");
                assert!(error.to_string().contains("reftable key"), "{error}");
            }
        }
    }
    Ok(())
}
