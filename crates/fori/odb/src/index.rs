mod reverse;
#[cfg(test)]
mod tests;
use crate::table::{Fanout, Table};
use fori_core::{Error, FileDigest, HashKind, Id, ObjectKind, Result};
use std::{
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

pub struct Index<H: HashKind> {
    pub(super) path: PathBuf,
    pub(super) freshened: AtomicBool,
    pub(super) checksum: Id<H>,
    pub(super) opened: OnceLock<OpenedPack>,
    pub(super) verified: OnceLock<(PackStamp, Vec<u64>)>,
    pub(super) repack: OnceLock<RepackSource>,
    pub(super) repack_complete: OnceLock<()>,
    bytes: Table,
    #[cfg(test)]
    pub(super) searches: std::sync::atomic::AtomicUsize,
    fan: Fanout,
    first: usize,
    stride: usize,
    offsets: Option<usize>,
    cold_offsets: AtomicUsize,
    offset_column: OnceLock<Option<Vec<u8>>>,
    pub(super) count: usize,
    reverse: OnceLock<Vec<(u64, usize)>>,
    display_order: OnceLock<Vec<(u64, usize)>>,
    rev: OnceLock<Option<Table>>,
}
pub(super) struct RepackSource {
    pub stamp: PackStamp,
    pub kinds: Vec<ObjectKind>,
    pub max_depth: u8,
    pub deltas: usize,
}
pub(super) struct OpenedPack {
    pub file: std::fs::File,
    pub end: u64,
    pub stamp: PackStamp,
}

/// Identity of one observed pack image, not proof of its contents.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct PackStamp {
    device: u64,
    inode: u64,
    pub(super) size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}
impl PackStamp {
    /// The same file at the same length, whatever its times.
    pub(super) fn same_file(&self, other: &Self) -> bool {
        (self.device, self.inode, self.size) == (other.device, other.inode, other.size)
    }
}
impl From<std::fs::Metadata> for PackStamp {
    fn from(meta: std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            device: meta.dev(),
            inode: meta.ino(),
            size: meta.len(),
            modified: (meta.mtime(), meta.mtime_nsec()),
            changed: (meta.ctime(), meta.ctime_nsec()),
        }
    }
}
// Exclusive ends in the sorted name table. Zero means an empty bucket.
struct BoundaryRows {
    ends: Vec<u16>,
    shift: u32,
}

impl BoundaryRows {
    fn new(count: usize, requests: usize) -> Option<Self> {
        if !(4096..=u16::MAX as usize).contains(&count) || requests < count.div_ceil(2) {
            return None;
        }
        // Aim for at most half a row per bucket, capped at 128 KiB.
        let buckets = (count.next_power_of_two() * 2).min(1 << 16);
        Some(Self { ends: vec![0; buckets], shift: 16 - buckets.trailing_zeros() })
    }

    fn bucket(&self, name: &[u8]) -> usize {
        name.first_chunk::<2>().map_or(0, |word| usize::from(u16::from_be_bytes(*word)) >> self.shift)
    }

    fn record(&mut self, row: usize, name: &[u8]) {
        let bucket = self.bucket(name);
        self.ends[bucket] = (row + 1) as u16;
    }

    fn find(&self, names: &[u8], stride: usize, key: &[u8]) -> Option<usize> {
        let end = usize::from(self.ends[self.bucket(key)]);
        // Nearby collisions are contiguous after visit_names. Bound the work
        // even when every name has the same prefix; fall back on uncertainty.
        for row in (end.saturating_sub(4)..end).rev() {
            let name = names.get(row * stride..)?.get(..key.len())?;
            if name == key {
                return Some(row);
            }
        }
        None
    }
}

