#[cfg(test)]
mod batch_tests;
#[cfg(test)]
mod boundary_tests;
#[cfg(test)]
mod catalog_tests;
mod decode_work;
mod entry;
#[cfg(test)]
mod header_tests;
mod headers;
mod offsets;
mod ordered;
mod window;
use super::{
    ObjectStore, delta,
    index::{Index, OpenedPack, PackStamp},
    loose::Decoder,
};
use entry::SIZE_BYTES;
use fori_core::{Error, HashKind, Id, ObjectKind, Result, hash_object};
use headers::Header;
use ordered::Link;
use std::collections::{HashMap, HashSet, VecDeque, hash_map::Entry as CacheEntry};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::FileExt;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};
use window::{PINNED, Scratch};

// Detailed ranges are for a separate diagnostic fetch, never the phase timings.
fn trace_ranges() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("FORI_TRACE_PACK_RANGES").is_some())
}

#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug, PartialEq))]
pub(super) enum Entry<H: HashKind> {
    Whole(ObjectKind),
    Ofs(u64),
    Ref(Id<H>),
}
fn invalid() -> Error {
    Error::corrupt("bad packed object")
}
fn byte(input: &mut impl Read) -> Option<u8> {
    let mut b = [0];
    input.read_exact(&mut b).ok()?;
    Some(b[0])
}

pub(super) fn buffered_header<H: HashKind>(input: &mut impl BufRead, offset: u64) -> Result<(Entry<H>, u64)> {
    let mut bytes = loop {
        match input.fill_buf() {
            Ok([]) => return Err(invalid()),
            Ok(bytes) => break bytes,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(invalid()),
        }
    };
    // An ID is longer than even a malformed OFS distance. Stream split headers.
    if bytes.len() < SIZE_BYTES + H::LEN {
        return header(input, offset);
    }
    let available = bytes.len();
    let result = header(&mut bytes, offset);
    let consumed = available - bytes.len();
    input.consume(consumed);
    result
}

pub(super) fn header<H: HashKind>(input: &mut impl Read, offset: u64) -> Result<(Entry<H>, u64)> {
    let (kind, size) = entry::size(input, byte).ok_or_else(invalid)?;
    let entry = match kind {
        1 => Entry::Whole(ObjectKind::Commit),
        2 => Entry::Whole(ObjectKind::Tree),
        3 => Entry::Whole(ObjectKind::Blob),
        4 => Entry::Whole(ObjectKind::Tag),
        6 => Entry::Ofs(entry::ofs(offset, input, byte).ok_or_else(invalid)?),
        7 => {
            let mut buf = H::Bytes::default();
            input.read_exact(buf.as_mut()).map_err(|_| invalid())?;
            Entry::Ref(Id::from_bytes(buf.as_ref()).ok_or_else(invalid)?)
        }
        _ => return Err(invalid()),
    };
    Ok((entry, size))
}

pub(super) struct Region<'a> {
    pub file: &'a File,
    pub pos: u64,
    pub end: u64,
}
impl Region<'_> {
    /// Read an offset or size without pulling a body page for every delta hop.
    pub(super) fn header<H: HashKind>(&mut self) -> Result<(Entry<H>, u64)> {
        let offset = self.pos;
        let mut buf = [0; SIZE_BYTES + 32];
        let n = loop {
            match self.read(&mut buf) {
                Ok(0) => return Err(invalid()),
                Ok(n) => break n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return Err(invalid()),
            }
        };
        // Continue a short pread at its exact end. Only advance the caller
        // past the parsed bytes, not into the compressed stream.
        let mut prefix = &buf[..n];
        let result = header(&mut (&mut prefix).chain(&mut *self), offset);
        self.pos -= prefix.len() as u64;
        result
    }
}
impl Read for Region<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let len = self.end.saturating_sub(self.pos).min(buf.len() as u64) as usize;
        if len == 0 {
            return Ok(0);
        }
        let n = self.file.read_at(&mut buf[..len], self.pos)?;
        self.pos += n as u64;
        Ok(n)
    }
}

pub(super) fn inflate(input: impl Read, size: u64, out: &mut Vec<u8>) -> Result<()> {
    out.clear();
    let mut decoder = Decoder::new(BufReader::new(input)).take(size.saturating_add(1));
    decoder.read_to_end(out).map_err(|_| invalid())?;
    if out.len() as u64 != size {
        return Err(invalid());
    }
    Ok(())
}

// Charge all retained bases, instructions and outputs, not just the live frontier.
struct DiagnosticBudget(u64);

impl DiagnosticBudget {
    fn charge(&mut self, bytes: u64) -> Result<()> {
        self.0 = self.0.checked_sub(bytes).ok_or_else(|| Error::invalid("pack diagnostic budget exceeded"))?;
        Ok(())
    }
}

