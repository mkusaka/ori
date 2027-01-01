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
use std::{collections::HashSet, fs::File, io::Write, num::NonZeroU64, os::unix::fs::FileExt};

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
                if let Some((row, pos)) = index.find_row(id)? {
                    selected.push((pos, row, id));
                }
            }
            if selected.is_empty() {
                return Ok(None);
            }
            selected.sort_unstable_by_key(|&(pos, _, _)| pos);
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
            records.push(Record::new(index, start, row, order.get(rank + 1).map_or(end, |r| r.0), end)?);
            Ok(())
        };
        if sparse {
            for (start, row, id) in selected {
                let rank = order.binary_search_by_key(&start, |r| r.0).map_err(|_| invalid())?;
                // Prove the reverse slot agrees with the original exact name lookup.
                if order.get(rank) != Some(&(start, row)) || !wanted.remove(id) {
                    return Err(invalid());
                }
                take(rank, start, row)?;
            }
        } else {
            for (rank, &(start, row)) in order.iter().enumerate() {
                if row < prefix || wanted.remove(&index.id(row)?) {
                    take(rank, start, row)?;
                }
            }
        }
        Ok((!records.is_empty()).then_some(Self { index, file, records, complete: None }))
    }
    fn open(index: &PackIndex<H>) -> Result<Option<(File, u64)>> {
        let (file, meta) = match crate::open_pack_file(&index.path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(Error::io("open pack", &index.path, e)),
        };
        let err = |e| Error::io("read pack", &index.path, e);
        let end = meta.len().checked_sub(H::LEN as u64).ok_or_else(invalid)?;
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
    pub(super) fn remove_selected(&self, wanted: &mut HashSet<&Id<H>>) -> Result<()> {
        for rec in &self.records {
            wanted.remove(&self.index.id(rec.row as usize)?);
        }
        Ok(())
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
        earlier: Option<&mut std::collections::HashMap<Id<H>, usize>>,
    ) -> Result<()> {
        fallback.next_source();
        // Only retain depth, not bodies or offsets. REF_DELTA names its base.
        const MAX_BASES: usize = 16384;
        let earlier = earlier.filter(|seen| seen.len() < MAX_BASES);
        // Only a guarded repack source can use the v2 check. Other
        // installed rows still require a full scan of the pinned file.
        if out.rows.is_some() {
            self.index.check_pinned(&self.file)?;
        }
        if let Some(run) = &self.complete {
            let start = out.pos;
            self.complete_run(out, buf, run, opts.threads)?;
            out.stats.range_bytes += out.pos - start;
            return Ok(());
        }
        // Rows are already in physical order. Only a delta needs a
        // lookup, and its base must precede it in the destination.
        let mut written = Vec::new();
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
                written.reserve(rest.len());
                self.large(first, opts, out, &mut written, fallback, buf)?;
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
            if earlier.is_none()
                && group.len() == self.records.len()
                && out.rows.is_none()
                && self.whole_span(bytes, start)?
            {
                out.stats.reused += group.len();
                out.stats.range_bytes += bytes.len() as u64;
                return out.send(bytes);
            }
            written.reserve(group.len() + rest.len());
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
                let Some(item) = self.locate(rec, raw, opts, pos, &written, earlier.as_deref())? else {
                    written.push(None);
                    fallback.miss(self.index, self.index.id(rec.row as usize)?, rec.start, raw, opts.depth)?;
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
                written.push(Some(item.location));
            }
            flush(out, bytes, &mut span)?;
        }
        if let Some(seen) = earlier {
            for (rec, location) in self.records.iter().zip(written).take(MAX_BASES - seen.len()) {
                if let Some(location) = location {
                    seen.insert(self.index.id(rec.row as usize)?, location.depth);
                }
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
        written: &[Option<Written>],
        earlier: Option<&std::collections::HashMap<Id<H>, usize>>,
    ) -> Result<Option<CopyEntry<H>>> {
        let length = raw.len();
        let (entry, size) = pack::header::<H>(&mut raw, rec.start)?;
        let mut item =
            CopyEntry { location: Written { pos: NonZeroU64::new(pos).ok_or_else(invalid)?, depth: 0 }, rewrite: None };
        let (base, ofs) = match entry {
            Entry::Whole(_) => return Ok(Some(item)),
            Entry::Ofs(at) => (at, true),
            Entry::Ref(id) => {
                let base = self.index.find(&id)?.ok_or_else(invalid)?;
                if let Some(&depth) = earlier.and_then(|seen| seen.get(&id))
                    && depth < opts.depth
                {
                    item.location.depth = depth + 1;
                    return Ok(Some(item));
                }
                (base, false)
            }
        };
        let prior = self.records.get(..written.len()).ok_or_else(invalid)?;
        let Ok(slot) = prior.binary_search_by_key(&base, |r| r.start) else { return Ok(None) };
        let Some(Some(parent)) = written.get(slot) else { return Ok(None) };
        if !opts.reuse_deltas || parent.depth >= opts.depth {
            return Ok(None);
        }
        item.location.depth = parent.depth + 1;
        if ofs && (!opts.delta_base_offset || rec.start.checked_sub(base) != pos.checked_sub(parent.pos.get())) {
            item.rewrite = Some(Rewrite {
                id: self.index.id(prior.get(slot).ok_or_else(invalid)?.row as usize)?,
                pos: opts.delta_base_offset.then_some(parent.pos.get()),
                size: usize::try_from(size).map_err(|_| invalid())?,
                skip: length - raw.len(),
            });
        }
        Ok(Some(item))
    }
    fn large(
        &self,
        rec: &Record,
        opts: &PackOptions,
        out: &mut Output<H, impl Write>,
        written: &mut Vec<Option<Written>>,
        fallback: &mut Fallbacks<H>,
        buf: &mut [u8],
    ) -> Result<()> {
        let mut crc = crc32fast::Hasher::new();
        let pos = out.pos;
        let mut rewritten = None;
        let mut copying = true;
        let mut at = rec.start;
        while at < rec.end {
            let n = (rec.end - at).min(buf.len() as u64) as usize;
            let bytes = buf.get_mut(..n).ok_or_else(invalid)?;
            self.file.read_exact_at(bytes, at).map_err(|e| Error::io("read pack", &self.index.path, e))?;
            crc.update(bytes);
            let mut skip = 0;
            if at == rec.start {
                if let Some(item) = self.locate(rec, bytes, opts, out.pos, written, None)? {
                    if let Some(delta) = item.rewrite {
                        out.delta_header(delta.id, delta.pos, delta.size)?;
                        rewritten = out.header_crc();
                        skip = delta.skip;
                    }
                    out.stats.record(item.location.depth != 0, true);
                    written.push(Some(item.location));
                } else {
                    // Like the small-entry path, check the entire source
                    // CRC even if an omitted base forces re-encoding.
                    copying = false;
                    written.push(None);
                    fallback.root(self.index.id(rec.row as usize)?, rec.start);
                }
            }
            if copying {
                let payload = bytes.get(skip..).ok_or_else(invalid)?;
                if let Some(hash) = &mut rewritten {
                    hash.update(payload);
                }
                out.send(payload)?;
                out.stats.range_bytes += payload.len() as u64;
            }
            at += n as u64;
        }
        if crc.finalize() != rec.crc {
            return Err(Error::corrupt("bad packed object CRC"));
        }
        if copying && out.rows.is_some() {
            out.row(self.index.id(rec.row as usize)?, pos, rewritten.map_or(rec.crc, crc32fast::Hasher::finalize));
        }
        Ok(())
    }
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
        out.stats.range_bytes += span.len() as u64;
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
