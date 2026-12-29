//! Copy ranges of already-compressed entries. An offset delta survives a
//! move unchanged iff its base moved by the same distance. After a gap we
//! rewrite just its header. A missing base breaks the run, not the pack.
use super::{Output, PackOptions, invalid};
use crate::{
    PackIndex,
    pack::{self, Entry},
};
use fori_core::{Error, HashKind, Id, Result};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::Write,
    os::unix::fs::FileExt,
};

const BLOCK: usize = 512 * 1024;
struct Record<H: HashKind> {
    id: Id<H>,
    start: u64,
    end: u64,
    crc: u32,
}
pub(super) struct Source<'a, H: HashKind> {
    index: &'a PackIndex<H>,
    file: File,
    records: Vec<Record<H>>,
}
struct Written<H: HashKind> {
    id: Id<H>,
    pos: u64,
    depth: usize,
}

impl<'a, H: HashKind> Source<'a, H> {
    // A pinned descriptor and v2 CRCs bind each range to this index, even
    // if a simultaneous repack removes the file before writing starts.
    pub(super) fn select(index: &'a PackIndex<H>, wanted: &mut HashSet<Id<H>>) -> Result<Option<Self>> {
        if index.count() == 0 || wanted.is_empty() || index.crc(0)?.is_none() {
            return Ok(None);
        }
        if wanted.len() >= 64 {
            index.bulk()?;
        }
        let mut selected = Vec::new();
        if wanted.len() < index.count() / 8 {
            // The sort below restores physical order before any emission.
            #[allow(clippy::iter_over_hash_type)]
            for &id in wanted.iter() {
                if let Some(pos) = index.find(&id)? {
                    selected.push((pos, id));
                }
            }
        } else {
            for &(pos, row) in index.reverse()? {
                let id = index.id(row)?;
                if wanted.contains(&id) {
                    selected.push((pos, id));
                }
            }
        }
        if selected.is_empty() {
            return Ok(None);
        }
        let file = match File::open(&index.path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(Error::io("open pack", &index.path, e)),
        };
        let err = |e| Error::io("read pack", &index.path, e);
        let end = file.metadata().map_err(err)?.len().checked_sub(H::LEN as u64).ok_or_else(invalid)?;
        let mut trailer = H::Bytes::default();
        file.read_exact_at(trailer.as_mut(), end).map_err(err)?;
        let mut header = [0; 12];
        file.read_exact_at(&mut header, 0).map_err(err)?;
        if trailer.as_ref() != index.checksum().as_bytes()
            || !matches!(header.get(..8), Some(b"PACK\0\0\0\x02" | b"PACK\0\0\0\x03"))
            || header.get(8..) != Some((index.count() as u32).to_be_bytes().as_slice())
        {
            return Ok(None);
        }
        index.verify_checksum()?;
        let order = index.reverse()?;
        selected.sort_unstable_by_key(|&(pos, _)| pos);
        let mut records = Vec::with_capacity(selected.len());
        let mut rank = 0usize;
        for (start, id) in selected {
            let tail = order.get(rank..).ok_or_else(invalid)?;
            if tail.first().is_none_or(|r| r.0 != start) {
                rank += tail.binary_search_by_key(&start, |r| r.0).map_err(|_| invalid())?;
            }
            let &(_, row) = order.get(rank).ok_or_else(invalid)?;
            rank += 1;
            let next = order.get(rank).map_or(end, |r| r.0);
            if start < 12 || next > end || next <= start || index.id(row)? != id || !wanted.remove(&id) {
                return Err(invalid());
            }
            records.push(Record { id, start, end: next, crc: index.crc(row)?.ok_or_else(invalid)? });
        }
        Ok(Some(Self { index, file, records }))
    }
    pub(super) fn copy(
        &self,
        opts: &PackOptions,
        out: &mut Output<H, impl Write>,
        fallback: &mut Vec<Id<H>>,
        buf: &mut [u8],
    ) -> Result<()> {
        // Only an index checked against resolved IDs can supply rows to
        // the installer. A valid CRC alone authenticates no object name.
        if out.rows.is_some() {
            self.index.verify_file(&self.file)?;
        }
        let mut written = HashMap::with_capacity(self.records.len());
        let mut rest = self.records.as_slice();
        while let Some(first) = rest.first() {
            let start = first.start;
            let ceiling = start.saturating_add(buf.len() as u64);
            // Coalesce nearby reads, but do not read through a large
            // excluded object just to fetch its small neighbours.
            let mut previous = start;
            let count = rest
                .iter()
                .take_while(|r| {
                    let near = r.start.saturating_sub(previous) <= 16 * 1024;
                    previous = r.end;
                    near && r.end <= ceiling
                })
                .count();
            if count == 0 {
                // A single large entry is streamed instead of sizing a
                // buffer from a pair of offsets in an untrusted index.
                self.large(first, opts, out, &mut written, fallback, buf)?;
                rest = rest.get(1..).ok_or_else(invalid)?;
                continue;
            }
            let (group, tail) = rest.split_at(count);
            rest = tail;
            let size = group.last().ok_or_else(invalid)?.end.checked_sub(start).ok_or_else(invalid)?;
            let bytes = buf.get_mut(..size as usize).ok_or_else(invalid)?;
            self.file.read_exact_at(bytes, start).map_err(|e| Error::io("read pack", &self.index.path, e))?;
            let mut span = 0..0;
            for rec in group {
                let a = (rec.start - start) as usize;
                let b = (rec.end - start) as usize;
                let raw = bytes.get(a..b).ok_or_else(invalid)?;
                if crc32fast::hash(raw) != rec.crc {
                    return Err(Error::corrupt("bad packed object CRC"));
                }
                if a != span.end {
                    flush(out, bytes, &mut span)?;
                    span = a..a;
                }
                let pos = out.pos.checked_add(span.len() as u64).ok_or_else(invalid)?;
                let Some(item) = self.locate(rec, raw, opts, pos, &written)? else {
                    fallback.push(rec.id);
                    flush(out, bytes, &mut span)?;
                    continue;
                };
                if let Some(delta) = item.rewrite {
                    flush(out, bytes, &mut span)?;
                    out.delta_header(delta.id, delta.pos, delta.size)?;
                    span.start = a.checked_add(delta.skip).ok_or_else(invalid)?;
                    out.encoded_row(rec.id, pos, raw.get(delta.skip..).ok_or_else(invalid)?);
                } else {
                    out.row(rec.id, pos, rec.crc);
                }
                span.end = b;
                out.stats.record(item.location.depth != 0, true);
                written.insert(rec.start, item.location);
            }
            flush(out, bytes, &mut span)?;
        }
        Ok(())
    }
    fn locate(
        &self,
        rec: &Record<H>,
        mut raw: &[u8],
        opts: &PackOptions,
        pos: u64,
        written: &HashMap<u64, Written<H>>,
    ) -> Result<Option<CopyEntry<H>>> {
        let length = raw.len();
        let (entry, size) = pack::header::<H>(&mut raw, rec.start)?;
        let mut item = CopyEntry { location: Written { id: rec.id, pos, depth: 0 }, rewrite: None };
        let (base, ofs) = match entry {
            Entry::Whole(_) => return Ok(Some(item)),
            Entry::Ofs(at) => (at, true),
            Entry::Ref(id) => (self.index.find(&id)?.ok_or_else(invalid)?, false),
        };
        let Some(parent) = written.get(&base) else { return Ok(None) };
        if !opts.reuse_deltas || parent.depth >= opts.depth {
            return Ok(None);
        }
        item.location.depth = parent.depth + 1;
        if ofs && (!opts.delta_base_offset || rec.start.checked_sub(base) != pos.checked_sub(parent.pos)) {
            item.rewrite = Some(Rewrite {
                id: parent.id,
                pos: opts.delta_base_offset.then_some(parent.pos),
                size: usize::try_from(size).map_err(|_| invalid())?,
                skip: length - raw.len(),
            });
        }
        Ok(Some(item))
    }
    fn large(
        &self,
        rec: &Record<H>,
        opts: &PackOptions,
        out: &mut Output<H, impl Write>,
        written: &mut HashMap<u64, Written<H>>,
        fallback: &mut Vec<Id<H>>,
        buf: &mut [u8],
    ) -> Result<()> {
        let mut crc = crc32fast::Hasher::new();
        let pos = out.pos;
        let mut rewritten = None;
        let mut at = rec.start;
        while at < rec.end {
            let n = (rec.end - at).min(buf.len() as u64) as usize;
            let bytes = buf.get_mut(..n).ok_or_else(invalid)?;
            self.file.read_exact_at(bytes, at).map_err(|e| Error::io("read pack", &self.index.path, e))?;
            crc.update(bytes);
            let mut skip = 0;
            if at == rec.start {
                let Some(item) = self.locate(rec, bytes, opts, out.pos, written)? else {
                    fallback.push(rec.id);
                    return Ok(());
                };
                if let Some(delta) = item.rewrite {
                    out.delta_header(delta.id, delta.pos, delta.size)?;
                    rewritten = out.header_crc();
                    skip = delta.skip;
                }
                out.stats.record(item.location.depth != 0, true);
                written.insert(at, item.location);
            }
            let payload = bytes.get(skip..).ok_or_else(invalid)?;
            if let Some(hash) = &mut rewritten {
                hash.update(payload);
            }
            out.send(payload)?;
            at += n as u64;
        }
        if crc.finalize() != rec.crc {
            return Err(Error::corrupt("bad packed object CRC"));
        }
        out.row(rec.id, pos, rewritten.map_or(rec.crc, crc32fast::Hasher::finalize));
        Ok(())
    }
}
struct CopyEntry<H: HashKind> {
    location: Written<H>,
    rewrite: Option<Rewrite<H>>,
}
struct Rewrite<H: HashKind> {
    id: Id<H>,
    pos: Option<u64>,
    size: usize,
    skip: usize,
}
fn flush<H: HashKind>(out: &mut Output<H, impl Write>, bytes: &[u8], span: &mut std::ops::Range<usize>) -> Result<()> {
    if span.start < span.end {
        out.send(bytes.get(span.clone()).ok_or_else(invalid)?)?;
        span.start = span.end;
    }
    Ok(())
}
pub(super) fn buffer() -> Vec<u8> {
    vec![0; BLOCK]
}