impl<H: HashKind> Scratch<H> {
    fn diagnostic_delta(
        &mut self,
        (pack, region, size): (Id<H>, Region<'_>, u64),
        (kind, base): (ObjectKind, &[u8]),
        id: Id<H>,
        data: &mut Vec<u8>,
        budget: &mut DiagnosticBudget,
    ) -> Result<ObjectKind> {
        budget.charge(size)?;
        let input = self.windows.slot(0)?.cursor(pack, region);
        expand(input, size, &mut self.state, &mut self.delta)?;
        let (_, target) = delta::sizes(&mut self.delta.as_slice())?;
        budget.charge(target)?;
        delta::apply(base, &self.delta, data)?;
        let actual = hash_object::<H>(kind, data)?;
        if actual != id {
            return Err(Error::hash_path_mismatch(actual));
        }
        Ok(kind)
    }
}

fn expand(input: impl BufRead, size: u64, state: &mut Option<zlib_rs::Inflate>, out: &mut Vec<u8>) -> Result<()> {
    let mut decoder = match state.take() {
        Some(z) => Decoder::reuse(input, z),
        None => Decoder::new(input),
    };
    out.clear();
    if size <= 128 << 10 {
        let size = size as usize;
        let capacity = size + super::loose::BODY_SPARE;
        out.try_reserve_exact(capacity).map_err(|_| invalid())?;
        out.resize(capacity, 0);
        decoder.body(out, size).map_err(|_| invalid())?;
        out.truncate(size);
        *state = Some(decoder.state());
        return Ok(());
    }
    // Exactly the body, so the base cache is not charged for doubled buffers.
    reserve_body(out, size)?;
    let mut limited = decoder.take(size.saturating_add(1));
    limited.read_to_end(out).map_err(|_| invalid())?;
    *state = Some(limited.into_inner().state());
    if out.len() as u64 != size {
        return Err(invalid());
    }
    Ok(())
}

/// Bounded, as a declared size is not trusted. A longer body grows as it arrives.
fn reserve_body(out: &mut Vec<u8>, size: u64) -> Result<()> {
    out.try_reserve_exact(size.min(32 << 20) as usize).map_err(|_| invalid())
}

struct Base<H: HashKind> {
    pack: Id<H>,
    stamp: PackStamp,
    offset: u64,
    kind: ObjectKind,
    data: Arc<Vec<u8>>,
    recent: bool,
}
#[derive(Default)]
pub(super) struct Cache<H: HashKind> {
    bytes: usize,
    /// Give hits a second chance when evicting, without moving a queue row on every read.
    queue: VecDeque<(Id<H>, u64)>,
    entries: HashMap<(Id<H>, u64), Base<H>>,
}
impl<H: HashKind> Cache<H> {
    fn get(&mut self, key: (Id<H>, u64), stamp: &PackStamp) -> Option<(ObjectKind, Arc<Vec<u8>>)> {
        let base = self.entries.get_mut(&key).filter(|base| base.stamp == *stamp)?;
        base.recent = true;
        Some((base.kind, base.data.clone()))
    }
    fn insert(&mut self, mut base: Base<H>, limit: usize) {
        let cost = base.data.capacity().saturating_add(size_of::<Base<H>>());
        let key = (base.pack, base.offset);
        if cost > limit {
            return;
        }
        if let Some(old) = self.entries.get_mut(&key) {
            // Replace in place so the queue still has exactly one record per key.
            let remaining = self.bytes - old.data.capacity() - size_of::<Base<H>>();
            if old.stamp != base.stamp && remaining <= limit - cost {
                self.bytes = remaining + cost;
                base.recent = old.recent;
                *old = base;
            }
            return;
        }
        while self.bytes > limit - cost {
            let Some(key) = self.queue.pop_front() else { return };
            let CacheEntry::Occupied(mut old) = self.entries.entry(key) else { continue };
            if std::mem::take(&mut old.get_mut().recent) {
                self.queue.push_back(key);
            } else {
                self.bytes -= old.remove().data.capacity() + size_of::<Base<H>>();
            }
        }
        self.bytes += cost;
        self.queue.push_back(key);
        self.entries.insert(key, base);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fori_core::Sha1;
    #[test]
    fn replacing_a_packed_base_keeps_one_queue_slot_and_charges_its_capacity() -> io::Result<()> {
        let file = PackStamp::from(fs::metadata(std::env::current_exe()?)?);
        let other = PackStamp::from(fs::metadata(std::env::temp_dir())?);
        let mut cache = Cache::<Sha1>::default();
        let limit = size_of::<Base<Sha1>>() * 2 + 300;
        let base = |offset, stamp, capacity| Base {
            pack: Id::null(),
            stamp,
            offset,
            kind: ObjectKind::Blob,
            data: Arc::new(Vec::with_capacity(capacity)),
            recent: false,
        };
        cache.insert(base(12, file.clone(), 100), limit);
        cache.insert(base(30, file.clone(), 100), limit);
        for (stamp, size, charged) in [(other.clone(), 200, 300), (file.clone(), 201, 300), (file.clone(), 50, 150)] {
            cache.insert(base(12, stamp, size), limit);
            assert_eq!(cache.queue.len(), 2);
            assert_eq!(cache.entries.len(), 2);
            assert_eq!(cache.bytes, 2 * size_of::<Base<Sha1>>() + charged);
        }
        cache.insert(base(60, other, 200), limit);
        assert_eq!(cache.bytes, limit);
        assert!(!cache.entries.contains_key(&(Id::null(), 12)));
        assert_eq!(cache.queue.len(), 2);
        Ok(())
    }

    #[test]
    fn a_base_read_again_outlasts_an_older_one() -> io::Result<()> {
        let stamp = PackStamp::from(fs::metadata(std::env::current_exe()?)?);
        let mut cache = Cache::<Sha1>::default();
        let limit = size_of::<Base<Sha1>>() * 2 + 200;
        let base = |offset| Base {
            pack: Id::null(),
            stamp: stamp.clone(),
            offset,
            kind: ObjectKind::Blob,
            data: Arc::new(Vec::with_capacity(100)),
            recent: false,
        };
        cache.insert(base(12), limit);
        cache.insert(base(30), limit);
        assert!(cache.get((Id::null(), 12), &stamp).is_some());
        assert_eq!(cache.queue.front(), Some(&(Id::null(), 12)));
        cache.insert(base(60), limit);
        assert!(cache.entries.contains_key(&(Id::null(), 12)));
        assert!(!cache.entries.contains_key(&(Id::null(), 30)));
        Ok(())
    }

    #[test]
    fn packed_base_cache_evicts_by_capacity_not_length() -> io::Result<()> {
        let stamp = PackStamp::from(fs::metadata(std::env::current_exe()?)?);
        let mut cache = Cache::<Sha1>::default();
        let limit = 1024;
        for offset in 12..44 {
            let data = Arc::new(Vec::with_capacity(400));
            cache.insert(
                Base { pack: Id::null(), stamp: stamp.clone(), offset, kind: ObjectKind::Blob, data, recent: false },
                limit,
            );
            let retained: usize =
                cache.entries.values().map(|base| base.data.capacity() + size_of::<Base<Sha1>>()).sum();
            assert_eq!(retained, cache.bytes);
            assert!(retained <= limit);
        }
        assert!(!cache.entries.contains_key(&(Id::null(), 12)));
        assert!(cache.entries.contains_key(&(Id::null(), 43)));
        cache.insert(
            Base {
                pack: Id::null(),
                stamp,
                offset: 44,
                kind: ObjectKind::Blob,
                data: Arc::new(vec![1; limit + 1]),
                recent: false,
            },
            limit,
        );
        assert!(!cache.entries.contains_key(&(Id::null(), 44)));
        Ok(())
    }
}

// Most directory entries are sidecars. Only an index needs a full path,
// with room for both the separator and the longer pack extension.
fn indexed_pack(dir: &std::path::Path, name: &std::ffi::OsStr) -> Option<std::path::PathBuf> {
    if std::path::Path::new(name).extension()? != "idx" {
        return None;
    }
    let mut pack = std::path::PathBuf::new();
    set_pack_path(&mut pack, dir, name);
    Some(pack)
}

pub(super) fn set_pack_path(pack: &mut std::path::PathBuf, dir: &std::path::Path, name: &std::ffi::OsStr) {
    // with_extension and set_extension can differ for dot-only stems.
    if name.as_encoded_bytes().starts_with(b".") {
        *pack = dir.join(name).with_extension("pack");
        return;
    }
    pack.clear();
    let extra = if name.as_encoded_bytes().ends_with(b".idx") { 2 } else { 6 };
    pack.reserve(dir.as_os_str().len() + name.len() + extra);
    pack.push(dir);
    pack.push(name);
    pack.set_extension("pack");
}

// MIDX slots refer to names, not the order in which indexes are opened.
pub(super) struct Slot<H: HashKind> {
    pub(super) path: std::path::PathBuf,
    index: OnceLock<Option<Box<Index<H>>>>,
}
impl<H: HashKind> Slot<H> {
    pub(super) fn new(path: std::path::PathBuf) -> Self {
        Self { path, index: OnceLock::new() }
    }
    pub(super) fn loaded(&self) -> Option<&Index<H>> {
        self.index.get()?.as_deref()
    }
    fn open(&self, report: Option<fn(&str)>) -> Result<Option<&Index<H>>> {
        if self.index.get().is_none() {
            let path = self.path.with_extension("idx");
            let index = match Index::open(self.path.clone(), &path) {
                Ok(index) => index.map(Box::new),
                Err(err) => match (report, err.reason()) {
                    (Some(report), fori_core::Reason::Corrupt(_)) => {
                        report(&format!("ignoring index '{}': {err}", path.display()));
                        None
                    }
                    _ => return Err(err),
                },
            };
            self.index.get_or_init(|| index);
        }
        Ok(self.loaded())
    }
}

pub(super) struct Snapshot<H: HashKind> {
    pub(super) indexes: Vec<Slot<H>>,
    report: Option<fn(&str)>,
    complete: OnceLock<()>,
    pub(super) has_temporary: bool,
    multi: Vec<super::midx::MultiIndex>,
    directories: Vec<(std::path::PathBuf, Option<std::time::SystemTime>)>,
}
impl<H: HashKind> Snapshot<H> {
    pub(super) fn changed(&self) -> bool {
        self.directories.iter().any(|(path, stamp)| {
            fori_core::trace::count("odb", "pack-directory-check");
            fs::metadata(path).and_then(|m| m.modified()).ok() != *stamp
        })
    }
    // Bulk callers acquire a complete snapshot through ObjectStore::indexes.
    pub(super) fn iter(&self) -> impl Iterator<Item = &Index<H>> {
        debug_assert!(self.complete.get().is_some());
        self.indexes.iter().filter_map(Slot::loaded)
    }
    pub(super) fn bulk(&self) -> Result<()> {
        if self.multi.is_empty() {
            for index in self.iter() {
                index.bulk()?;
            }
        } else {
            for multi in &self.multi {
                multi.bulk()?;
            }
        }
        Ok(())
    }
    pub(super) fn preferred(&self, id: &Id<H>) -> Result<Option<(usize, u64)>> {
        self.preferred_for(id, Lookup::Ordinary)
    }

    fn preferred_for(&self, id: &Id<H>, lookup: Lookup) -> Result<Option<(usize, u64)>> {
        for m in &self.multi {
            if let Some((slot, offset)) = m.find(id, lookup != Lookup::Ordinary)? {
                let entry = self.indexes.get(slot).ok_or_else(|| Error::corrupt("invalid pack slot"))?;
                let Some(index) = entry.open(self.report)? else {
                    if let Some(report) = self.report {
                        report(&format!(
                            "packfile {} index unavailable",
                            super::midx::display_path(&entry.path).display()
                        ));
                    }
                    continue;
                };
                // A damaged OOFF may still point at a valid but unrelated object.
                if m.incremental && index.find(id)? != Some(offset) {
                    if lookup == Lookup::BatchHeader {
                        // An address in the pack header cannot alias a real object.
                        if offset < 12 {
                            return Ok(Some((slot, offset)));
                        }
                        match frame_end(index) {
                            Ok(end) if offset > end => return Err(beyond_end()),
                            Err(err)
                                if !err.is_not_found() && !matches!(err.reason(), fori_core::Reason::Corrupt(_)) =>
                            {
                                return Err(err);
                            }
                            _ => (),
                        }
                    }
                    let _ = writeln!(
                        io::stderr().lock(),
                        "warning: ignoring inconsistent multi-pack-index offset for {id}"
                    );
                    continue;
                }
                return Ok(Some((slot, offset)));
            }
        }
        Ok(None)
    }
}
pub(super) type Catalog<H> = Arc<Snapshot<H>>;
#[derive(Default)]
pub(super) struct Packs<H: HashKind> {
    midx: super::midx::ReadPolicy,
    pub(super) report: Option<fn(&str)>,
    catalog: RwLock<Option<Catalog<H>>>,
    cache: Mutex<Cache<H>>,
    pub(super) display: Vec<Mutex<Option<super::page::Cached<H>>>>,
    nearby_tree_blocks: bool,
    scratch: Mutex<Option<Scratch<H>>>,
    /// Loose directory names already listed by a command that only shows.
    pub(super) listed: Mutex<super::probe::Loose<H>>,
}
impl<H: HashKind> ObjectStore<H> {
    /// Retain nearby blocks for comparisons that alternate between two trees.
    pub fn prefer_nearby_tree_blocks(&mut self) {
        self.packs.nearby_tree_blocks = true;
    }

    /// Configure a read-only command's MIDX diagnostics before its first
    /// lookup. Never reuse a snapshot built under another policy.
    pub fn configure_midx_reader(&mut self, enabled: bool, report: fn(&str)) -> Result<()> {
        *self.packs.catalog.get_mut().map_err(|_| invalid())? = None;
        self.packs.report = Some(report);
        self.packs.midx =
            if enabled { super::midx::ReadPolicy::Display(report) } else { super::midx::ReadPolicy::Disabled };
        Ok(())
    }

    /// Check boundary blob kinds and requested delta prefixes, not bodies.
    /// Return distinct header parses, or None to retry individually.
    pub fn packed_blob_headers(&self, ids: &[Id<H>]) -> Result<Option<usize>> {
        let Some((first, rest)) = ids.split_first() else { return Ok(Some(0)) };
        let lookup = fori_core::trace::region("fetch", "boundary_lookup");
        let catalog = self.indexes(false)?;
        let catalog = if catalog.changed() { self.indexes(true)? } else { catalog };
        for index in catalog.iter() {
            if super::temporary_pack(&index.path) {
                continue;
            }
            let Some(first_offset) = index.find(first)? else { continue };
            let (file, meta) =
                crate::open_pack_file(&index.path).map_err(|e| Error::io("open pack", &index.path, e))?;
            let (end, stamp) = pack_end(&file, meta, index, None, &Frames::Required)?;
            // The walk can only warm a single open pack. With multiple packs,
            // wait until the boundary chooses its index before warming it.
            if rest.len() >= index.count() / 2
                && let Ok(Some(bytes)) = index.prepare_lookups(rest.iter().map(|id| id.as_bytes().first().copied()))
            {
                fori_core::trace::number("odb", "boundary_lookup_index_bytes", bytes);
            }
            let mut offsets = Vec::with_capacity(ids.len());
            offsets.push(first_offset);
            let Some((rows, hits)) = index.boundary_offsets(rest, &mut offsets)? else { return Ok(None) };
            drop(lookup);
            let sort = fori_core::trace::region("fetch", "boundary_sort");
            offsets.sort_unstable();
            offsets.dedup();
            drop(sort);
            let _headers = fori_core::trace::region("fetch", "boundary_parse");
            let workers = ordered::workers(offsets.len());
            let Some((parsed, calls, bytes)) = blob_headers(index, &file, end, &offsets, workers)? else {
                return Ok(None);
            };
            if catalog.changed() || !fs::metadata(&index.path).is_ok_and(|m| stamp == m.into()) {
                return Ok(None);
            }
            fori_core::trace::number("fetch", "boundary_direct_rows", rows);
            fori_core::trace::number("fetch", "boundary_direct_hits", hits);
            fori_core::trace::number("fetch", "boundary_workers", workers);
            fori_core::trace::number("fetch", "boundary_scan_reads", calls);
            fori_core::trace::number("fetch", "boundary_scan_bytes", bytes);
            return Ok(Some(parsed));
        }
        Ok(None)
    }

