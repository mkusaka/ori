pub(super) mod seek;
use super::Snapshot;
use crate::{Peel, RefName, Target};
use fori_core::{Error, HashKind, Id, Result};
use std::io::Write;
use zlib_rs::{Inflate, InflateFlush, Status};

fn bad() -> Error {
    Error::corrupt("invalid reftable")
}
struct Input<'a>(&'a [u8]);
impl<'a> Input<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (part, tail) = self.0.split_at_checked(n).ok_or_else(bad)?;
        self.0 = tail;
        Ok(part)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.take(N)?.try_into().map_err(|_| bad())
    }
    fn byte(&mut self) -> Result<u8> {
        Ok(u8::from_be_bytes(self.array()?))
    }
    fn u24(&mut self) -> Result<usize> {
        let [a, b, c] = self.array()?;
        usize::try_from(u32::from_be_bytes([0, a, b, c])).map_err(|_| bad())
    }
    fn var(&mut self) -> Result<u64> {
        let mut value = 0u64;
        loop {
            let byte = self.byte()?;
            value = value.checked_mul(128).ok_or_else(bad)? | u64::from(byte & 127);
            if byte < 128 {
                return Ok(value);
            }
            value = value.checked_add(1).ok_or_else(bad)?;
        }
    }
    fn len(&mut self) -> Result<usize> {
        usize::try_from(self.var()?).map_err(|_| bad())
    }
    fn string(&mut self) -> Result<&'a [u8]> {
        let n = self.len()?;
        self.take(n)
    }
    fn id<H: HashKind>(&mut self) -> Result<Id<H>> {
        Id::from_bytes(self.take(H::LEN)?).ok_or_else(bad)
    }
}

fn log<H: HashKind>(data: &mut Input<'_>) -> Result<Vec<u8>> {
    let old = data.id::<H>()?;
    let new = data.id::<H>()?;
    let name = data.string()?;
    let email = data.string()?;
    let time = data.var()?;
    let offset = i16::from_be_bytes(data.array()?);
    let sign = if offset < 0 { '-' } else { '+' };
    let minutes = offset.unsigned_abs();
    let msg = data.string()?;
    let mut line = Vec::new();
    line.extend_from_slice(old.hex().as_bytes());
    line.push(b' ');
    line.extend_from_slice(new.hex().as_bytes());
    line.push(b' ');
    line.extend_from_slice(name);
    line.extend_from_slice(b" <");
    line.extend_from_slice(email);
    write!(&mut line, "> {time} {sign}{:02}{:02}", minutes / 60, minutes % 60).map_err(|_| bad())?;
    line.push(b'\t');
    line.extend_from_slice(msg);
    if !msg.ends_with(b"\n") {
        line.push(b'\n');
    }
    Ok(line)
}

// The last table supplies the next transaction index. Reusing an index can
// replace a live reflog row. Compaction may leave gaps, but never overlaps.
pub(super) fn check_range(previous: Option<u64>, min: u64, max: u64) -> Result<()> {
    if min > max {
        return Err(bad());
    }
    if previous.is_some_and(|end| min <= end) {
        return Err(Error::invalid("overlapping or out-of-order reftable update ranges"));
    }
    Ok(())
}

// Both keys share the retained prefix. Compare the tails before rebuilding
// in place, so a duplicate cannot silently replace an earlier map entry.
fn next_key(key: &mut Vec<u8>, prefix: usize, suffix: &[u8]) -> Result<()> {
    if key.get(prefix..).ok_or_else(bad)? >= suffix {
        return Err(Error::corrupt("duplicate or out-of-order reftable key"));
    }
    if !seek::block::rebuild(key, prefix, suffix) {
        return Err(bad());
    }
    Ok(())
}

