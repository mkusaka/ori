mod parallel;
use super::{Batch, Entry, Resolver, Verified, invalid, scan};
use crate::{DEFAULT_DELTA_BASE_CACHE, PackIndex, index::PackStamp, pack::Region};
use fori_core::{Error, FileDigest, HashKind, Id, ObjectKind, Result};
use std::{collections::HashMap, fs::File};

#[derive(Debug)]
pub struct PackStat<H: HashKind> {
    pub id: Id<H>,
    pub kind: ObjectKind,
    pub offset: u64,
    pub packed_size: u64,
    /// Inflated size of the entry, i.e. instructions for a delta.
    pub size: u64,
    pub base: Option<Id<H>>,
    pub depth: usize,
}
impl<H: HashKind> PackStat<H> {
    /// Standalone verification has no local object database for collision checks.
    /// Never treat the caller's working directory as an object store.
    pub fn verify_file(index: &PackIndex<H>, diagnostic: Option<&mut Option<Vec<Self>>>) -> Result<Vec<Self>> {
        // Diagnostics need the physical scan even if the index is corrupt.
        let batch = index.scan_file(&index.open_for_scan()?, false, 4, DEFAULT_DELTA_BASE_CACHE)?;
        let result = batch.verify_index(index);
        if result.is_err()
            && let Some(out) = diagnostic
        {
            *out = batch.stats().ok();
        }
        result
    }
}

impl<H: HashKind> PackIndex<H> {
    /// Independently inflate and hash the on-disk pack, including its
    /// deltas. Unlike receiving a foreign pack, this must not compare every
    /// existing object to itself or allocate per-object display statistics.
    pub fn verify_contents(&self) -> Result<()> {
        self.check_file(&self.open_for_scan()?, false)
    }

    /// Verify the bodies, hashes, offsets and CRCs before reporting the pack.
    /// The caller must establish that there is no other copy to compare.
    pub(super) fn fsck_isolated(
        &self,
        receive_cache: usize,
        isolated: impl FnOnce() -> Result<bool>,
        mut found: impl FnMut(Id<H>, ObjectKind),
    ) -> Result<Option<Error>> {
        let file = self.open_for_scan()?;
        let stamp = PackStamp::from(file.metadata().map_err(super::io_error)?);
        let batch = if cfg!(target_os = "macos") {
            // A physical scan keeps widely shared delta bases in one cache.
            self.scan_file(&file, false, 4, receive_cache)?
        } else {
            // Page-local workers already do the parallel part.
            self.scan_file(&file, true, 1, receive_cache)?
        };
        let sidecar = batch.fsck_sidecar(self)?;
        if !self.path.metadata().is_ok_and(|m| PackStamp::from(m) == stamp) || !isolated()? {
            return Err(Error::invalid("pack inventory changed during fsck"));
        }
        batch.fsck_found(&mut found)?;
        Ok(sidecar)
    }

    fn open_for_scan(&self) -> Result<File> {
        crate::open_pack_file(&self.path).map(|(file, _)| file).map_err(|e| Error::io("open", &self.path, e))
    }

    /// Check exactly the inode selected for compressed reuse, without
    /// disturbing any cursor held by another reader of the descriptor.
    pub(crate) fn verify_file(&self, file: &File) -> Result<()> {
        self.check_file(file, true)
    }

    fn check_file(&self, file: &File, reuse: bool) -> Result<()> {
        let stamp = || file.metadata().map(PackStamp::from).map_err(|e| Error::io("stat", &self.path, e));
        let before = stamp()?;
        // Only the producer can reuse a completed check. Explicit checks and
        // retirement verification still read, inflate and hash every entry.
        if reuse && self.verified.get().is_some_and(|(stamp, _)| *stamp == before) {
            return Ok(());
        }
        let batch = self.scan_file(file, true, 4, DEFAULT_DELTA_BASE_CACHE)?;
        let mut blobs = vec![0; batch.items.len().div_ceil(64)];
        batch.check_index(self, Some(&mut blobs), Err)?;
        if !self.same_bytes(&before, file)? {
            return Err(Error::corrupt("pack changed during verification"));
        }
        let _ = self.verified.set((before, blobs));
        Ok(())
    }

