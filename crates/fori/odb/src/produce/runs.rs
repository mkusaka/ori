//! Copy ranges of already-compressed entries. An offset delta survives a
//! move unchanged iff its base moved by the same distance. After a gap we
//! rewrite just its header. A missing base breaks the run, not the pack.
mod complete;
use super::{Output, PackOptions, families::Fallbacks, invalid};
use crate::{
    PackIndex,
    pack::{self, Entry},
};
use complete::Complete;
use fori_core::{Error, HashKind, Id, Result};
use std::{
    collections::{BTreeMap, HashSet},
    fs::File,
    io::Write,
    num::NonZeroU64,
    os::unix::fs::FileExt,
};

const BLOCK: usize = 512 * 1024;
// The index is pinned and resident. Keep its row instead of duplicating
// every object name; ordinary stdout runs need no names after selection.
struct Record {
    start: u64,
    end: u64,
    row: u32,
    crc: u32,
}
impl Record {
    fn new<H: HashKind>(index: &PackIndex<H>, start: u64, row: usize, next: u64, end: u64) -> Result<Self> {
        if start < 12 || next > end || next <= start {
            return Err(invalid());
        }
        Ok(Self {
            start,
            end: next,
            row: u32::try_from(row).map_err(|_| invalid())?,
            crc: index.crc(row)?.ok_or_else(invalid)?,
        })
    }
    fn whole<H: HashKind>(&self, bytes: &[u8], start: u64) -> Result<bool> {
        let mut raw = self.checked(bytes, (self.start - start) as usize, (self.end - start) as usize)?;
        Ok(matches!(pack::header::<H>(&mut raw, self.start)?.0, Entry::Whole(_)))
    }
    fn checked<'a>(&self, bytes: &'a [u8], from: usize, to: usize) -> Result<&'a [u8]> {
        let raw = bytes.get(from..to).ok_or_else(invalid)?;
        if crc32fast::hash(raw) != self.crc {
            return Err(Error::corrupt("bad packed object CRC"));
        }
        Ok(raw)
    }
}
pub(super) struct Source<'a, H: HashKind> {
    index: &'a PackIndex<H>,
    file: File,
    records: Vec<Record>,
    complete: Option<Complete>,
}
struct Written {
    pos: NonZeroU64,
    depth: usize,
}
#[derive(Default)]
struct Positions {
    written: Vec<Option<Written>>,
    forward: BTreeMap<usize, usize>,
}