struct Layout {
    blocks: std::collections::BTreeMap<u64, u8>,
    object_len: usize,
    min: u64,
}
impl Layout {
    fn check(&self, pos: u64, kind: u8) -> Result<()> {
        if pos != 0 && self.blocks.get(&pos) != Some(&kind) {
            return Err(bad());
        }
        Ok(())
    }
}
impl<H: HashKind> Snapshot<H> {
    fn record(&mut self, kind: u8, tag: usize, key: &[u8], data: &mut Input<'_>, layout: &Layout) -> Result<()> {
        match kind {
            b'r' => {
                RefName::stored(key)?;
                let index = layout.min.checked_add(data.var()?).ok_or_else(bad)?;
                if index > self.max {
                    return Err(bad());
                }
                let target = match tag {
                    0 => {
                        self.refs.remove(key);
                        if let Some(dead) = &mut self.tombstones {
                            dead.refs.insert(key.to_vec(), (index, None));
                        }
                        return Ok(());
                    }
                    1 => Target::Direct(data.id()?, Peel::Unknown),
                    2 => Target::Direct(data.id()?, Peel::Peeled(data.id()?)),
                    3 => Target::Symbolic(RefName::stored(data.string()?)?.to_vec()),
                    _ => return Err(bad()),
                };
                self.refs.insert(key.to_vec(), (index, target));
            }
            b'g' => {
                let (name, suffix) = key.split_at_checked(key.len().checked_sub(9).ok_or_else(bad)?).ok_or_else(bad)?;
                RefName::stored(name)?;
                let mut suffix = Input(suffix);
                if suffix.byte()? != 0 {
                    return Err(bad());
                }
                let index = !u64::from_be_bytes(suffix.array()?);
                let entries = self.logs.entry(name.to_vec()).or_default();
                match tag {
                    0 => {
                        entries.remove(&index);
                        if let Some(dead) = &mut self.tombstones {
                            dead.logs.insert((name.to_vec(), std::cmp::Reverse(index)), None);
                        }
                    }
                    1 => {
                        entries.insert(index, log::<H>(data)?);
                    }
                    _ => return Err(bad()),
                }
            }
            b'i' if tag == 0 => {
                // Index entries must address earlier block boundaries, not arbitrary bytes.
                if !layout.blocks.contains_key(&data.var()?) {
                    return Err(bad());
                }
            }
            b'o' => {
                if key.len() != layout.object_len || key.len() > H::LEN {
                    return Err(bad());
                }
                let count = if tag == 0 { data.len()? } else { tag };
                let mut pos = 0u64;
                for i in 0..count {
                    let delta = data.var()?;
                    if i != 0 && delta == 0 {
                        return Err(bad());
                    }
                    pos = pos.checked_add(delta).ok_or_else(bad)?;
                    if layout.blocks.get(&pos) != Some(&b'r') {
                        return Err(bad());
                    }
                }
            }
            _ => return Err(bad()),
        }
        Ok(())
    }

    fn block(&mut self, kind: u8, payload: &[u8], base: usize, layout: &Layout, key: &mut Vec<u8>) -> Result<()> {
        let (body, count) = payload.split_last_chunk::<2>().ok_or_else(bad)?;
        let count = usize::from(u16::from_be_bytes(*count));
        let end = seek::block::records_end(body.len(), count).ok_or_else(bad)?;
        let (records, offsets) = body.split_at_checked(end).ok_or_else(bad)?;
        let mut restarts = Input(offsets);
        let mut next = Some(restarts.u24()?);
        if next != Some(base) {
            return Err(bad());
        }
        let mut input = Input(records);
        while !input.0.is_empty() {
            let offset = base.checked_add(end.checked_sub(input.0.len()).ok_or_else(bad)?).ok_or_else(bad)?;
            let prefix = input.len()?;
            if next == Some(offset) {
                if prefix != 0 {
                    return Err(bad());
                }
                next = if restarts.0.is_empty() { None } else { Some(restarts.u24()?) };
            }
            let value = input.len()?;
            next_key(key, prefix, input.take(value >> 3)?)?;
            self.record(kind, value & 7, key, &mut input, layout)?;
        }
        if next.is_some() {
            return Err(bad());
        }
        Ok(())
    }