    fn scan_file(&self, file: &File, indexed: bool, fallback_workers: usize, cache_limit: usize) -> Result<Batch<H>> {
        let end = file.metadata().map_err(|e| Error::io("stat", &self.path, e))?.len();
        let mut batch = if indexed && let Some(batch) = parallel::scan(self, file, end)? {
            batch
        } else {
            scan::<H>(Region { file, pos: 0, end }, std::io::sink(), false)?
        };
        // Whole objects and page-local chains already have independently
        // computed IDs. Only unresolved dependencies need lookup tables.
        if batch.items.iter().all(|item| item.resolved.is_some()) {
            return Ok(batch);
        }
        let mut resolver = Resolver {
            file,
            offsets: HashMap::with_capacity(batch.items.len()),
            ids: HashMap::with_capacity(batch.items.len()),
            cache: Default::default(),
            limit: cache_limit,
        };
        if !resolver.resolve(&mut batch.items, fallback_workers)? {
            return Err(Error::corrupt("unresolved pack delta"));
        }
        Ok(batch)
    }
}

impl<H: HashKind> Verified<'_, H> {
    /// Compare independently scanned objects to the supplied index, in pack order.
    pub fn verify_index(&self, index: &PackIndex<H>) -> Result<Vec<PackStat<H>>> {
        self.0.batch.verify_index(index)
    }

    /// Inventory only fully checked objects, reporting a damaged optional
    /// sidecar separately so fsck can still check their references.
    pub fn fsck_index(&self, index: &PackIndex<H>, mut found: impl FnMut(Id<H>, ObjectKind)) -> Result<Option<Error>> {
        let sidecar = self.0.batch.fsck_sidecar(index)?;
        self.0.batch.fsck_found(&mut found)?;
        Ok(sidecar)
    }

    /// Statistics without trusting the sidecars, for diagnostics only.
    pub fn stats(&self) -> Result<Vec<PackStat<H>>> {
        self.0.batch.stats()
    }
}

impl<H: HashKind> Batch<H> {
    fn fsck_sidecar(&self, index: &PackIndex<H>) -> Result<Option<Error>> {
        let mut sidecar = None;
        self.check_index(index, None, |err| {
            sidecar = Some(index.fsck_reverse_error(err));
            Ok(())
        })?;
        Ok(sidecar)
    }

    fn fsck_found(&self, found: &mut impl FnMut(Id<H>, ObjectKind)) -> Result<()> {
        for item in &self.items {
            let (id, kind) = item.resolved.ok_or_else(invalid)?;
            found(id, kind);
        }
        Ok(())
    }

    fn verify_index(&self, index: &PackIndex<H>) -> Result<Vec<PackStat<H>>> {
        self.check_index(index, None, Err)?;
        self.with_offsets(|base| index.find(base)?.ok_or_else(invalid))
    }

    fn check_index(
        &self,
        index: &PackIndex<H>,
        mut blobs: Option<&mut [u64]>,
        reverse_error: impl FnOnce(Error) -> Result<()>,
    ) -> Result<()> {
        index.verify_checksum()?;
        let batch = self;
        if batch.checksum != index.checksum() || batch.items.len() != index.count() {
            return Err(invalid());
        }
        index.verify_names()?;
        let order = match index.verify_reverse_index() {
            Ok(()) => index.reverse()?,
            Err(err) => {
                reverse_error(err)?;
                index.order(true)?
            }
        };
        for (item, &(offset, row)) in batch.items.iter().zip(order) {
            let (id, kind) = item.resolved.ok_or_else(invalid)?;
            if kind == ObjectKind::Blob
                && let Some(bits) = blobs.as_deref_mut()
            {
                *bits.get_mut(row / 64).ok_or_else(invalid)? |= 1 << (row % 64);
            }
            if item.offset != offset || index.id(row)? != id || index.crc(row)?.is_some_and(|crc| crc != item.crc) {
                return Err(invalid());
            }
        }
        Ok(())
    }