impl<'a, H: HashKind> Source<'a, H> {
    // A pinned descriptor and v2 CRCs bind each range to this index, even
    // if a simultaneous repack removes the file before writing starts.
    pub(super) fn select(
        index: &'a PackIndex<H>,
        wanted: &mut HashSet<&Id<H>>,
        depth: Option<usize>,
    ) -> Result<Option<Self>> {
        if index.count() == 0 || wanted.is_empty() || index.crc(0)?.is_none() {
            return Ok(None);
        }
        if wanted.len() >= 64 {
            index.bulk()?;
        }
        let mut selected = Vec::new();
        let sparse = wanted.len() < index.count() / 8;
        if sparse {
            // The sort below restores physical order before any emission.
            #[allow(clippy::iter_over_hash_type)]
            for &id in wanted.iter() {
                if let Some(pos) = index.find(id)? {
                    selected.push(pos);
                }
            }
            if selected.is_empty() {
                return Ok(None);
            }
            selected.sort_unstable();
        }
        let Some((file, end)) = Self::open(index)? else { return Ok(None) };
        let order = index.reverse()?;
        let count = if sparse { selected.len() } else { wanted.len().min(order.len()) };
        // A complete checked source needs neither selected records nor
        // destination offsets. On a miss, remember the prefix already
        // removed in name order when resuming in physical order below.
        let mut prefix = 0;
        if count == order.len()
            && let (Some(limit), Some(checked)) = (depth, index.repack.get())
            && !checked.has_ref
            && checked.max_depth != u8::MAX
            && usize::from(checked.max_depth) <= limit
        {
            while prefix < count && wanted.remove(&index.id(prefix)?) {
                prefix += 1;
            }
            if prefix == count {
                let complete = Some(Complete { end, deltas: checked.deltas });
                return Ok(Some(Self { index, file, records: Vec::new(), complete }));
            }
        }
        let mut records = Vec::with_capacity(count);
        let mut take = |rank: usize, start: u64, row: usize| -> Result<()> {
            if row >= prefix && !wanted.remove(&index.id(row)?) {
                return if sparse { Err(invalid()) } else { Ok(()) };
            }
            records.push(Record::new(index, start, row, order.get(rank + 1).map_or(end, |r| r.0), end)?);
            Ok(())
        };
        if sparse {
            for start in selected {
                let rank = order.binary_search_by_key(&start, |r| r.0).map_err(|_| invalid())?;
                let &(_, row) = order.get(rank).ok_or_else(invalid)?;
                take(rank, start, row)?;
            }
        } else {
            for (rank, &(start, row)) in order.iter().enumerate() {
                take(rank, start, row)?;
            }
        }
        Ok((!records.is_empty()).then_some(Self { index, file, records, complete: None }))
    }
    fn open(index: &PackIndex<H>) -> Result<Option<(File, u64)>> {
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
        Ok(Some((file, end)))
    }
    // A tree traversal often names a contiguous run of whole blobs in
    // physical order. Exact row matches and a strictly ordered index prove
    // uniqueness without a selection set or per-object output records.
    pub(super) fn ordered(index: &PackIndex<H>, ids: &[Id<H>]) -> Result<Option<Vec<u8>>> {
        if ids.len() < 64 || ids.len() > index.count() || ids.len() < index.count() / 2 || index.crc(0)?.is_none() {
            return Ok(None);
        }
        index.bulk()?;
        let Some(start) = index.find(ids.first().ok_or_else(invalid)?)? else { return Ok(None) };
        let order = index.reverse()?;
        let rank = order.binary_search_by_key(&start, |r| r.0).map_err(|_| invalid())?;
        let Some(rows) = order.get(rank..).and_then(|rows| rows.get(..ids.len())) else { return Ok(None) };
        // Rule out multi-read spans before walking a long list of names.
        if rows.last().is_none_or(|r| r.0 - start >= BLOCK as u64) {
            return Ok(None);
        }
        for (id, &(_, row)) in ids.iter().zip(rows) {
            if index.id(row)? != *id {
                return Ok(None);
            }
        }
        let Some((file, end)) = Self::open(index)? else { return Ok(None) };
        let limit = order.get(rank + rows.len()).map_or(end, |r| r.0);
        let len = limit.checked_sub(start).filter(|_| start >= 12 && limit <= end).ok_or_else(invalid)?;
        if len > BLOCK as u64 {
            return Ok(None);
        }
        index.verify_names()?;
        let mut bytes = vec![0; len as usize];
        file.read_exact_at(&mut bytes, start).map_err(|e| Error::io("read pack", &index.path, e))?;
        for (i, &(at, row)) in rows.iter().enumerate() {
            let rec = Record::new(index, at, row, rows.get(i + 1).map_or(limit, |r| r.0), end)?;
            if !rec.whole::<H>(&bytes, start)? {
                return Ok(None);
            }
        }
        Ok(Some(bytes))
    }
    pub(super) fn checks(&self, index: &PackIndex<H>) -> bool {
        self.complete.is_some() && std::ptr::eq(self.index, index)
    }
    pub(super) fn full_run(&self) -> Option<Id<H>> {
        (self.complete.is_some() || self.records.len() == self.index.count()).then(|| self.index.checksum())
    }
    pub(super) fn copy(
        &self,
        opts: &PackOptions,
        out: &mut Output<H, impl Write>,
        fallback: &mut Fallbacks<H>,
        buf: &mut Vec<u8>,
    ) -> Result<()> {
        fallback.next_source();
        // Only a guarded repack source can use the v2 check. Other
        // installed rows still require a full scan of the pinned file.
        if out.rows.is_some() {
            self.index.check_pinned(&self.file)?;
        }
        if let Some(run) = &self.complete {
            return self.complete_run(out, buf, run, opts.threads);
        }
        // Rows are already in physical order. Only a delta needs a
        // lookup, and its base must precede it in the destination.
        let mut positions = Positions::default();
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
                positions.written.reserve(rest.len());
                let location = self.stream(first, opts, out, &mut positions, fallback, buf)?;
                positions.written.push(location);
                rest = rest.get(1..).ok_or_else(invalid)?;
                continue;
            }
            let (group, tail) = rest.split_at(count);
            rest = tail;
            let size = group.last().ok_or_else(invalid)?.end.checked_sub(start).ok_or_else(invalid)?;
            let bytes = buf.get_mut(..size as usize).ok_or_else(invalid)?;
            self.file.read_exact_at(bytes, start).map_err(|e| Error::io("read pack", &self.index.path, e))?;
            // A contiguous selection of whole objects can be sent in
            // one write without building a table of destination offsets.
            if group.len() == self.records.len() && out.rows.is_none() && self.whole_span(bytes, start)? {
                out.stats.reused += group.len();
                return out.send(bytes);
            }
            positions.written.reserve(group.len() + rest.len());
            let mut span = 0..0;
            for rec in group {
                let a = (rec.start - start) as usize;
                let b = (rec.end - start) as usize;
                let raw = rec.checked(bytes, a, b)?;
                if a != span.end {
                    flush(out, bytes, &mut span)?;
                    span = a..a;
                }
                let pos = out.pos.checked_add(span.len() as u64).ok_or_else(invalid)?;
                let decision = self.locate(rec, raw, opts, pos, &positions)?;
                let Decision::Copy(item) = decision else {
                    if let Decision::Wait(parent) = decision {
                        positions.forward.insert(positions.written.len(), parent);
                    } else {
                        fallback.miss(self.index, self.index.id(rec.row as usize)?, rec.start, raw, opts.depth)?;
                    }
                    positions.written.push(None);
                    flush(out, bytes, &mut span)?;
                    continue;
                };
                if let Some(delta) = item.rewrite {
                    flush(out, bytes, &mut span)?;
                    out.delta_header(delta.id, delta.pos, delta.size)?;
                    span.start = a.checked_add(delta.skip).ok_or_else(invalid)?;
                    if out.rows.is_some() {
                        let id = self.index.id(rec.row as usize)?;
                        out.encoded_row(id, pos, raw.get(delta.skip..).ok_or_else(invalid)?);
                    }
                } else if out.rows.is_some() {
                    out.row(self.index.id(rec.row as usize)?, pos, rec.crc);
                }
                span.end = b;
                out.stats.record(item.location.depth != 0, true);
                positions.written.push(Some(item.location));
            }
            flush(out, bytes, &mut span)?;
        }
        // Only delayed chains need a second read. Follow each to its
        // base, then stream in dependency order, checking every CRC.
        // Removing each edge on discovery bounds work even on cycles.
        let mut chain = Vec::new();
        while let Some((slot, mut base)) = positions.forward.pop_first() {
            chain.push(slot);
            while let Some(parent) = positions.forward.remove(&base) {
                chain.push(base);
                base = parent;
            }
            while let Some(slot) = chain.pop() {
                let rec = self.records.get(slot).ok_or_else(invalid)?;
                let location = self.stream(rec, opts, out, &mut positions, fallback, buf)?;
                *positions.written.get_mut(slot).ok_or_else(invalid)? = location;
            }
        }
        Ok(())
    }
    fn whole_span(&self, bytes: &[u8], start: u64) -> Result<bool> {
        let mut at = start;
        for rec in &self.records {
            if rec.start != at || !rec.whole::<H>(bytes, start)? {
                return Ok(false);
            }
            at = rec.end;
        }
        Ok(true)
    }
    fn locate(
        &self,
        rec: &Record,
        mut raw: &[u8],
        opts: &PackOptions,
        pos: u64,
        positions: &Positions,
    ) -> Result<Decision<H>> {
        let length = raw.len();
        let (entry, size) = pack::header::<H>(&mut raw, rec.start)?;
        let mut item =
            CopyEntry { location: Written { pos: NonZeroU64::new(pos).ok_or_else(invalid)?, depth: 0 }, rewrite: None };
        let (base, ofs) = match entry {
            Entry::Whole(_) => return Ok(Decision::Copy(item)),
            Entry::Ofs(at) => (at, true),
            Entry::Ref(id) => (self.index.find(&id)?.ok_or_else(invalid)?, false),
        };
        if !opts.reuse_deltas || opts.depth == 0 {
            return Ok(Decision::Rebuild);
        }
        let current = positions.written.len();
        let candidates = if ofs { self.records.get(..current).ok_or_else(invalid)? } else { &self.records };
        let Ok(slot) = candidates.binary_search_by_key(&base, |r| r.start) else { return Ok(Decision::Rebuild) };
        let Some(Some(parent)) = positions.written.get(slot) else {
            // Only a selected forward REF or a descendant of a delayed
            // entry can wait. Once all slots exist, never defer again.
            return Ok(if current < self.records.len() && (slot > current || positions.forward.contains_key(&slot)) {
                Decision::Wait(slot)
            } else {
                Decision::Rebuild
            });
        };
        if parent.depth >= opts.depth {
            return Ok(Decision::Rebuild);
        }
        item.location.depth = parent.depth + 1;
        if ofs != opts.delta_base_offset || ofs && rec.start.checked_sub(base) != pos.checked_sub(parent.pos.get()) {
            item.rewrite = Some(Rewrite {
                id: self.index.id(candidates.get(slot).ok_or_else(invalid)?.row as usize)?,
                pos: opts.delta_base_offset.then_some(parent.pos.get()),
                size: usize::try_from(size).map_err(|_| invalid())?,
                skip: length - raw.len(),
            });
        }
        Ok(Decision::Copy(item))
    }
    fn stream(
        &self,
        rec: &Record,
        opts: &PackOptions,
        out: &mut Output<H, impl Write>,
        positions: &mut Positions,
        fallback: &mut Fallbacks<H>,
        buf: &mut [u8],
    ) -> Result<Option<Written>> {
        let mut crc = crc32fast::Hasher::new();
        let pos = out.pos;
        let mut rewritten = None;
        let mut location = None;
        let mut at = rec.start;
        while at < rec.end {
            let n = (rec.end - at).min(buf.len() as u64) as usize;
            let bytes = buf.get_mut(..n).ok_or_else(invalid)?;
            self.file.read_exact_at(bytes, at).map_err(|e| Error::io("read pack", &self.index.path, e))?;
            crc.update(bytes);
            let mut skip = 0;
            if at == rec.start {
                match self.locate(rec, bytes, opts, out.pos, positions)? {
                    Decision::Copy(item) => {
                        if let Some(delta) = item.rewrite {
                            out.delta_header(delta.id, delta.pos, delta.size)?;
                            rewritten = out.header_crc();
                            skip = delta.skip;
                        }
                        out.stats.record(item.location.depth != 0, true);
                        location = Some(item.location);
                    }
                    Decision::Wait(parent) => {
                        positions.forward.insert(positions.written.len(), parent);
                        return Ok(None);
                    }
                    // Consume the entire CRC before handling a broken chain.
                    Decision::Rebuild => (),
                }
            }
            if location.is_some() {
                let payload = bytes.get(skip..).ok_or_else(invalid)?;
                if let Some(hash) = &mut rewritten {
                    hash.update(payload);
                }
                out.send(payload)?;
            }
            at += n as u64;
        }
        if crc.finalize() != rec.crc {
            return Err(Error::corrupt("bad packed object CRC"));
        }
        if location.is_none() {
            let id = self.index.id(rec.row as usize)?;
            let len = rec.end - rec.start;
            if len <= buf.len() as u64 {
                // A delayed child still fits here even if its own base
                // needs re-encoding. Attach it to that fallback family.
                let raw = buf.get(..len as usize).ok_or_else(invalid)?;
                fallback.miss(self.index, id, rec.start, raw, opts.depth)?;
            } else {
                fallback.root(id, rec.start);
            }
        } else if out.rows.is_some() {
            out.row(self.index.id(rec.row as usize)?, pos, rewritten.map_or(rec.crc, crc32fast::Hasher::finalize));
        }
        Ok(location)
    }
}
enum Decision<H: HashKind> {
    Copy(CopyEntry<H>),
    Wait(usize),
    Rebuild,
}
struct CopyEntry<H: HashKind> {
    location: Written,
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
pub(super) fn buffer<H: HashKind>(sources: &[Source<'_, H>]) -> Vec<u8> {
    let span = sources.iter().filter_map(|s| match &s.complete {
        Some(run) => run.end.checked_sub(12),
        None => s.records.last()?.end.checked_sub(s.records.first()?.start),
    });
    vec![0; span.max().unwrap_or(0).min(BLOCK as u64) as usize]
}
