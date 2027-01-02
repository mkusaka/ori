pub(super) mod seek;
use self::seek::block::Payload;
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
        seek::block::bytes(&mut self.0, n).ok_or_else(bad)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.take(N)?.try_into().map_err(|_| bad())
    }
    fn byte(&mut self) -> Result<u8> {
        Ok(u8::from_be_bytes(self.array()?))
    }
    fn u24(&mut self) -> Result<usize> {
        let (value, rest) = seek::block::take(self.0).ok_or_else(bad)?;
        self.0 = rest;
        Ok(value)
    }
    fn var(&mut self) -> Result<u64> {
        seek::block::var(&mut self.0).ok_or_else(bad)
    }
    fn len(&mut self) -> Result<usize> {
        seek::block::len(&mut self.0).ok_or_else(bad)
    }
    fn string(&mut self) -> Result<&'a [u8]> {
        let n = self.len()?;
        self.take(n)
    }
    fn id<H: HashKind>(&mut self) -> Result<Id<H>> {
        Id::from_bytes(self.take(H::LEN)?).ok_or_else(bad)
    }
    #[inline]
    fn payload<H: HashKind>(&mut self, tag: usize) -> Result<Payload<'a>> {
        let kind = seek::block::reference(tag).ok_or_else(bad)?;
        seek::block::payload(&mut self.0, kind, H::LEN).ok_or_else(bad)
    }
}

#[inline]
fn target<H: HashKind>(payload: Payload<'_>) -> Result<Option<Target<H>>> {
    let id = |s: &[u8]| Id::from_bytes(s).ok_or_else(bad);
    Ok(match payload {
        Payload::Delete => None,
        Payload::Direct(value) => Some(Target::Direct(id(value)?, Peel::Unknown)),
        Payload::Peeled(value, peeled) => Some(Target::Direct(id(value)?, Peel::Peeled(id(peeled)?))),
        Payload::Symbolic(name) => Some(Target::Symbolic(RefName::stored(name)?.to_vec())),
    })
}

fn log_key(key: &[u8]) -> Result<(&[u8], u64)> {
    let (name, suffix) = key.split_at_checked(key.len().checked_sub(9).ok_or_else(bad)?).ok_or_else(bad)?;
    RefName::stored(name)?;
    let mut suffix = Input(suffix);
    if suffix.byte()? != 0 {
        return Err(bad());
    }
    Ok((name, !u64::from_be_bytes(suffix.array()?)))
}