    /// Print statistics even when the sidecars cannot be trusted. Never
    /// use these rows as evidence that a pack can be found by its index.
    fn stats(&self) -> Result<Vec<PackStat<H>>> {
        let items = &self.items;
        let mut offsets = HashMap::new();
        if items.iter().any(|item| matches!(item.entry, Entry::Ref(_))) {
            offsets.reserve(items.len());
            for item in items {
                offsets.insert(item.resolved.ok_or_else(invalid)?.0, item.offset);
            }
        }
        self.with_offsets(|base| offsets.get(base).copied().ok_or_else(invalid))
    }

    fn with_offsets(&self, lookup: impl Fn(&Id<H>) -> Result<u64>) -> Result<Vec<PackStat<H>>> {
        let items = &self.items;
        let mut rows = Vec::with_capacity(items.len());
        let mut parents = Vec::with_capacity(items.len());
        for item in items {
            let (id, kind) = item.resolved.ok_or_else(invalid)?;
            let offset = item.offset;
            let parent = match item.entry {
                Entry::Whole(_) => None,
                Entry::Ofs(pos) => Some(pos),
                Entry::Ref(base) => Some(lookup(&base)?),
            };
            let parent =
                parent.map(|pos| items.binary_search_by_key(&pos, |r| r.offset).map_err(|_| invalid())).transpose()?;
            let base =
                parent.map(|i| items.get(i).and_then(|r| r.resolved).map(|r| r.0).ok_or_else(invalid)).transpose()?;
            parents.push(parent);
            rows.push(PackStat {
                id,
                kind,
                offset,
                packed_size: item.end.checked_sub(offset).ok_or_else(invalid)?,
                size: item.size,
                base,
                depth: 0,
            });
        }
        // REF deltas can name a later entry. Collapse each path once.
        let mut chain = Vec::new();
        for mut i in 0..rows.len() {
            while let Some(parent) = parents.get_mut(i).ok_or_else(invalid)?.take() {
                chain.push(i);
                i = parent;
            }
            let mut depth = rows.get(i).ok_or_else(invalid)?.depth;
            while let Some(child) = chain.pop() {
                depth += 1;
                rows.get_mut(child).ok_or_else(invalid)?.depth = depth;
            }
        }
        Ok(rows)
    }
}

impl<H: HashKind> PackIndex<H> {
    /// Check the optional reverse sidecar under fsck's diagnostic policy.
    pub fn fsck_reverse_index(&self) -> Result<()> {
        self.verify_reverse_index().map_err(|err| self.fsck_reverse_error(err))
    }

    fn fsck_reverse_error(&self, err: Error) -> Error {
        // Git rejects a wrong-sized reverse index before it tries to map it.
        // Only a directory of exactly the expected size reaches that fatal step.
        if let fori_core::Reason::Io { source, .. } = err.reason()
            && let Some(size) = source.get_ref().and_then(|e| e.downcast_ref::<crate::table::DirectorySize>())
            && size.0 != 12 + 2 * H::LEN as u64 + 4 * self.count() as u64
        {
            return Error::corrupt(format!(
                "reverse-index file {} has invalid size",
                self.path.with_extension("rev").display()
            ));
        }
        err
    }

    /// Check the optional reverse sidecar without inflating the pack.
    pub fn verify_reverse_index(&self) -> Result<()> {
        self.reverse()?;
        verify_reverse(self)
    }
}

// Ordinary catalog lookups check the reverse order, not its file digest.
fn verify_reverse<H: HashKind>(index: &PackIndex<H>) -> Result<()> {
    let path = index.path.with_extension("rev");
    let data = match crate::read_pack_index(&path) {
        Ok(data) => data,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(Error::io("read", path, e)),
    };
    let end = data.len().checked_sub(H::LEN).ok_or_else(invalid)?;
    let (body, trailer) = data.split_at(end);
    let mut digest = H::File::default();
    digest.update(body);
    if digest.finish().as_bytes() != trailer {
        return Err(Error::corrupt(format!("reverse-index file {} has invalid checksum", path.display())));
    }
    Ok(())
}