    pub(super) fn apply(&mut self, bytes: &[u8]) -> Result<()> {
        let mut input = Input(bytes);
        if input.take(4)? != b"REFT" {
            return Err(bad());
        }
        let version = input.byte()?;
        let size = input.u24()?;
        let min = u64::from_be_bytes(input.array()?);
        let max = u64::from_be_bytes(input.array()?);
        check_range(self.min.map(|_| self.max), min, max)?;
        self.min.get_or_insert(min);
        self.max = max;
        let header: usize = match version {
            1 if H::LEN == 20 => 24,
            2 => {
                let id = input.take(4)?;
                if id != (if H::LEN == 20 { b"sha1" } else { b"s256" }) {
                    return Err(bad());
                }
                28
            }
            _ => return Err(bad()),
        };
        let (body, footer) =
            bytes.split_at_checked(bytes.len().checked_sub(header + 44).ok_or_else(bad)?).ok_or_else(bad)?;
        let (fields, crc) = footer.split_last_chunk::<4>().ok_or_else(bad)?;
        if fields.get(..header) != body.get(..header) || crc32fast::hash(fields) != u32::from_be_bytes(*crc) {
            return Err(bad());
        }
        let mut footer = Input(fields.get(header..).ok_or_else(bad)?);
        let ref_index = u64::from_be_bytes(footer.array()?);
        let objects = u64::from_be_bytes(footer.array()?);
        let obj_index = u64::from_be_bytes(footer.array()?);
        let logs = u64::from_be_bytes(footer.array()?);
        let log_index = u64::from_be_bytes(footer.array()?);
        let mut layout = Layout { blocks: Default::default(), object_len: (objects & 31) as usize, min };
        let mut blocks = Input(body);
        let mut skip = header;
        let mut reference = Vec::new();
        let mut object = Vec::new();
        let mut log = Vec::new();
        let mut index = Vec::new();
        let mut root = false;
        while !blocks.0.is_empty() {
            let pos = body.len().checked_sub(blocks.0.len()).ok_or_else(bad)? as u64;
            blocks.take(skip)?;
            let kind = blocks.byte()?;
            // Only the top level has an explicit start. Its siblings continue
            // one key stream; lower levels may repeat keys across levels.
            if kind != b'i' || !root {
                index.clear();
                root = kind == b'i' && [ref_index, obj_index, log_index].contains(&pos);
            }
            let len = blocks.u24()?;
            let base = skip.checked_add(4).ok_or_else(bad)?;
            let n = len.checked_sub(base).ok_or_else(bad)?;
            if kind == b'g' {
                // DEFLATE can produce at most 258 bytes from a two-bit match.
                if n > blocks.0.len().saturating_mul(1032) {
                    return Err(bad());
                }
                let mut z = Inflate::new(true, 15);
                let mut out = vec![0; n.checked_add(1).ok_or_else(bad)?];
                let status = z.decompress(blocks.0, &mut out, InflateFlush::Finish).map_err(|_| bad())?;
                if status != Status::StreamEnd || usize::try_from(z.total_out()).ok() != Some(n) {
                    return Err(bad());
                }
                blocks.take(usize::try_from(z.total_in()).map_err(|_| bad())?)?;
                self.block(kind, out.get(..n).ok_or_else(bad)?, base, &layout, &mut log)?;
            } else {
                let key = match kind {
                    b'r' => &mut reference,
                    b'o' => &mut object,
                    b'i' => &mut index,
                    _ => return Err(bad()),
                };
                self.block(kind, blocks.take(n)?, base, &layout, key)?;
                if blocks.0.first() == Some(&0) {
                    let pad = size.checked_sub(len).ok_or_else(bad)?;
                    if blocks.take(pad)?.iter().any(|b| *b != 0) {
                        return Err(bad());
                    }
                }
            }
            layout.blocks.insert(pos, kind);
            skip = 0;
        }
        layout.check(ref_index, b'i')?;
        layout.check(objects >> 5, b'o')?;
        layout.check(obj_index, b'i')?;
        layout.check(logs, b'g')?;
        layout.check(log_index, b'i')
    }
}
