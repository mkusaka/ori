use crate::{Entry, Index, Timestamp, bitmap::Monitor, decode::bad};
use fori_core::{Error, HashKind, Id, Result};
use std::{
    ops::{Deref, Range},
    sync::atomic::{AtomicU32, Ordering},
};

// Never reuse a live slot's identity, even if the allocator reuses the
// backing buffer, the trailer is all zeroes or the bytes are identical.
pub(super) fn identity() -> Result<u32> {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
        .map_err(|_| Error::unsupported("index image identity exhausted"))
}

/// A zero-based ordinal, meaningful only for the image that issued it.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct Slot(pub(super) u32, pub(super) u32);
impl Slot {
    pub(super) fn belongs_to(self, owner: u32, count: usize) -> bool {
        crate::bitmap::evidence::owns(owner, count, self.0, self.index())
    }
    pub fn index(self) -> usize {
        self.1 as usize
    }
}

/// Fields used when merging a tree with the logical index. Checkout stat
/// data and filesystem monitor state cannot affect a staged comparison.
#[derive(Clone, Copy)]
pub struct DiffEntry<'a, H: HashKind> {
    pub path: &'a [u8],
    pub mode: u32,
    pub id: Id<H>,
    pub stage: u8,
    pub skip_worktree: bool,
    pub intent_to_add: bool,
}

/// Validated logical entries. The caller retains the identity of the file
/// from which this image was read for the check under lock.
pub struct Image<H: HashKind> {
    index: Index<H>,
    delta: Option<Vec<u8>>,
    shared: Option<Box<(Index<H>, Vec<u64>)>>,
}
impl<H: HashKind> Deref for Image<H> {
    type Target = Index<H>;
    fn deref(&self) -> &Self::Target {
        &self.index
    }
}
impl<H: HashKind> Image<H> {
    pub fn empty() -> Self {
        Self { index: Index::empty(), delta: None, shared: None }
    }
    /// Plain read-tree can replace a zero-byte file. Retain its exact lock-check image.
    pub fn empty_file() -> Self {
        Self { delta: Some(Vec::new()), ..Self::empty() }
    }
    pub fn open(bytes: Vec<u8>, timestamp: Timestamp, nanoseconds: bool) -> Result<Self> {
        Self::open_with(bytes, timestamp, nanoseconds, |_| Err(Error::unsupported("split index requires shared base")))
    }
    /// Read-only cached diff needs neither a worktree timestamp nor an
    /// eager directory table. Entries and ordering are still validated, and
    /// directory queries use sorted path boundaries instead. No racy slots.
    pub fn open_for_diff(bytes: Vec<u8>) -> Result<Self> {
        Self::open_for_diff_with(bytes, |_| Err(Error::unsupported("split index requires shared base")))
    }
    pub fn open_for_diff_with(bytes: Vec<u8>, shared: impl FnOnce(Id<H>) -> Result<Vec<u8>>) -> Result<Self> {
        let index = Index::<H>::decode::<false, false>(bytes, Timestamp::default(), false)?;
        Self::resolve(index, Timestamp::default(), false, shared)
    }
    /// Sequential worktree scans need racy slots but build their own directory view.
    pub fn open_for_scan(
        bytes: Vec<u8>,
        timestamp: Timestamp,
        shared: impl FnOnce(Id<H>) -> Result<Vec<u8>>,
    ) -> Result<Self> {
        let index = Index::<H>::decode::<false, true>(bytes, timestamp, false)?;
        Self::resolve(index, timestamp, false, shared)
    }
    /// Keep the base for subsequent delta writes, distinct from sparse expansion.
    pub fn shared_base(&self) -> Option<&Index<H>> {
        self.shared.as_deref().map(|(base, _)| base)
    }
    pub(super) fn deleted_slots(&self) -> &[u64] {
        self.shared.as_deref().map_or(&[], |(_, deleted)| deleted.as_slice())
    }
    /// `shared` is called only with the checksum requested by a split index.
    pub fn open_with(
        bytes: Vec<u8>,
        timestamp: Timestamp,
        nanoseconds: bool,
        shared: impl FnOnce(Id<H>) -> Result<Vec<u8>>,
    ) -> Result<Self> {
        let index = Index::<H>::parse_at(bytes, timestamp, nanoseconds)?;
        Self::resolve(index, timestamp, nanoseconds, shared)
    }
    fn resolve(
        index: Index<H>,
        timestamp: Timestamp,
        nanoseconds: bool,
        shared: impl FnOnce(Id<H>) -> Result<Vec<u8>>,
    ) -> Result<Self> {
        if let Some(id) = index.shared_id()? {
            let base = Index::parse(shared(id)?)?;
            let (expanded, deleted) = index.expand_at(&base, timestamp, nanoseconds)?;
            Ok(Self { index: expanded, delta: Some(index.into_bytes()), shared: Some(Box::new((base, deleted))) })
        } else {
            Ok(Self { index, delta: None, shared: None })
        }
    }
    /// Opt into a full scan after querying the physical monitor. Its slot
    /// numbers cannot survive expansion. Keep the original bytes for CAS.
    pub fn prepare_sparse_scan(&mut self) -> bool {
        if !self.has_sparse_directories() || self.delta.is_some() || !self.sparse_extensions(true) {
            return false;
        }
        self.index.extensions.retain(|e| &e.tag != b"FSMN");
        self.index.monitor = None;
        true
    }