fn invalid() -> Error {
    Error::corrupt("bad pack index")
}
impl<H: HashKind> Index<H> {
    pub fn count(&self) -> usize {
        self.count
    }
    pub fn checksum(&self) -> Id<H> {
        self.checksum
    }
    pub(super) fn resident(&self) -> bool {
        self.bytes.resident()
    }
    pub(super) fn bulk(&self) -> Result<()> {
        self.bytes.all().map(|_| ())
    }
    pub(super) fn prepare_lookups(&self, buckets: impl ExactSizeIterator<Item = Option<u8>>) -> Result<Option<usize>> {
        self.fan.prepare(&self.bytes, buckets)
    }
    pub fn verify_checksum(&self) -> Result<()> {
        let data = self.bytes.all()?;
        let (body, trailer) = data.split_at(data.len() - H::LEN);
        let mut digest = H::File::default();
        digest.update(body);
        if digest.finish().as_bytes() != trailer {
            return Err(invalid());
        }
        Ok(())
    }
    /// Strict ordering within each exact fanout bucket proves that every
    /// name is searchable without a binary search per physical pack entry.
    pub(super) fn verify_names(&self) -> Result<()> {
        self.visit_names(self.bytes.all()?, |_, _| {})
    }
    fn visit_names(&self, data: &[u8], mut visit: impl FnMut(usize, &[u8])) -> Result<()> {
        let data = data.get(self.first..).ok_or_else(invalid)?;
        let mut rows = data.chunks_exact(self.stride);
        let mut start = 0;
        for (bucket, end) in self.fan.buckets(&self.bytes)? {
            let mut previous = None;
            for row in start..end {
                let name = rows.next().and_then(|row| row.get(..H::LEN)).ok_or_else(invalid)?;
                // As in a fanout lookup, compare suffixes only on a first-word tie.
                let key =
                    name.split_first_chunk::<8>().map_or((0, name), |(word, rest)| (u64::from_be_bytes(*word), rest));
                if name.first() != Some(&bucket) || previous.is_some_and(|prev| prev >= key) {
                    return Err(invalid());
                }
                visit(row, name);
                previous = Some(key);
            }
            start = end;
        }
        Ok(())
    }
    // Only borrow the checked v2 column. Large slots stay lazy so errors
    // remain in request order and a missing name can terminate the batch.
    fn offset_words<'a>(&self, data: &'a [u8]) -> Option<(usize, &'a [[u8; 4]])> {
        let at = self.offsets?;
        let bytes = data.get(at..)?.get(..4 * self.count)?;
        Some((at, bytes.as_chunks::<4>().0))
    }

    // Enumeration can skip object metadata, but cannot follow an indirect
    // offset pointer beyond the index file itself.
    pub(super) fn check_offset_pointers(&self) -> Result<()> {
        let data = self.bytes.all()?;
        if let Some((at, words)) = self.offset_words(data) {
            let remaining = data.len() - (at + 4 * words.len());
            // Git checks against file_end - 8 here. Actual offset decoding
            // still excludes both checksum trailers in v2_offset.
            if words.iter().any(|word| {
                let off = u32::from_be_bytes(*word);
                off >= 0x8000_0000 && (u64::from(off & 0x7fff_ffff) + 1) * 8 >= remaining as u64
            }) {
                return Err(Error::invalid("offset beyond end of pack index"));
            }
        }
        Ok(())
    }

    /// Resolve the rest of a single-pack boundary batch. Return rows indexed
    /// and exact direct hits, or None for a missing object.
    pub(super) fn boundary_offsets(&self, ids: &[Id<H>], offsets: &mut Vec<u64>) -> Result<Option<(usize, usize)>> {
        // A dense walk can touch most names in the pack. Build a short-lived
        // second fanout only when it requires no I/O and at most 128 KiB.
        let direct = if self.resident()
            && let Some(mut rows) = BoundaryRows::new(self.count, ids.len())
        {
            // Do not bypass lower_bound on duplicate, unsorted or misplaced
            // names. A failed ordering proof just leaves the normal search.
            let data = self.bytes.all()?;
            self.visit_names(data, |row, name| rows.record(row, name))
                .ok()
                .map(|_| (rows, &data[self.first..], self.offset_words(data)))
        } else {
            None
        };
        let mut hits = 0;
        for id in ids {
            if let Some((rows, names, words)) = &direct
                && let Some(row) = rows.find(names, self.stride, id.as_bytes())
            {
                let offset = match words {
                    Some((table, words)) => {
                        let word = *words.get(row).ok_or_else(invalid)?;
                        self.v2_offset(*table, u32::from_be_bytes(word) as usize)?
                    }
                    None => self.offset(row)?,
                };
                offsets.push(offset);
                hits += 1;
            } else {
                let Some(offset) = self.find(id)? else { return Ok(None) };
                offsets.push(offset);
            }
        }
        Ok(Some((if direct.is_some() { self.count } else { 0 }, hits)))
    }
    /// `path` names the pack, not its index.
    pub fn parse(path: PathBuf, bytes: Vec<u8>) -> Result<Self> {
        Self::from_table(path, Table::memory(bytes))
    }
    pub(super) fn open(pack: PathBuf, path: &Path) -> Result<Option<Self>> {
        Table::open(path)?.map(|bytes| Self::from_table(pack, bytes)).transpose()
    }
    /// A duplicate probe may reject an unusable layout, never an error reading the file.
    pub(super) fn open_duplicate(pack: PathBuf, path: &Path) -> Result<Option<Self>> {
        use fori_core::Reason;
        use std::io::Write;
        let bytes = match Table::open(path) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return Ok(None),
            Err(err) if matches!(err.reason(), Reason::Io { source, .. } if source.kind() == std::io::ErrorKind::IsADirectory) =>
            {
                let _ = writeln!(std::io::stderr().lock(), "error: ignoring index '{}': {err}", path.display());
                return Ok(None);
            }
            Err(err) => return Err(err),
        };
        match Self::from_table(pack, bytes) {
            Ok(index) => Ok(Some(index)),
            Err(err) if matches!(err.reason(), Reason::Corrupt(_) | Reason::Unsupported(_)) => {
                let _ = writeln!(std::io::stderr().lock(), "error: ignoring index '{}': {err}", path.display());
                Ok(None)
            }
            Err(err) => Err(err),
        }
    }
    fn from_table(path: PathBuf, bytes: Table) -> Result<Self> {
        // Both versions are long enough to read a v2 header, even if the
        // v1 index has zero objects: its two checksums follow the fanout.
        let (v2, fan) = bytes.inspect(0, |header: &[u8; 1032]| {
            let v2 = header.starts_with(b"\xfftOc");
            if v2 && header.get(4..8) != Some(b"\0\0\0\x02") {
                return Err(Error::unsupported("pack index version"));
            }
            let at = if v2 { 8 } else { 0 };
            Ok((v2, Fanout::parse(&bytes, at, &header[at..])?))
        })?;
        let start = if v2 { 1032 } else { 1024 };
        let count = fan.count(&bytes)?;
        let end = bytes.len().checked_sub(2 * H::LEN).ok_or_else(invalid)?;
        let tables = count
            .checked_mul(H::LEN + if v2 { 8 } else { 4 })
            .and_then(|n| n.checked_add(start))
            .ok_or_else(invalid)?;
        let extra = end.checked_sub(tables).ok_or_else(invalid)?;
        if (!v2 && extra != 0) || extra % 8 != 0 || extra / 8 > count {
            return Err(invalid());
        }
        let mut checksum = H::Bytes::default();
        bytes.copy(end, checksum.as_mut())?;
        let skip = if v2 { 0 } else { 4 };
        Ok(Self {
            path,
            bytes,
            #[cfg(test)]
            searches: Default::default(),
            fan,
            count,
            first: start + skip,
            stride: H::LEN + skip,
            offsets: v2.then_some(start + count * (H::LEN + 4)),
            cold_offsets: Default::default(),
            offset_column: Default::default(),
            checksum: Id::from_bytes(checksum.as_ref()).ok_or_else(invalid)?,
            freshened: AtomicBool::new(false),
            opened: Default::default(),
            verified: Default::default(),
            repack: Default::default(),
            repack_complete: Default::default(),
            reverse: Default::default(),
            display_order: Default::default(),
            rev: Default::default(),
        })
    }
    pub fn id(&self, i: usize) -> Result<Id<H>> {
        if i >= self.count {
            return Err(invalid());
        }
        let mut id = H::Bytes::default();
        self.bytes.copy(self.first + i * self.stride, id.as_mut())?;
        Id::from_bytes(id.as_ref()).ok_or_else(invalid)
    }
    /// Intersect names for placement only. This does not prove a usable pack member.
    pub fn mark_members(
        &self,
        candidates: &std::collections::HashSet<Id<H>>,
        marked: &mut std::collections::HashSet<Id<H>>,
    ) -> Result<()> {
        if candidates.len() <= self.count / 8 && self.verify_names().is_ok() {
            #[allow(clippy::iter_over_hash_type)] // Only membership is returned.
            for id in candidates {
                if self.lower_bound(id)?.1 {
                    marked.insert(*id);
                }
            }
        } else {
            // Without a proven search order, inspect every name as before.
            for row in 0..self.count {
                let id = self.id(row)?;
                if candidates.contains(&id) {
                    marked.insert(id);
                }
            }
        }
        Ok(())
    }

    pub(super) fn lower_bound(&self, id: &Id<H>) -> Result<(usize, bool)> {
        self.fan.search(&self.bytes, id.as_bytes(), self.first, self.stride)
    }
    /// A positive answer refers to the snapshot from `verify_contents`.
    /// A caller using it for a traversal must check the pack and index
    /// identities before and after that traversal, just as for retirement.
    /// No filesystem access is required for each object in the walk.
    pub fn verified_blob(&self, id: &Id<H>) -> Result<bool> {
        let Some((_, blobs)) = self.verified.get() else { return Ok(false) };
        let (row, found) = self.lower_bound(id)?;
        Ok(found && blobs.get(row / 64).is_some_and(|bits| bits & (1 << (row % 64)) != 0))
    }
    /// Repack only: the caller guards both identities around the walk.
    /// CRC-checked chains prove a kind, not a freshly computed object ID.
    /// The full verifier records only blobs, so other kinds can miss.
    pub fn repack_kind(&self, id: &Id<H>) -> Result<Option<ObjectKind>> {
        if self.repack_complete.get().is_none() {
            return Ok(self.verified_blob(id)?.then_some(ObjectKind::Blob));
        }
        self.repack_hint(id)
    }
    /// Tentative classification for planning only. Every source supplying
    /// hints must pass its content checks before the plan can take effect.
    pub fn repack_hint(&self, id: &Id<H>) -> Result<Option<ObjectKind>> {
        let Some(source) = self.repack.get() else {
            return Ok(self.verified_blob(id)?.then_some(ObjectKind::Blob));
        };
        let (row, found) = self.lower_bound(id)?;
        Ok(if found { Some(*source.kinds.get(row).ok_or_else(invalid)?) } else { None })
    }
    pub fn repack_blob(&self, id: &Id<H>) -> Result<bool> {
        Ok(self.repack_kind(id)? == Some(ObjectKind::Blob))
    }
    #[inline]
    pub fn find(&self, id: &Id<H>) -> Result<Option<u64>> {
        Ok(self.find_row(id)?.map(|(_, offset)| offset))
    }
    pub(super) fn find_row(&self, id: &Id<H>) -> Result<Option<(usize, u64)>> {
        #[cfg(test)]
        self.searches.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (row, found, inline) = self.fan.probe(&self.bytes, id.as_bytes(), self.first, self.stride)?;
        match (found, inline) {
            (false, _) => Ok(None),
            (true, Some(offset)) => Ok(Some((row, u64::from(offset)))),
            (true, None) => {
                if let Some(table) = self.offsets
                    && let Some(column) = self.cold_offset_column(table)
                {
                    let raw = column.get(row * 4..).and_then(|tail| tail.first_chunk()).ok_or_else(invalid)?;
                    Ok(Some((row, self.v2_offset(table, u32::from_be_bytes(*raw) as usize)?)))
                } else {
                    Ok(Some((row, self.offset(row)?)))
                }
            }
        }
    }
    pub fn crc(&self, row: usize) -> Result<Option<u32>> {
        if row >= self.count {
            return Err(invalid());
        }
        self.offsets.map(|table| self.bytes.read(table - 4 * (self.count - row)).map(u32::from_be_bytes)).transpose()
    }
    pub(super) fn offset(&self, i: usize) -> Result<u64> {
        if i >= self.count {
            return Err(invalid());
        }
        let Some(table) = self.offsets else { return Ok(self.bytes.word(self.first - 4 + i * self.stride)? as u64) };
        self.v2_offset(table, self.bytes.word(table + i * 4)?)
    }

    fn cold_offset_column(&self, table: usize) -> Option<&[u8]> {
        const TRAIN: usize = 16;
        let len = 4 * self.count;
        if self.bytes.resident() || len > 256 * 1024 {
            return None;
        }
        if let Some(column) = self.offset_column.get() {
            return column.as_deref();
        }
        if self.cold_offsets.fetch_add(1, Ordering::Relaxed) < TRAIN {
            return None;
        }
        // The name buckets and the offset column are disjoint. Keep a
        // bounded copy from this same pinned descriptor once offsets get hot.
        // A failed speculative read must not replace an exact row read.
        self.offset_column.get_or_init(|| self.bytes.read_range(table..table + len).ok()).as_deref()
    }
    fn v2_offset(&self, table: usize, off: usize) -> Result<u64> {
        if off < 0x8000_0000 {
            return Ok(off as u64);
        }
        let slot = off & 0x7fff_ffff;
        let start = table + 4 * self.count;
        let len = self.bytes.len() - 2 * H::LEN - start;
        if slot >= len / 8 {
            return Err(invalid());
        }
        Ok(u64::from_be_bytes(self.bytes.read(start + slot * 8)?))
    }
}