    pub(super) fn forget_catalog(&self) -> Result<()> {
        *self.packs.catalog.write().map_err(|_| invalid())? = None;
        Ok(())
    }
    /// Visit non-temporary indexes in object-directory priority order for
    /// selection only. Discard results on error or false (directory changed);
    /// never infer ownership for retirement from an index hit.
    pub fn visit_pack_indexes(&self, mut visit: impl FnMut(&std::path::Path, &Index<H>) -> Result<()>) -> Result<bool> {
        let mut catalog = self.catalog(false)?;
        if catalog.changed() {
            catalog = self.catalog(true)?;
        }
        for slot in &catalog.indexes {
            if super::temporary_pack(&slot.path) {
                continue;
            }
            let dir = slot.path.parent().and_then(std::path::Path::parent).ok_or_else(invalid)?;
            if let Some(index) = slot.loaded() {
                visit(dir, index)?;
            } else if let Some(index) = Index::open(slot.path.clone(), &slot.path.with_extension("idx"))? {
                // Keep at most one additional paged index open across stores.
                visit(dir, &index)?;
            }
        }
        Ok(!catalog.changed())
    }

    pub(super) fn indexes(&self, refresh: bool) -> Result<Catalog<H>> {
        let mut catalog = self.catalog(refresh)?;
        if catalog.complete.get().is_none() {
            // Another process may have replaced packs since a probe listed them.
            // Do not let a bulk reader silently miss a retired index.
            if !refresh && catalog.changed() {
                catalog = self.catalog(true)?;
            }
            for entry in &catalog.indexes {
                entry.open(catalog.report)?;
            }
            catalog.complete.get_or_init(|| ());
        }
        Ok(catalog)
    }

    fn catalog(&self, refresh: bool) -> Result<Catalog<H>> {
        if !refresh && let Some(current) = self.packs.catalog.read().map_err(|_| invalid())?.as_ref() {
            return Ok(current.clone());
        }
        let catalog = Arc::new(self.discover()?);
        *self.packs.catalog.write().map_err(|_| invalid())? = Some(catalog.clone());
        Ok(catalog)
    }

    // Never cache skipped indexes in a slot that a later writer or strict reader could reuse.
    pub(super) fn inspection_indexes(&self) -> Result<Catalog<H>> {
        let catalog = self.discover()?;
        for slot in &catalog.indexes {
            let index = Index::open_duplicate(slot.path.clone(), &slot.path.with_extension("idx"))?;
            slot.index.get_or_init(|| index.map(Box::new));
        }
        catalog.complete.get_or_init(|| ());
        Ok(Arc::new(catalog))
    }

    fn discover(&self) -> Result<Snapshot<H>> {
        let mut indexes = Vec::new();
        let mut multi = Vec::new();
        let mut slots = super::midx::PackSlots::default();
        let mut directories = Vec::new();
        let mut local = Vec::new();
        for dir in self.dirs() {
            let path = dir.join("pack");
            let stamp = fs::metadata(&path).and_then(|m| m.modified()).ok();
            let path = directories.push_mut((path, stamp)).0.as_path();
            let entries = match fori_core::Directory::open(path) {
                Ok(e) => e,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(Error::io("list", path, e)),
            };
            entries
                .visit(|name| {
                    if let Some(pack) = indexed_pack(path, &name)
                        && let Ok(meta) = pack.metadata()
                        && meta.is_file()
                    {
                        local.push((meta.modified().ok(), pack));
                    }
                })
                .map_err(|e| Error::io("list", path, e))?;
            // Prefer fresh packs within each directory, never ahead of a local store.
            local.sort_by_key(|(time, _)| std::cmp::Reverse(*time));
            indexes.extend(local.drain(..).map(|(_, path)| Slot::new(path)));
            if let Some(m) = self.packs.midx.load(path, &indexes, &mut slots)? {
                multi.push(m);
            }
        }
        let has_temporary = indexes.iter().any(|index| super::temporary_pack(&index.path));
        Ok(Snapshot {
            indexes,
            has_temporary,
            multi,
            directories,
            report: self.packs.report,
            complete: OnceLock::new(),
        })
    }
    /// Recover diagnostic rows after full pack verification failed. Never an installation proof.
    pub fn fsck_entries(
        &self,
        index: &Index<H>,
        (file, metadata): (File, fs::Metadata),
        mut visit: impl FnMut(Id<H>, Result<ObjectKind>),
    ) -> Result<()> {
        index.verify_checksum()?;
        index.verify_names()?;
        let (end, stamp) = pack_end(&file, metadata, index, None, &Frames::Inspect)?;
        let order = index.reverse()?;
        if order.first().is_none_or(|row| row.0 != 12) || order.last().is_some_and(|row| row.0 >= end) {
            return Err(invalid());
        }
        let mut opened = OpenedPack { file, end, stamp };
        let mut scratch = Scratch { fsck: true, ..Default::default() };
        let limit = |i: usize| order.get(i + 1).map_or(end, |row| row.0);
        // Schedule parents before children, including REF bases later on disk.
        // Never retry the same damaged ancestor once per descendant.
        let mut children = HashMap::<usize, Vec<_>>::new();
        let mut roots = Vec::new();
        roots.try_reserve_exact(order.len()).map_err(|_| invalid())?;
        for (i, &(offset, _)) in order.iter().enumerate() {
            opened.end = limit(i);
            let window = scratch.windows.slot(0)?;
            window.bind(&opened.stamp);
            let region = Region { file: &opened.file, pos: offset, end: opened.end };
            let mut cursor = window.cursor(index.checksum, region);
            let first =
                cursor.fill_buf().map_err(|e| Error::io("read pack", &index.path, e))?.first().ok_or_else(invalid)?;
            if !matches!((first >> 4) & 7, 6 | 7) {
                roots.push(i);
                continue;
            }
            let Ok((entry, size)) = buffered_header::<H>(&mut cursor, offset) else { return Ok(()) };
            let base = match entry {
                Entry::Ofs(pos) => pos,
                Entry::Ref(id) => match index.find(&id)? {
                    Some(pos) => pos,
                    None => return Ok(()),
                },
                Entry::Whole(_) => return Err(invalid()),
            };
            let Ok(parent) = order.binary_search_by_key(&base, |row| row.0) else { return Ok(()) };
            children.entry(parent).or_default().push((i, cursor.region.pos, size));
        }
        let mut rows = Vec::new();
        rows.try_reserve_exact(order.len()).map_err(|_| invalid())?;
        rows.resize_with(order.len(), || None);
        let mut pending = Vec::new();
        let mut budget = DiagnosticBudget(96 << 20);
        for i in roots {
            let (offset, row) = order[i];
            let id = index.id(row)?;
            opened.end = limit(i);
            let retain = children.contains_key(&i);
            let mut body = Vec::new();
            let mut sink = io::sink();
            let mut output: &mut dyn Write = if retain { &mut body } else { &mut sink };
            let result = self.resolve::<true, false, _>(
                (index, &opened, 0),
                (offset, &id, false),
                None,
                Some(&mut output),
                |_, _, size| if retain { budget.charge(size) } else { Ok(()) },
                &mut scratch,
            );
            let kind = match result {
                Ok((kind, _)) => Ok(kind),
                Err(err) if matches!(err.reason(), fori_core::Reason::Corrupt(_)) => Err(err),
                Err(err) => return Err(err),
            };
            if retain {
                pending.push((i, kind.as_ref().ok().copied(), body));
            }
            rows[i] = Some((id, kind));
            while let Some((parent, kind, base)) = pending.pop() {
                for (child, pos, size) in children.remove(&parent).ok_or_else(invalid)? {
                    let id = index.id(order[child].1)?;
                    let region = Region { file: &opened.file, pos, end: limit(child) };
                    let mut data = Vec::new();
                    let result = if let Some(kind) = kind {
                        scratch.diagnostic_delta(
                            (index.checksum, region, size),
                            (kind, &base),
                            id,
                            &mut data,
                            &mut budget,
                        )
                    } else {
                        Err(invalid())
                    };
                    let result = match result {
                        Err(err) if !matches!(err.reason(), fori_core::Reason::Corrupt(_)) => return Err(err),
                        other => other,
                    };
                    if children.contains_key(&child) {
                        pending.push((child, result.as_ref().ok().copied(), data));
                    }
                    rows[child] = Some((id, result));
                }
            }
        }
        if !children.is_empty() {
            return Ok(()); // Cyclic dependencies: do not expose a partial inventory.
        }
        let after = fs::metadata(&index.path).map_err(|e| Error::io("stat pack", &index.path, e))?;
        if PackStamp::from(after) != opened.stamp {
            return Err(Error::invalid("pack changed during inspection"));
        }
        for (id, kind) in rows.into_iter().flatten() {
            visit(id, kind);
        }
        Ok(())
    }

