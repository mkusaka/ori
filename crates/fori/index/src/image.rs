use crate::{Entry, Index, Timestamp, bitmap::Monitor, decode::bad};
use fori_core::{Error, HashKind, Id, Result};
use std::ops::{Deref, Range};

/// A zero-based ordinal, meaningful only for the image that issued it.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct Slot(pub(crate) u32);
impl Slot {
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

/// Validated logical entries. The caller retains the identity of the file
/// from which this image was read for the check under lock.
pub struct Image<H: HashKind> {
    index: Index<H>,
    delta: Option<Vec<u8>>,
}
impl<H: HashKind> Deref for Image<H> {
    type Target = Index<H>;
    fn deref(&self) -> &Self::Target {
        &self.index
    }
}
impl<H: HashKind> Image<H> {
    pub fn empty() -> Self {
        Self { index: Index::empty(), delta: None }
    }
    pub fn open(bytes: Vec<u8>, timestamp: Timestamp, nanoseconds: bool) -> Result<Self> {
        Self::open_with(bytes, timestamp, nanoseconds, |_| Err(Error::unsupported("split index requires shared base")))
    }
    /// `shared` is called only with the checksum requested by a split index.
    pub fn open_with(
        bytes: Vec<u8>,
        timestamp: Timestamp,
        nanoseconds: bool,
        shared: impl FnOnce(Id<H>) -> Result<Vec<u8>>,
    ) -> Result<Self> {
        let index = Index::<H>::parse_at(bytes, timestamp, nanoseconds)?;
        if let Some(id) = index.shared_id()? {
            let base = Index::parse(shared(id)?)?;
            let expanded = index.expand_at(&base, timestamp, nanoseconds)?;
            Ok(Self { index: expanded, delta: Some(index.bytes) })
        } else {
            Ok(Self { index, delta: None })
        }
    }
    /// Bytes read from the index path, not the materialized split index.
    pub fn original_bytes(&self) -> &[u8] {
        self.delta.as_deref().unwrap_or_else(|| self.as_bytes())
    }
    pub fn slot(&self, n: usize) -> Option<Slot> {
        (n < self.len()).then_some(Slot(n as u32))
    }
    pub fn slots(&self) -> impl ExactSizeIterator<Item = Slot> + DoubleEndedIterator + use<H> {
        (0..self.len() as u32).map(Slot)
    }
    pub fn entry(&self, s: Slot) -> Result<Entry<'_, H>> {
        self.index.row(s.index())
    }
    pub fn path(&self, s: Slot) -> Result<&[u8]> {
        self.layout.rows.get(s.index()).ok_or_else(bad)?.path(self.names())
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
        self.layout.conflicts.iter().copied().map(Slot)
    }
    pub fn monitor(&self) -> Option<MonitorView<'_>> {
        self.index.monitor.as_ref().map(|monitor| MonitorView { monitor, count: self.len() })
    }
}

/// Saved monitor evidence, not a statement that a path is still clean.
#[derive(Clone, Copy)]
pub struct MonitorView<'a> {
    monitor: &'a Monitor,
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
        slot.index() < self.count && self.monitor.valid(slot.index())
    }
}