    /// Expand sparse directories before issuing slots. The lock still has to
    /// compare against the unexpanded file read from disk.
    pub fn expand_sparse(
        self,
        timestamp: Timestamp,
        nanoseconds: bool,
        expand: impl FnMut(Entry<'_, H>, &mut crate::SparseWriter<H>) -> Result<()>,
    ) -> Result<Self> {
        self.rewrite_sparse(timestamp, nanoseconds, false, expand)
    }

    /// A selective rewrite retains the sparse format and untouched directory rows.
    pub fn rewrite_sparse(
        self,
        timestamp: Timestamp,
        nanoseconds: bool,
        sparse: bool,
        mut expand: impl FnMut(Entry<'_, H>, &mut crate::SparseWriter<H>) -> Result<()>,
    ) -> Result<Self> {
        if self.extension(b"sdir").is_none() {
            return Ok(self);
        }
        if self.delta.is_some() {
            return Err(Error::unsupported("split sparse index"));
        }
        let _region =
            fori_core::trace::region("index", if sparse { "expand_index_to_pattern" } else { "ensure_full_index" });
        let mut writer = self.sparse_writer(sparse)?;
        for slot in self.slots() {
            let entry = self.entry(slot)?;
            if entry.mode == 0o040000 {
                expand(entry, &mut writer)?;
            } else {
                writer.push(entry)?;
            }
        }
        let index = Index::parse_at(writer.finish(None, false)?, timestamp, nanoseconds)?;
        Ok(Self { index, delta: Some(self.index.into_bytes()), shared: None })
    }
    /// Bytes read from the index path, not the materialized logical index.
    pub fn original_bytes(&self) -> &[u8] {
        self.delta.as_deref().unwrap_or_else(|| self.as_bytes())
    }
    pub fn slot(&self, n: usize) -> Option<Slot> {
        (n < self.len()).then_some(Slot(self.layout.owner, n as u32))
    }
    pub fn slots(&self) -> impl ExactSizeIterator<Item = Slot> + DoubleEndedIterator + use<H> {
        let owner = self.layout.owner;
        (0..self.len() as u32).map(move |n| Slot(owner, n))
    }
    /// Validate a selection before consuming any pages of it.
    pub fn owns(&self, s: Slot) -> bool {
        s.belongs_to(self.layout.owner, self.len())
    }
    fn checked(&self, s: Slot) -> Result<usize> {
        if self.owns(s) { Ok(s.index()) } else { Err(Error::invalid("slot belongs to another index image")) }
    }
    pub fn entry(&self, s: Slot) -> Result<Entry<'_, H>> {
        self.index.row(self.checked(s)?)
    }
    pub fn diff_entry(&self, s: Slot) -> Result<DiffEntry<'_, H>> {
        let span = self.layout.rows.get(self.checked(s)?).ok_or_else(bad)?;
        let Entry { path, mode, id, stage, flags, .. } = span.entry(&self.bytes, span.path(self.names())?, false)?;
        Ok(DiffEntry { path, mode, id, stage, skip_worktree: flags.skip_worktree, intent_to_add: flags.intent_to_add })
    }
    /// Decoded name and all fixed fields, excluding compressed names and padding.
    pub fn evidence_row(&self, s: Slot) -> Result<(&[u8], &[u8])> {
        let row = self.layout.rows.get(self.checked(s)?).ok_or_else(bad)?;
        let start = row.offset as usize;
        let fixed = self.bytes.get(start..start + row.fixed_len::<H>()).ok_or_else(bad)?;
        Ok((row.path(self.names())?, fixed))
    }
    pub fn path(&self, s: Slot) -> Result<&[u8]> {
        self.layout.rows.get(self.checked(s)?).ok_or_else(bad)?.path(self.names())
    }
    /// Half-open ordinals below `dir`; the root is the empty prefix.
    pub fn directory(&self, dir: &[u8]) -> Range<usize> {
        self.layout.directory(self.names(), dir)
    }
    /// Candidates under the timestamp and granularity supplied at open.
    pub fn racy(&self) -> &[Slot] {
        &self.layout.racy
    }
    /// Nonzero stages in index order, without visiting ordinary entries.
    pub fn conflicts(&self) -> impl ExactSizeIterator<Item = Slot> + '_ {
        self.layout.conflicts.iter().map(|&n| Slot(self.layout.owner, n))
    }
    pub fn monitor(&self) -> Option<MonitorView<'_>> {
        self.index.monitor.as_ref().map(|monitor| MonitorView { monitor, owner: self.layout.owner, count: self.len() })
    }
}

/// Saved monitor evidence, not a statement that a path is still clean.
#[derive(Clone, Copy)]
pub struct MonitorView<'a> {
    monitor: &'a Monitor,
    owner: u32,
    count: usize,
}
impl<'a> MonitorView<'a> {
    pub fn version(self) -> u32 {
        self.monitor.version
    }
    /// v1 timestamps are rendered as decimal bytes, as for Git's hook.
    pub fn token(self) -> &'a [u8] {
        &self.monitor.token
    }
    pub fn valid(self, slot: Slot) -> bool {
        slot.belongs_to(self.owner, self.count) && self.monitor.valid(slot.index())
    }
}