    /// Look up objects for fsck without letting an unusable pack hide a healthy copy.
    /// Skipped indexes and pinned descriptors stay private to this reader.
    pub fn fsck_reader(&self) -> Reader<'_, H> {
        let mut reader = self.reader();
        reader.frames = Frames::Inspect;
        reader.scratch.fsck = true;
        reader
    }

    pub fn reader(&self) -> Reader<'_, H> {
        Reader {
            store: self,
            catalog: None,
            last: None,
            next_body: None,
            reused_lookups: 0,
            scratch: Scratch::default(),
            headers: Default::default(),
            pin: true,
            lookup: Lookup::Ordinary,
            frames: Frames::Required,
            failed_entry: false,
            links_only: false,
            link_pack: None,
        }
    }
    /// Reuse the catalog and inflater over a sequential walk. Strict reads
    /// still check that the open pack is the file currently named on disk.
    pub fn sequential_reader(&self) -> Reader<'_, H> {
        Reader { pin: self.shows(), ..self.reader() }
    }

    pub(super) fn with_reader<T>(&self, f: impl FnOnce(&mut Reader<'_, H>) -> Result<T>) -> Result<T> {
        let scratch = self.packs.scratch.lock().map_err(|_| invalid())?.take().unwrap_or_default();
        let mut reader = Reader { scratch, pin: false, ..self.reader() };
        let result = f(&mut reader);
        *self.packs.scratch.lock().map_err(|_| invalid())? = Some(reader.scratch);
        result
    }
}

/// Where a packed object goes. The decoder takes it unsized, so it is not
/// compiled again for each caller's writer and prefix.
trait Sink: Write {
    fn prefix(&mut self, kind: ObjectKind, size: u64) -> Result<()>;
}

struct Prefixed<'a, W, P> {
    out: &'a mut W,
    prefix: P,
}

impl<W: Write, P> Write for Prefixed<'_, W, P> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.out.write(bytes)
    }

    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.out.write_all(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

impl<W: Write, P: FnMut(&mut W, ObjectKind, u64) -> Result<()>> Sink for Prefixed<'_, W, P> {
    fn prefix(&mut self, kind: ObjectKind, size: u64) -> Result<()> {
        (self.prefix)(self.out, kind, size)
    }
}

/// One cursor per consumer. Pack windows and decompression buffers stay private.
pub struct Reader<'a, H: HashKind> {
    pub(super) store: &'a ObjectStore<H>,
    catalog: Option<Catalog<H>>,
    last: Option<usize>,
    next_body: Option<(Id<H>, usize, u64)>,
    reused_lookups: usize,
    scratch: Scratch<H>,
    headers: headers::Headers,
    pin: bool,
    lookup: Lookup,
    frames: Frames,
    failed_entry: bool,
    pub(super) links_only: bool,
    link_pack: Option<LinkPack<H>>,
}

/// A completely read pack whose exact generation can be checked again.
pub struct ReadPack<H: HashKind> {
    path: std::path::PathBuf,
    pack: PackStamp,
    index: PackStamp,
    ids: Vec<Id<H>>,
}

impl<H: HashKind> ReadPack<H> {
    pub fn current(&self) -> bool {
        same_pack(&self.path, &self.pack, &self.index)
    }

    pub fn ids(&self) -> &[Id<H>] {
        &self.ids
    }
}

fn same_pack(path: &std::path::Path, pack: &PackStamp, index: &PackStamp) -> bool {
    fs::metadata(path).is_ok_and(|m| *pack == m.into())
        && fs::metadata(path.with_extension("idx")).is_ok_and(|m| *index == m.into())
}

struct LinkPack<H: HashKind> {
    catalog: Catalog<H>,
    path: std::path::PathBuf,
    opened: OpenedPack,
    index: PackStamp,
    slot: usize,
    peers: Vec<(std::path::PathBuf, PackStamp)>,
    entries: HashMap<Id<H>, (u64, ordered::Reach, bool)>,
    unread: Option<usize>,
    verify_links: bool,
}