fn log_payload<H: HashKind>(tag: usize, data: &mut Input<'_>, retain: bool) -> Result<(bool, Option<Vec<u8>>)> {
    if tag == 0 {
        return Ok((false, None));
    }
    if tag != 1 {
        return Err(bad());
    }
    let old = data.id::<H>()?;
    let new = data.id::<H>()?;
    let name = data.string()?;
    let email = data.string()?;
    let time = data.var()?;
    let offset = i16::from_be_bytes(data.array()?);
    let sign = if offset < 0 { '-' } else { '+' };
    let minutes = offset.unsigned_abs();
    let msg = data.string()?;
    if !retain {
        return Ok((true, None));
    }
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
    Ok((true, Some(line)))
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

fn next_key(key: &mut Vec<u8>, prefix: usize, input: &mut Input<'_>) -> Result<usize> {
    let (suffix, tag) = seek::block::suffix(&mut input.0).ok_or_else(bad)?;
    seek::block::ordered(key, prefix, suffix, |a, b| a < b).map_err(|error| match error {
        seek::block::KeyError::Invalid => bad(),
        seek::block::KeyError::Order => Error::corrupt("duplicate or out-of-order reftable key"),
    })?;
    Ok(tag)
}

#[test]
fn compressed_tombstone_removes_only_the_extended_key_at_the_last_update() -> Result<()> {
    use fori_core::Sha1;
    let mut first = b"refs/heads/".to_vec();
    first.resize(128, b'a');
    let mut second = first.clone();
    second.push(b'b');
    let layout = Layout { blocks: Default::default(), object_len: 0, min: 7 };
    // A 128-byte direct key followed by a deletion retaining all 128 bytes.
    let mut body = vec![0, 0x87, 1];
    body.extend_from_slice(&first);
    body.push(0);
    body.extend_from_slice(&[1; 20]);
    for (record, accepted) in [
        (&[0x80, 0, 8, b'b', 0x80, 0][..], true),
        (&[0x80, 0, 8, b'b', 0x80, 1], false), // above max
        (&[0x80, 0, 12, b'b', 0], false),      // reserved tag
        (&[0x80, 0, 0, 0], false),             // duplicate key
        (&[0x80, 0, 16, b'b'], false),         // truncated suffix
        (&[0x80, 0, 8, b'b', 0x80], false),    // truncated delta
    ] {
        let mut snapshot = Snapshot::<Sha1> { max: 135, tombstones: Some(Default::default()), ..Default::default() };
        snapshot.refs.insert(second.clone(), (5, Target::Symbolic(first.clone())));
        let mut payload = body.clone();
        payload.extend_from_slice(record);
        payload.extend_from_slice(&[0, 0, 28, 0, 1]);
        let result = snapshot.block(b'r', &payload, 28, &layout, &mut Vec::new());
        assert_eq!(result.is_ok(), accepted);
        assert!(matches!(snapshot.refs.get(&first), Some((7, Target::Direct(..)))));
        assert_eq!(snapshot.refs.contains_key(&second), !accepted);
        let dead = snapshot.tombstones.ok_or_else(bad)?;
        assert_eq!(dead.refs.get(&second), accepted.then_some(&(135, None)));
    }
    Ok(())
}

#[test]
fn restart_after_peeled_ids_consumes_the_symbolic_target_before_the_next_key() -> Result<()> {
    use fori_core::Sha1;
    let layout = Layout { blocks: Default::default(), object_len: 0, min: 7 };
    let mut body = b"\0\x62refs/heads/a\0".to_vec();
    body.extend_from_slice(&[1; 20]);
    let interior = body.len() + 28;
    let mut peeled = [2; 20];
    peeled[0] = 0;
    body.extend_from_slice(&peeled);
    let restart = body.len() + 28;
    body.extend_from_slice(b"\0\x63refs/heads/b\x01\x80\0");
    let mut name = b"refs/heads/".to_vec();
    name.resize(128, b'x');
    body.extend_from_slice(&name);
    body.extend_from_slice(b"\x0b\x09c\x02");
    body.extend_from_slice(&[3; 20]);
    for offset in [restart, interior] {
        let mut payload = body.clone();
        payload.extend_from_slice(&[0, 0, 28, 0, 0, offset as u8, 0, 2]);
        let mut snapshot = Snapshot::<Sha1> { max: 9, ..Default::default() };
        let result = snapshot.block(b'r', &payload, 28, &layout, &mut Vec::new());
        if offset == interior {
            assert!(result.is_err());
            continue;
        }
        result?;
        let id = |s: &[u8]| Id::from_bytes(s).ok_or_else(bad);
        let get = |key: &[u8]| snapshot.refs.get(key).ok_or_else(bad);
        assert_eq!(get(b"refs/heads/a")?, &(7, Target::Direct(id(&[1; 20])?, Peel::Peeled(id(&peeled)?))));
        assert_eq!(get(b"refs/heads/b")?, &(8, Target::Symbolic(name.clone())));
        assert_eq!(get(b"refs/heads/c")?, &(9, Target::Direct(id(&[3; 20])?, Peel::Unknown)));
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
                let index = seek::block::update(layout.min, self.max, data.var()?).ok_or_else(bad)?;
                let value = target(data.payload::<H>(tag)?)?;
                if self.validation_only {
                    return Ok(());
                }
                let Some(target) = value else {
                    self.refs.remove(key);
                    #[cfg(test)]
                    if let Some(dead) = &mut self.tombstones {
                        dead.refs.insert(key.to_vec(), (index, None));
                    }
                    return Ok(());
                };
                self.refs.insert(key.to_vec(), (index, target));
            }
            b'g' => {
                let (name, index) = log_key(key)?;
                let (_, line) = log_payload::<H>(tag, data, !self.validation_only)?;
                if !self.validation_only {
                    let entries = self.logs.entry(name.to_vec()).or_default();
                    if let Some(line) = line {
                        entries.insert(index, line);
                    } else {
                        entries.remove(&index);
                    }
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
        let (records, offsets) = seek::block::frame(payload).ok_or_else(bad)?;
        let (first, mut restarts) = seek::block::take(offsets).ok_or_else(bad)?;
        if first != base {
            return Err(bad());
        }
        let mut next = Some(first);
        let end = records.len();
        let mut input = Input(records);
        while !input.0.is_empty() {
            let offset = base.checked_add(end.checked_sub(input.0.len()).ok_or_else(bad)?).ok_or_else(bad)?;
            let prefix = input.len()?;
            (next, restarts) = seek::block::advance(next, restarts, offset, prefix).ok_or_else(bad)?;
            let tag = next_key(key, prefix, &mut input)?;
            self.record(kind, tag, key, &mut input, layout)?;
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