impl<H: HashKind> LinkPack<H> {
    fn check(&self) -> Result<()> {
        // A writer that reuses an object refreshes the pack's time, not its bytes.
        let same_bytes = |index: &Index<H>| index.same_bytes(&self.opened.stamp, &self.opened.file).unwrap_or(false);
        if self.catalog.changed()
            || !fs::metadata(&self.path).is_ok_and(|m| self.opened.stamp.same_file(&m.into()))
            || !self.catalog.indexes.get(self.slot).and_then(Slot::loaded).is_some_and(same_bytes)
            || !fs::metadata(self.path.with_extension("idx")).is_ok_and(|m| self.index == m.into())
            || self.peers.iter().any(|(path, stamp)| !fs::metadata(path).is_ok_and(|m| *stamp == m.into()))
        {
            return Err(Error::invalid("pack inventory changed during retention walk"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lookup {
    Ordinary,
    BatchDisk,
    BatchHeader,
}

// Only read-only pack inspection can skip a pack that fails its opening checks.
enum Frames {
    Required,
    Inspect,
    Rejected,
}

impl Frames {
    fn read(&self, file: &File, path: &std::path::Path, bytes: &mut [u8], pos: u64) -> Result<()> {
        // Keep ordinary corruption recovery, but never discard a duplicate on a failed read.
        file.read_exact_at(bytes, pos).map_err(|e| match self {
            Self::Required => invalid(),
            Self::Inspect | Self::Rejected => Error::io("read pack frame", path, e),
        })
    }
}

#[derive(Default)]
struct TreeWork {
    count: usize,
    bytes: u64,
    compressed: u64,
    decode: Duration,
    streams: decode_work::Streams,
    hash: Duration,
    output: Duration,
}

fn blob_headers<H: HashKind>(
    index: &Index<H>,
    file: &File,
    end: u64,
    offsets: &[u64],
    workers: usize,
) -> Result<Option<(usize, u64, u64)>> {
    let trace = trace_ranges();
    if trace {
        fori_core::trace::number("odb", "boundary_pack", index.checksum);
    }
    let work = std::env::var_os("FORI_TRACE_FETCH_WORK").map(|_| ordered::Work::default());
    let mut scan = ordered::Scan::buffered(file, end);
    scan.work = work.as_ref();
    let mut sources = ordered::Sources::default();
    let mut bases = window::Window::default();
    // Requested offsets already have dense slots. Only unrequested bases need a map.
    let Some(limit) = index.count.checked_sub(offsets.len()) else { return Ok(None) };
    // Parse each requested prefix once. Resolve all chains together, even
    // when a forward REF crosses a range and returns to an earlier row.
    let lookup = |id: &Id<H>| index.find(id)?.ok_or_else(invalid);
    let mut entries = if workers > 1 { Some(scan.parallel(offsets, workers, lookup)?) } else { None };
    let resolution = (entries.is_some() && work.is_some()).then(Instant::now);
    let mut serial_marks: Option<Vec<u64>> = None;
    let mut extra = HashMap::new();
    let mut state = None;
    for (row, &start) in offsets.iter().enumerate() {
        // Workers have already checked these offsets and headers. Keep the
        // slots intact: another chain may still need a whole blob as its base.
        if entries.as_ref().is_some_and(|rows| rows[row].is_blob()) {
            continue;
        }
        let mut pos = start;
        let mut target = Some(row);
        loop {
            if !(12..end).contains(&pos) {
                return Ok(None);
            }
            // Earlier requested rows already terminated in blobs. Only a REF
            // can take a chain back to this row or ahead of the frontier.
            let mark = match target {
                Some(i) if i < row => break,
                Some(i) => serial_marks.as_mut().map(|rows| &mut rows[i]),
                None => Some(extra.entry(pos).or_default()),
            };
            if let Some(mark) = mark {
                if *mark == start {
                    return Ok(None);
                }
                if *mark != 0 {
                    break;
                }
                *mark = start;
                if extra.len() > limit {
                    return Ok(None);
                }
            }
            // Keep the ordered scan resident during out-of-order base reads.
            let entry = if let (Some(entries), Some(i)) = (&mut entries, target) {
                use std::ops::ControlFlow::{Break, Continue};
                match entries[i].visit(start, i == row) {
                    Continue(link) => link,
                    Break(owner) if owner == start => return Ok(None),
                    Break(_) => break,
                }
            } else if pos == start {
                scan.requested(pos, &offsets[row + 1..], &mut state, lookup)?
            } else {
                // Borrow either side of the ordered cursor without moving it.
                let prefix = scan.buffered_at(pos);
                let next = pos + prefix.len() as u64;
                let mut tail = bases.cursor(index.checksum, Region { file, pos: next, end });
                let entry =
                    boundary_entry(prefix.chain(&mut tail), pos, target.is_some(), &mut state, work.as_ref(), lookup)?;
                if trace {
                    sources.base(pos, start, next, tail.region.pos);
                }
                entry
            };
            if trace {
                sources.record(&entry, target.is_some());
            }
            let base = match entry {
                Link::Whole(ObjectKind::Blob) => break,
                Link::Whole(_) => return Ok(None),
                Link::Ofs(base) => {
                    // A forward REF may have taken us past the starting row.
                    // Restrict the search only with this entry's own position.
                    if let Some(i) = target {
                        target = ordered::prior_row(&offsets[..i], base);
                        if trace {
                            sources.prior(i, target);
                        }
                        pos = base;
                        continue;
                    }
                    base
                }
                Link::Ref(base) => {
                    if base >= start {
                        // Even an incidental REF can jump back to the root.
                        // Before the first jump it is the only requested row
                        // on this chain. Mark it before following the link.
                        if let Some(entries) = &mut entries {
                            entries[row].mark(start);
                        } else if serial_marks.is_none() {
                            serial_marks.insert(vec![0; offsets.len()])[row] = start;
                        }
                    }
                    base
                }
            };
            pos = base;
            target = offsets.binary_search(&base).ok();
        }
    }
    if let Some(work) = &work {
        let elapsed = resolution.map_or(Duration::ZERO, |start| start.elapsed());
        fori_core::trace::number("fetch", "range_resolve_ns", elapsed.as_nanos());
        work.emit();
    }
    if trace {
        sources.emit(offsets.len());
    }
    Ok(Some((offsets.len() + extra.len(), scan.calls, scan.bytes)))
}

fn boundary_entry<H: HashKind>(
    mut input: impl BufRead,
    pos: u64,
    requested: bool,
    state: &mut Option<zlib_rs::Inflate>,
    work: Option<&ordered::Work>,
    lookup: impl FnOnce(&Id<H>) -> Result<u64>,
) -> Result<Link> {
    let (entry, size) = buffered_header::<H>(&mut input, pos)?;
    // A forward REF can reach a later target before its ordered turn.
    if requested && !matches!(entry, Entry::Whole(_)) {
        let start = work.map(ordered::Work::start);
        delta_size(input, size, state)?;
        if let (Some(work), Some(start), Some(z)) = (work, start, state.as_ref()) {
            work.record(start, z.total_in());
        }
    }
    Ok(match entry {
        Entry::Whole(kind) => Link::Whole(kind),
        Entry::Ofs(base) => Link::Ofs(base),
        Entry::Ref(id) => Link::Ref(lookup(&id)?),
    })
}

fn delta_size(input: impl BufRead, size: u64, state: &mut Option<zlib_rs::Inflate>) -> Result<u64> {
    let mut prefix = [0; 20];
    let n = size.min(20) as usize;
    let mut decoder = match state.take() {
        Some(z) => Decoder::reuse(input, z),
        None => Decoder::new(input),
    };
    decoder.read_exact(&mut prefix[..n]).map_err(|_| invalid())?;
    *state = Some(decoder.state());
    Ok(delta::sizes(&mut &prefix[..n])?.1)
}

fn beyond_end() -> Error {
    Error::invalid("offset beyond end of packfile (truncated pack?)")
}

pub(super) fn frame_end<H: HashKind>(index: &Index<H>) -> Result<u64> {
    let (file, metadata) = crate::open_pack_file(&index.path).map_err(|e| Error::io("open pack", &index.path, e))?;
    pack_end(&file, metadata, index, None, &Frames::Required).map(|(end, _)| end)
}

fn pack_end<H: HashKind>(
    file: &File,
    metadata: fs::Metadata,
    index: &Index<H>,
    first: Option<(u64, &mut window::Window<H>)>,
    frames: &Frames,
) -> Result<(u64, PackStamp)> {
    let len = metadata.len();
    let end = len.checked_sub(H::LEN as u64).filter(|&n| n >= 12).ok_or_else(invalid)?;
    let mut page = first.and_then(|(pos, window)| {
        let bytes = window.opening(Region { file, pos, end })?;
        Some((pos, window, bytes))
    });
    let mut header = [0; 12];
    if let Some((12, _, bytes)) = &mut page {
        header.copy_from_slice(bytes.get(..12).ok_or_else(invalid)?);
        bytes.drain(..12);
    } else {
        frames.read(file, &index.path, &mut header, 0)?;
    }
    let [b'P', b'A', b'C', b'K', 0, 0, 0, 2 | 3, a, b, c, d] = header else { return Err(invalid()) };
    if u32::from_be_bytes([a, b, c, d]) as usize != index.count {
        return Err(Error::corrupt(format!(
            "packfile {} claims to have a different number of objects than its index",
            index.path.display()
        )));
    }
    let mut trailer = H::Bytes::default();
    if let Some((pos, _, bytes)) = &mut page
        && bytes.len() as u64 == len - *pos
    {
        let body = bytes.len().checked_sub(H::LEN).ok_or_else(invalid)?;
        trailer.as_mut().copy_from_slice(bytes.get(body..).ok_or_else(invalid)?);
        bytes.truncate(body);
    } else {
        frames.read(file, &index.path, trailer.as_mut(), end)?;
    }
    if trailer.as_ref() != index.checksum.as_bytes() {
        return Err(invalid());
    }
    let stamp = metadata.into();
    if let Some((pos, window, bytes)) = page {
        window.seed(index.checksum, &stamp, pos, bytes);
    }
    Ok((end, stamp))
}

impl<H: HashKind> Reader<'_, H> {
    /// Prove the named objects decode and hash correctly using only this pack, including their delta chains.
    /// This checks pack framing, not unrelated entries or the whole-pack digest.
    /// Pass offsets from the checked index in pack order and recheck both file identities before using the proof.
    pub fn verify_pack_entries(
        &mut self,
        index: &Index<H>,
        entries: impl IntoIterator<Item = (u64, Id<H>)>,
        current: impl Fn(&fs::Metadata) -> bool,
    ) -> Result<()> {
        let io = |e| Error::io("verify pack", &index.path, e);
        let (file, metadata) = crate::open_pack_file(&index.path).map_err(io)?;
        let changed = || io(io::Error::new(io::ErrorKind::Interrupted, "pack changed during verification"));
        if !current(&metadata) {
            return Err(changed());
        }
        let (end, stamp) = pack_end(&file, metadata, index, None, &Frames::Required)?;
        let opened = OpenedPack { file, end, stamp };
        for (offset, id) in entries {
            self.store.resolve::<true, false, _>(
                (index, &opened, 0),
                (offset, &id, false),
                None,
                Some(&mut io::sink()),
                |_, _, _| Ok(()),
                &mut self.scratch,
            )?;
        }
        if !current(&opened.file.metadata().map_err(io)?) {
            return Err(changed());
        }
        Ok(())
    }

    // Packed output is dead by the time a lookup falls back to loose input.
    pub(super) fn loose_scratch(&mut self) -> (&mut std::path::PathBuf, &mut Vec<u8>, &mut Option<zlib_rs::Inflate>) {
        (&mut self.scratch.loose_path, &mut self.scratch.output, &mut self.scratch.state)
    }

    pub fn store(&self) -> &ObjectStore<H> {
        self.store
    }

    /// An already loaded index can answer display membership without a new
    /// catalog snapshot. A miss says nothing about loose or other copies.
    pub fn display_pack_hit(&self, id: &Id<H>) -> Result<bool> {
        if self.store.shows()
            && let Some(catalog) = self.catalog.as_ref().filter(|catalog| catalog.complete.get().is_some())
        {
            for index in catalog.iter() {
                if index.find(id)?.is_some() {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// A received link needs a stored copy, not just a readable staging file.
    pub fn stored_header(&mut self, id: &Id<H>) -> Result<(ObjectKind, u64)> {
        let info = self.header(id)?;
        self.require_stored(id)?;
        Ok(info)
    }

    /// Read and verify a link-bearing body without a separate header lookup.
    pub fn stored_body(&mut self, id: &Id<H>, into: &mut Vec<u8>) -> Result<ObjectKind> {
        let kind = self.read_links(id, into)?;
        self.require_stored(id)?;
        Ok(kind)
    }

    fn require_stored(&self, id: &Id<H>) -> Result<()> {
        if self.catalog.as_ref().is_some_and(|snapshot| snapshot.has_temporary)
            && *id != self.store.empty_tree
            && !self.store.stored(id)?
        {
            return Err(fori_core::Reason::Missing(id.to_string()).into());
        }
        Ok(())
    }

    /// Classify a large pack in physical order. Stored blobs never need a body read.
    /// Use `retained` only for placement that will not retire source packs.
    pub fn prepare_links(&mut self, track: bool, retained: bool) -> Result<()> {
        let catalog = self.store.catalog(false)?;
        let multiple = catalog.indexes.len() > 1;
        if multiple && (track || catalog.indexes.len() > PINNED) {
            return Ok(());
        }
        let catalog = if catalog.changed() || multiple { self.store.catalog(true)? } else { catalog };
        if catalog.has_temporary || !catalog.multi.is_empty() || catalog.indexes.len() > PINNED {
            return Ok(());
        }
        if catalog.indexes.len() != 1 && (track || self.store.dirs().nth(1).is_some()) {
            return Ok(());
        }
        let mut checked = Vec::new();
        for slot in &catalog.indexes {
            let path = slot.path.with_extension("idx");
            let stamp = PackStamp::from(fs::metadata(&path).map_err(|e| Error::io("stat pack index", &path, e))?);
            let Some(index) = slot.open(catalog.report)? else { return Ok(()) };
            checked.push((index, path, stamp));
        }
        let Some((number, &(index, _, ref index_stamp))) = checked.iter().enumerate().max_by_key(|(_, r)| r.0.count)
        else {
            return Ok(());
        };
        if index.count == 0 || !track && index.count < 8192 {
            return Ok(());
        }
        // Only the usual large history pack with a handful of new entries
        // pays for this scan. Don't alter duplicate pack lookup priority.
        let peer_rows = checked
            .iter()
            .filter(|(peer, _, _)| !std::ptr::eq(index, *peer))
            .map(|r| r.0.count)
            .fold(0usize, usize::saturating_add);
        if peer_rows > 4096 {
            return Ok(());
        }
        let mut peers = Vec::new();
        index.verify_checksum()?;
        index.verify_names()?;
        for (peer, path, stamp) in &checked {
            if std::ptr::eq(index, *peer) {
                continue;
            }
            peer.verify_checksum()?;
            for row in 0..peer.count {
                if index.lower_bound(&peer.id(row)?)?.1 {
                    return Ok(());
                }
            }
            peers.push((path.clone(), stamp.clone()));
        }
        let path = index.path.clone();
        let order = index.reverse().or_else(|_| index.order(true))?;
        let offsets = order.iter().map(|&(pos, _)| pos).collect::<Vec<_>>();
        let (file, meta) = super::open_pack_file(&path).map_err(|e| Error::io("open pack", &path, e))?;
        let (end, stamp) = pack_end(&file, meta, index, None, &Frames::Required)?;
        let roles = ordered::reachability(&file, end, &offsets, |id| index.find(id)?.ok_or_else(invalid))?;
        let mut entries = HashMap::with_capacity(order.len());
        for (&(offset, row), role) in order.iter().zip(roles) {
            entries.insert(index.id(row)?, (offset, role, false));
        }
        let local = self.store.dirs().next().is_some_and(|dir| path.parent() == Some(dir.join("pack").as_path()));
        let verify_links =
            !local || (!retained || track) && !index.verified.get().is_some_and(|(verified, _)| *verified == stamp);
        let proof = LinkPack {
            catalog: catalog.clone(),
            path,
            opened: OpenedPack { file, end, stamp },
            index: index_stamp.clone(),
            slot: number,
            peers,
            unread: (track && local).then_some(entries.len()),
            verify_links,
            entries,
        };
        proof.check()?;
        self.catalog = Some(catalog);
        self.link_pack = Some(proof);
        Ok(())
    }

    fn active_link_pack(&self) -> Option<&LinkPack<H>> {
        let proof = self.link_pack.as_ref()?;
        Arc::ptr_eq(&proof.catalog, self.catalog.as_ref()?).then_some(proof)
    }

    pub fn packed_link_kind(&self, id: &Id<H>) -> Option<ObjectKind> {
        self.packed_link_state(id).map(|(kind, _)| kind)
    }

    /// A completed read belongs to this reader's prepared pack, not its peers.
    pub fn packed_link_state(&self, id: &Id<H>) -> Option<(ObjectKind, bool)> {
        if *id == self.store.empty_tree {
            return None;
        }
        let &(_, role, read) = self.active_link_pack()?.entries.get(id)?;
        Some((role.kind(), read))
    }

    pub fn covers_link_pack(&self, roots: &HashSet<Id<H>>) -> bool {
        self.active_link_pack().is_some_and(|pack| pack.entries.keys().all(|id| roots.contains(id)))
    }

    pub(super) fn read_prepared_links(&mut self, id: &Id<H>, out: &mut Vec<u8>) -> Option<Result<ObjectKind>> {
        let proof = self.link_pack.as_ref()?;
        if !Arc::ptr_eq(&proof.catalog, self.catalog.as_ref()?) || *id == self.store.empty_tree {
            return None;
        }
        let &(offset, role, _) = proof.entries.get(id)?;
        if role == ordered::Reach::Blob {
            return Some(Ok(ObjectKind::Blob));
        }
        let index = proof.catalog.indexes.get(proof.slot)?.loaded()?;
        let mut resolve = |verify: bool| {
            let source = (index, &proof.opened, proof.slot);
            let entry = (offset, id, true);
            let headers = Some(&mut self.headers);
            let body = Some(&mut *out);
            let prefix = |_: &mut Vec<u8>, _, _| Ok(());
            if verify {
                self.store.resolve::<true, false, _>(source, entry, headers, body, prefix, &mut self.scratch)
            } else {
                self.store.resolve::<false, false, _>(source, entry, headers, body, prefix, &mut self.scratch)
            }
        };
        Some(resolve(proof.verify_links).map(|(kind, _)| {
            let limit = self.store.options.delta_cache_bytes.unwrap_or(crate::DEFAULT_DELTA_BASE_CACHE);
            if matches!(role, ordered::Reach::Base(_))
                && out.len() < limit
                && let Ok(mut cache) = self.store.packs.cache.lock()
            {
                cache.insert(
                    Base {
                        pack: index.checksum,
                        stamp: proof.opened.stamp.clone(),
                        offset,
                        kind,
                        data: Arc::new(out.clone()),
                        recent: false,
                    },
                    limit,
                );
            }
            kind
        }))
    }

    pub(super) fn note_link_read(&mut self, id: &Id<H>, pinned: bool) {
        let Some(proof) = &mut self.link_pack else { return };
        if !pinned {
            proof.unread = None;
        } else if let Some((_, _, done)) = proof.entries.get_mut(id)
            && !std::mem::replace(done, true)
            && let Some(unread) = &mut proof.unread
        {
            *unread -= 1;
        }
    }

    /// Only seal after the caller's entire link walk succeeds. A fallback
    /// or off-pack dependency prevents reuse as a closed set.
    pub fn completed_link_pack(&self) -> Option<ReadPack<H>> {
        let proof = self.active_link_pack().filter(|pack| pack.unread == Some(0))?;
        let ids = proof.entries.keys().copied().collect();
        Some(ReadPack { path: proof.path.clone(), pack: proof.opened.stamp.clone(), index: proof.index.clone(), ids })
    }

    pub fn check_link_pack(&self) -> Result<()> {
        self.link_pack.as_ref().map_or(Ok(()), LinkPack::check)
    }

    /// Warm at most one already opened index for a pending blob boundary.
    /// This is only a read-ahead hint: every edge still needs a checked lookup.
    pub fn prepare_boundary(&self, ids: &[Id<H>]) -> Result<Option<usize>> {
        let Some(catalog) = &self.catalog else { return Ok(None) };
        // Other packs, MIDX or temporary entries can route the batch elsewhere.
        // Never discover a pack or open a descriptor on the strength of a hint.
        let [slot] = catalog.indexes.as_slice() else { return Ok(None) };
        if catalog.has_temporary || !catalog.multi.is_empty() || catalog.report.is_some() {
            return Ok(None);
        }
        let Some(index) = slot.loaded().filter(|index| index.opened.get().is_some()) else { return Ok(None) };
        index.prepare_lookups(ids.iter().map(|id| id.as_bytes().first().copied()))
    }

    /// Time verified whole packed trees in a separate diagnostic walk only.
    pub fn measure_tree_work(&mut self) {
        self.scratch.tree_work = Some(Box::default());
    }

    /// Emit once after the walk so Trace2 formatting stays outside its timers.
    pub fn report_tree_work(&mut self) {
        if let Some(work) = self.scratch.tree_work.take() {
            fori_core::trace::number("fetch", "tree_count", work.count);
            fori_core::trace::number("fetch", "tree_bytes", work.bytes);
            fori_core::trace::number("fetch", "tree_compressed", work.compressed);
            fori_core::trace::number("fetch", "tree_decode_ns", work.decode.as_nanos());
            fori_core::trace::number("fetch", "tree_hash_ns", work.hash.as_nanos());
            fori_core::trace::number("fetch", "tree_output_ns", work.output.as_nanos());
            work.streams.emit();
        }
    }

    /// Index searches skipped by verified reads after an exact header lookup.
    pub fn reused_lookups(&self) -> usize {
        self.reused_lookups
    }

    /// Batch queries require a valid pack number. A disk-size-only query
    /// uses reverse positions without requesting the object header.
    pub fn batch_metadata(&mut self, header: bool) {
        self.lookup = if header { Lookup::BatchHeader } else { Lookup::BatchDisk };
    }

    /// A size-only batch can project the low nibble of a one-byte header
    /// without accepting its representation type as evidence of an object.
    pub fn untyped_batch_size(&self, id: &Id<H>) -> Result<Option<u64>> {
        let Some(catalog) = self.catalog.as_ref().filter(|_| self.lookup == Lookup::BatchHeader) else {
            return Ok(None);
        };
        let Some((slot, offset)) = catalog.preferred_for(id, self.lookup)? else { return Ok(None) };
        let index = catalog.indexes.get(slot).and_then(Slot::loaded).ok_or_else(invalid)?;
        let Some(opened) = index.opened.get() else { return Ok(None) };
        if offset >= 12 || offset >= opened.end {
            return Ok(None);
        }
        let mut first = [0];
        opened.file.read_exact_at(&mut first, offset).map_err(|e| Error::io("read pack", &index.path, e))?;
        let metadata = opened.file.metadata().map_err(|e| Error::io("stat pack", &index.path, e))?;
        if PackStamp::from(metadata) != opened.stamp {
            return Err(Error::invalid("pack changed during size query"));
        }
        Ok((first[0] & 0x80 == 0).then_some(u64::from(first[0] & 15)))
    }

    pub(super) fn fsck_indexes(&mut self) -> Result<Catalog<H>> {
        if matches!(self.frames, Frames::Required) {
            return Err(Error::invalid("pack inspection requires an fsck reader"));
        }
        if self.catalog_moved() {
            self.catalog = Some(self.store.inspection_indexes()?);
            self.last = None;
            self.next_body = None;
            self.headers = Default::default();
        }
        self.catalog.clone().ok_or_else(invalid)
    }

    /// The last lookup found the name but no structurally usable pack or loose copy.
    pub fn missing_frame(&self, err: &Error) -> bool {
        self.rejected_frame() && matches!(err.reason(), fori_core::Reason::Missing(_))
    }

    /// An indexed entry failed decoding, as distinct from a rejected frame or a missing name.
    pub fn corrupt_entry(&self, err: &Error) -> bool {
        self.failed_entry && matches!(err.reason(), fori_core::Reason::Corrupt(_))
    }

    /// Already rejected bytes, for missing-link diagnostics only. Never object evidence.
    pub fn take_failed_tree(&mut self, id: &Id<H>, err: &Error) -> Option<Vec<u8>> {
        if !self.corrupt_entry(err) || !err.is_hash_path_mismatch() {
            return None;
        }
        self.scratch.failed_tree.take().and_then(|(name, bytes)| (name == *id).then_some(bytes))
    }

    pub(super) fn rejected_frame(&self) -> bool {
        matches!(self.frames, Frames::Rejected)
    }

    pub(super) fn catalog_moved(&self) -> bool {
        self.catalog.as_ref().is_none_or(|snapshot| snapshot.changed())
    }

    pub(super) fn ordered_header_hints(&mut self, catalog: &Catalog<H>) -> bool {
        // A resident image gives pack_order and header the same immutable
        // offsets. Multiple packs could use another preferred copy.
        if !self.pin || !matches!(self.frames, Frames::Required) || catalog.has_temporary || !catalog.multi.is_empty() {
            return false;
        }
        let [slot] = catalog.indexes.as_slice() else { return false };
        slot.loaded().is_some_and(Index::resident)
            && Arc::ptr_eq(self.catalog.get_or_insert_with(|| catalog.clone()), catalog)
    }

    pub(super) fn hint_ordered_header(&mut self, catalog: &Catalog<H>, id: Id<H>, slot: usize, offset: u64) {
        if slot == 0 && self.catalog.as_ref().is_some_and(|active| Arc::ptr_eq(active, catalog)) {
            self.next_body = Some((id, slot, offset));
        }
    }

    pub(super) fn packed<const VERIFY: bool, W: Write>(
        &mut self,
        id: &Id<H>,
        refresh: bool,
        output: Option<&mut W>,
        prefix: impl FnMut(&mut W, ObjectKind, u64) -> Result<()>,
    ) -> Result<Option<(ObjectKind, u64)>> {
        self.failed_entry = false;
        if self.scratch.fsck {
            self.scratch.failed_tree = None;
        }
        if !refresh && self.rejected_frame() {
            self.frames = Frames::Inspect;
        }
        let mut sink = output.map(|out| Prefixed { out, prefix });
        self.packed_except::<VERIFY>(id, refresh, None, sink.as_mut().map(|sink| sink as &mut dyn Sink))
    }

    fn packed_except<'o, const VERIFY: bool>(
        &mut self,
        id: &Id<H>,
        refresh: bool,
        excluded: Option<&std::path::Path>,
        mut output: Option<&mut (dyn Sink + 'o)>,
    ) -> Result<Option<(ObjectKind, u64)>> {
        // Only reuse the index result, never a header or body. Preserve pack
        // search order, even if the header used a different display hint.
        let location = self.next_body.take();
        let location = if refresh || self.catalog.is_none() {
            self.catalog = Some(match self.frames {
                Frames::Required => self.store.catalog(refresh)?,
                Frames::Inspect | Frames::Rejected => self.store.inspection_indexes()?,
            });
            self.last = None;
            self.headers = Default::default();
            None
        } else {
            location.filter(|(name, _, _)| (VERIFY || output.is_none()) && name == id)
        };
        let catalog = self.catalog.as_ref().ok_or_else(invalid)?;
        let preferred = catalog.preferred_for(id, self.lookup)?;
        // Display walks often stay in a small history pack. Avoid promoting an
        // unrelated large index on misses. MIDX and verification keep priority.
        let display = !VERIFY || self.store.packs.report.is_some();
        let first =
            preferred.map(|(i, off)| (i, Some(off))).or_else(|| self.last.filter(|_| display).map(|i| (i, None)));
        let rest = (0..catalog.indexes.len()).filter(|&i| first.is_none_or(|p| p.0 != i)).map(|i| (i, None));
        let mut failure = None;
        let mut retired = false;
        for (i, known) in first.into_iter().chain(rest) {
            let Some(idx) = catalog.indexes.get(i).ok_or_else(invalid)?.open(catalog.report)? else { continue };
            if excluded == Some(idx.path.as_path()) {
                continue;
            }
            // Check residency before lookup: an offset read from disk during
            // concurrent promotion need not come from the resident image.
            let remember = !VERIFY
                && output.is_none()
                && self.pin
                && i < PINNED
                && known.is_none()
                && !catalog.has_temporary
                && idx.resident();
            let offset = match (known, &location) {
                (Some(offset), _) => offset,
                (None, Some((_, slot, offset))) if *slot == i => {
                    self.reused_lookups = self.reused_lookups.saturating_add(1);
                    *offset
                }
                _ => {
                    let Some(offset) = idx.find(id)? else { continue };
                    offset
                }
            };
            // Keep a window per pinned descriptor for interleaved batch requests.
            let slot = if self.pin { i.min(PINNED) } else { 0 };
            // Bound descriptors per snapshot. A descriptor pinned for batch display stays
            // valid across a rename, without sharing seek positions between readers. Any
            // other verified read outside a display command is evidence that the object is still stored under this
            // name, so check that it is the same file. Opening it again costs far more.
            let local;
            let current = |opened: &&OpenedPack| {
                self.pin
                    || !VERIFY
                    || self.store.shows()
                    || fs::metadata(&idx.path).is_ok_and(|meta| opened.stamp == meta.into())
            };
            let opened = if let Some(opened) = idx.opened.get().filter(current) {
                opened
            } else {
                let (file, meta) = match crate::open_pack_file(&idx.path) {
                    Ok(f) => f,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        retired = true;
                        continue;
                    }
                    Err(e) => return Err(Error::io("open", &idx.path, e)),
                };
                let first =
                    if self.pin && i < PINNED { Some((offset, self.scratch.windows.slot(slot)?)) } else { None };
                let (end, stamp) = match pack_end(&file, meta, idx, first, &self.frames) {
                    Ok(info) => info,
                    Err(err)
                        if !matches!(self.frames, Frames::Required)
                            && matches!(err.reason(), fori_core::Reason::Corrupt(_)) =>
                    {
                        let _ = writeln!(io::stderr().lock(), "error: packfile {}: {err}", idx.path.display());
                        self.frames = Frames::Rejected;
                        continue;
                    }
                    Err(err) => {
                        if let Some(report) = self.store.packs.report
                            && let fori_core::Reason::Corrupt(reason) = err.reason()
                        {
                            report(reason);
                            failure = Some(err);
                            continue;
                        }
                        return Err(err);
                    }
                };
                let pack = OpenedPack { file, end, stamp };
                match if i < PINNED { idx.opened.set(pack) } else { Err(pack) } {
                    Ok(()) => idx.opened.get().ok_or_else(invalid)?,
                    // Another image, or another reader, already has the shared place.
                    Err(pack) => {
                        local = pack;
                        &local
                    }
                }
            };
            if self.lookup == Lookup::BatchHeader && offset > opened.end {
                return Err(beyond_end());
            }
            let mut started = false;
            let mut emit = |out: &mut (dyn Sink + 'o), kind: ObjectKind, size: u64| {
                started = true;
                out.prefix(kind, size)
            };
            let result = self.store.resolve::<VERIFY, false, _>(
                (idx, opened, slot),
                (offset, id, self.links_only),
                (self.pin && i < PINNED && (output.is_none() || self.links_only)).then_some(&mut self.headers),
                output.as_deref_mut(),
                &mut emit,
                &mut self.scratch,
            );
            match result {
                Ok(info) => {
                    if display {
                        self.last = Some(i);
                    }
                    if remember && info.0 != ObjectKind::Blob {
                        self.next_body = Some((*id, i, offset));
                    }
                    return Ok(Some(info));
                }
                Err(e) if !started && matches!(e.reason(), fori_core::Reason::Corrupt(_)) => failure = Some(e),
                Err(e) => return Err(e),
            }
            if excluded.is_none() && !self.scratch.seen.is_empty() {
                let result = self.store.resolve::<true, true, _>(
                    (idx, opened, slot),
                    (offset, id, self.links_only),
                    None,
                    output.as_deref_mut(),
                    |out: &mut (dyn Sink + 'o), kind: ObjectKind, size: u64| {
                        started = true;
                        out.prefix(kind, size)
                    },
                    &mut self.scratch,
                );
                match result {
                    Ok(info) => return Ok(Some(info)),
                    Err(e) if started => return Err(e),
                    Err(_) => (),
                }
            }
        }
        // A known entry vanished even if directory timestamps are coarse.
        if retired {
            self.catalog = None;
        }
        self.failed_entry = failure.is_some() && !matches!(self.frames, Frames::Required);
        failure.map_or(Ok(None), Err)
    }
}
impl<H: HashKind> ObjectStore<H> {
    pub(super) fn with_inspection_reader<T>(
        &self,
        indexes: &Catalog<H>,
        read: impl FnOnce(&mut Reader<'_, H>) -> Result<T>,
    ) -> Result<T> {
        self.with_reader(|reader| {
            reader.catalog = Some(indexes.clone());
            reader.frames = Frames::Inspect;
            read(reader)
        })
    }

    fn other_pack(&self, base: &Id<H>, damaged: &Index<H>, bytes: &mut Vec<u8>) -> Result<Option<(ObjectKind, u64)>> {
        bytes.clear();
        let mut sink = Prefixed { out: bytes, prefix: |_: &mut Vec<u8>, _, _| Ok(()) };
        self.reader().packed_except::<true>(base, false, Some(&damaged.path), Some(&mut sink))
    }

    fn resolve<const VERIFY: bool, const RECOVER: bool, W: Write + ?Sized>(
        &self,
        (idx, opened, slot): (&Index<H>, &OpenedPack, usize),
        (mut pos, id, links_only): (u64, &Id<H>, bool),
        mut headers: Option<&mut headers::Headers>,
        output: Option<&mut W>,
        prefix: impl FnOnce(&mut W, ObjectKind, u64) -> Result<()>,
        scratch: &mut Scratch<H>,
    ) -> Result<(ObjectKind, u64)> {
        // fsck distinguishes a decoded object under the wrong name from a failed unpack.
        let mut verify_id = |actual: Id<H>, kind, bytes: Option<&[u8]>| {
            if actual == *id {
                Ok(())
            } else if scratch.fsck {
                if kind == ObjectKind::Tree
                    && let Some(bytes) = bytes
                    && bytes.len() <= super::loose::body_capacity(bytes.len() as u64)
                {
                    let mut tree = Vec::new();
                    tree.try_reserve_exact(bytes.len()).map_err(|_| invalid())?;
                    tree.extend_from_slice(bytes);
                    scratch.failed_tree = Some((*id, tree));
                }
                Err(Error::hash_path_mismatch(actual))
            } else {
                Err(invalid())
            }
        };
        let window = scratch.windows.slot(slot)?;
        window.display_bodies = !VERIFY && self.packs.nearby_tree_blocks && output.is_some();
        if window.bind(&opened.stamp)
            && let Some(cache) = headers.as_mut()
        {
            cache.forget(slot);
        }
        let file = &opened.file;
        let end = opened.end;
        let mut target = None;
        let seen = &mut scratch.seen;
        let stack = &mut scratch.chain;
        seen.clear();
        stack.clear();
        let (kind, mut data) = 'chain: loop {
            if pos < 12 || pos >= end || seen.len() >= idx.count {
                return Err(invalid());
            }
            // Only after a failed chain walk, try replacing a damaged ancestor
            // by its verified loose copy. OFS deltas need the reverse index.
            if RECOVER && !seen.is_empty() {
                let base = idx.id(idx.storage_position(pos, self.options.in_memory_reverse_index, None)?.0)?;
                let mut bytes = Vec::new();
                for dir in self.dirs() {
                    bytes.clear();
                    let path = super::loose_path(dir, &base);
                    if let Ok((kind, size)) = super::loose::read(&path, &base, Some(&mut bytes)) {
                        if output.is_none() {
                            return Ok((kind, target.unwrap_or(size)));
                        }
                        break 'chain (kind, Arc::new(bytes));
                    }
                }
                // A second pack may have a complete copy of this ancestor.
                // Never recurse into recovery there, or two broken chains
                // could refer back to each other. Verify even for header reads.
                if let Ok(Some((kind, size))) = self.other_pack(&base, idx, &mut bytes) {
                    if output.is_none() {
                        return Ok((kind, target.unwrap_or(size)));
                    }
                    break 'chain (kind, Arc::new(bytes));
                }
            }
            // A decoded base is bound to this pack generation. A direct
            // verified hit still checks the requested ID below.
            if !RECOVER
                && (!stack.is_empty() || output.is_some() && !scratch.delta.is_empty())
                && let Some(hit) =
                    self.packs.cache.lock().map_err(|_| invalid())?.get((idx.checksum, pos), &opened.stamp)
            {
                break hit;
            }
            // A cached edge is usable only after reading the target's own size.
            // Follow one hop at a time so cycles and depth limits still apply.
            match headers.as_ref().and_then(|cache| cache.get(slot, pos)) {
                Some(Header::Blob | Header::Whole(ObjectKind::Blob, _)) if links_only => {
                    if let Some(cache) = &mut headers {
                        cache.remember_blob(slot, pos, stack);
                    }
                    return Ok((ObjectKind::Blob, 0));
                }
                Some(Header::Whole(kind, size)) if output.is_none() => return Ok((kind, target.unwrap_or(size))),
                Some(Header::Delta { base, size }) if output.is_none() && !links_only => {
                    if !seen.insert(pos) {
                        return Err(invalid());
                    }
                    target.get_or_insert(size);
                    pos = base;
                    continue;
                }
                Some(Header::Base(next)) if output.is_none() && target.is_some() => {
                    if !seen.insert(pos) {
                        return Err(invalid());
                    }
                    pos = next;
                    continue;
                }
                _ => (),
            }
            let mut input = window.cursor(idx.checksum, Region { file, pos, end });
            let (entry, size) = buffered_header(&mut input, pos)?;
            let next = match entry {
                Entry::Whole(kind) => {
                    if links_only && kind == ObjectKind::Blob {
                        if let Some(cache) = headers {
                            cache.remember_blob(slot, pos, stack);
                        }
                        return Ok((kind, 0));
                    }
                    if output.is_none() {
                        if let Some(cache) = headers {
                            cache.remember(slot, pos, Header::Whole(kind, size));
                        }
                        return Ok((kind, target.unwrap_or(size)));
                    }
                    if stack.is_empty() {
                        let start = input.region.pos;
                        let timing = scratch.tree_work.as_mut().filter(|_| VERIFY && kind == ObjectKind::Tree);
                        let sample = timing.map(|work| (work, decode_work::Prefix::new(input.current_span())));
                        let mut refills = sample.as_ref().map(|_| decode_work::Refills::default());
                        input.refills = refills.as_mut();
                        if VERIFY && kind == ObjectKind::Tree {
                            input.tree_body(size);
                        }
                        let mut decoder = match scratch.state.take() {
                            Some(z) => Decoder::reuse(input, z),
                            None => Decoder::new(input),
                        };
                        let buf = &mut scratch.output;
                        // Bound both allocation and growth even for a forged pack header.
                        let capacity = super::loose::body_capacity(size);
                        if buf.len() < capacity {
                            buf.resize(capacity, 0);
                        }
                        let buf = buf.get_mut(..capacity).ok_or_else(invalid)?;
                        let mut remaining = size;
                        let sink = output.ok_or_else(invalid)?;
                        if size <= buf.len() as u64 {
                            let start = sample.as_ref().map(|_| Instant::now());
                            let bytes = decoder.body(buf, size as usize).map_err(|_| invalid())?;
                            let decoded = start.map(|_| Instant::now());
                            if VERIFY {
                                verify_id(hash_object::<H>(kind, bytes)?, kind, Some(bytes))?;
                            }
                            let verified = start.map(|_| Instant::now());
                            let state = scratch.state.insert(decoder.state());
                            prefix(sink, kind, size)?;
                            sink.write_all(bytes).map_err(|e| Error::io("write object", &idx.path, e))?;
                            if let (Some((work, prefix)), Some(start), Some(decoded), Some(verified), Some(reads)) =
                                (sample, start, decoded, verified, refills)
                            {
                                work.output += verified.elapsed();
                                work.decode += decoded - start;
                                work.hash += verified - decoded;
                                work.count += 1;
                                work.bytes = work.bytes.saturating_add(size);
                                work.compressed = work.compressed.saturating_add(state.total_in());
                                work.streams.record(prefix, size, state.total_in(), decoded - start);
                                work.streams.add_refills(reads);
                            }
                            if VERIFY && kind == ObjectKind::Tree && trace_ranges() {
                                fori_core::trace::number("odb", "buffered_tree_bytes", size);
                            }
                            return Ok((kind, size));
                        }
                        // A streamed answer cannot be retracted on a late checksum
                        // error. Validate first without trusting the size for allocation.
                        if VERIFY {
                            let mut hash = fori_core::ObjectHasher::<H>::new(kind, size);
                            let mut left = size;
                            loop {
                                let n = decoder.read(buf).map_err(|_| invalid())?;
                                if n == 0 {
                                    break;
                                }
                                left = left.checked_sub(n as u64).ok_or_else(invalid)?;
                                hash.update(&buf[..n]);
                            }
                            if left != 0 {
                                return Err(invalid());
                            }
                            verify_id(hash.finish()?, kind, None)?;
                            let state = decoder.state();
                            let input = window.cursor(idx.checksum, Region { file, pos: start, end });
                            decoder = Decoder::reuse(input, state);
                        }
                        let mut hash = VERIFY.then(|| fori_core::ObjectHasher::<H>::new(kind, size));
                        prefix(sink, kind, size)?;
                        loop {
                            let n = decoder.read(buf).map_err(|_| invalid())?;
                            if n == 0 {
                                break;
                            }
                            remaining = remaining.checked_sub(n as u64).ok_or_else(invalid)?;
                            if let Some(hash) = hash.as_mut() {
                                hash.update(&buf[..n]);
                            }
                            sink.write_all(&buf[..n]).map_err(|e| Error::io("write object", &idx.path, e))?;
                        }
                        scratch.state = Some(decoder.state());
                        if remaining != 0 || (if let Some(hash) = hash { hash.finish()? != *id } else { false }) {
                            return Err(invalid());
                        }
                        return Ok((kind, size));
                    }
                    let mut bytes = Vec::new();
                    expand(input, size, &mut scratch.state, &mut bytes)?;
                    break (kind, Arc::new(bytes));
                }
                Entry::Ofs(base) => base,
                Entry::Ref(id) => idx.find(&id)?.ok_or_else(invalid)?,
            };
            if !seen.insert(pos) {
                return Err(invalid());
            }
            if output.is_none() && !links_only {
                if target.is_none() {
                    let size = delta_size(input, size, &mut scratch.state)?;
                    if self.shows()
                        && let Some(cache) = headers.as_mut()
                    {
                        cache.remember(slot, pos, Header::Delta { base: next, size });
                    }
                    target = Some(size);
                } else if let Some(cache) = headers.as_mut() {
                    cache.remember(slot, pos, Header::Base(next));
                }
            } else {
                stack.push((pos, input.region.pos, size));
            }
            pos = next;
        };
        if links_only && kind == ObjectKind::Blob {
            if let Some(cache) = headers {
                cache.remember_blob(slot, pos, stack);
            }
            return Ok((kind, 0));
        }
        if stack.is_empty() {
            let out = output.ok_or_else(invalid)?;
            let size = data.len() as u64;
            if VERIFY {
                verify_id(hash_object::<H>(kind, &data)?, kind, Some(&data))?;
            }
            prefix(out, kind, size)?;
            out.write_all(&data).map_err(|e| Error::io("write object", &idx.path, e))?;
            return Ok((kind, size));
        }
        while let Some((offset, start, size)) = stack.pop() {
            let input = window.cursor(idx.checksum, Region { file, pos: start, end });
            let delta = if size <= 32 << 10 {
                // Small delta programs need output headroom to enter the
                // inflater's fast loop, even though their declared size is tiny.
                let mut decoder = match scratch.state.take() {
                    Some(z) => Decoder::reuse(input, z),
                    None => Decoder::new(input),
                };
                let capacity = super::loose::body_capacity(size);
                if scratch.delta.len() < capacity {
                    scratch.delta.resize(capacity, 0);
                }
                let delta = decoder.body(&mut scratch.delta[..capacity], size as usize).map_err(|_| invalid())?;
                scratch.state = Some(decoder.state());
                delta
            } else {
                expand(input, size, &mut scratch.state, &mut scratch.delta)?;
                &scratch.delta
            };
            // A result that will be cached as a base must not keep the room of
            // a larger one before it, which the cache would be charged for.
            if !stack.is_empty() {
                scratch.result = Vec::new();
            }
            delta::apply(&data, delta, &mut scratch.result)?;
            if !RECOVER {
                let base =
                    Base { pack: idx.checksum, stamp: opened.stamp.clone(), offset: pos, kind, data, recent: false };
                self.packs
                    .cache
                    .lock()
                    .map_err(|_| invalid())?
                    .insert(base, self.options.delta_cache_bytes.unwrap_or(crate::DEFAULT_DELTA_BASE_CACHE));
            }
            pos = offset;
            if stack.is_empty() {
                break;
            }
            data = Arc::new(std::mem::take(&mut scratch.result));
        }
        let data = &scratch.result;
        if let Some(out) = output {
            if VERIFY {
                verify_id(hash_object(kind, data)?, kind, Some(data))?;
            }
            prefix(out, kind, data.len() as u64)?;
            out.write_all(data).map_err(|e| Error::io("write object", &idx.path, e))?;
        }
        Ok((kind, target.unwrap_or(data.len() as u64)))
    }
}
