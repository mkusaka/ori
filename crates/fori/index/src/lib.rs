//! The index, its extensions and edits.
#![forbid(unsafe_code)]

mod bitmap;
mod cache;
pub use cache::CacheTree;
pub mod changes;
mod decode;
mod emit;
mod encode;
mod image;
pub use image::{Image, MonitorView, Slot};
mod layout;
mod merge;
pub use merge::{Edit, WriteOptions};
mod offsets;
mod rewrite;
mod sparse;
pub use sparse::SparseWriter;
mod splice;
pub use splice::Splice;
mod split;
pub use split::SplitWrite;
mod stat;
#[cfg(test)]
mod storage_tests;
mod undo;
pub use undo::ResolveUndo;
mod untracked;
mod untracked_builder;
mod varint;
use decode::{bad, take, word};
use fori_core::{Error, FileDigest, HashKind, Id, Result};
pub use stat::{Comparison, StatData, StatOptions, Timestamp};
use std::ops::Range;
pub use untracked::{UntrackedCache, UntrackedDir, UntrackedHeader};
pub use untracked_builder::UntrackedBuilder;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Flags {
    pub assume_valid: bool,
    pub skip_worktree: bool,
    pub intent_to_add: bool,
    pub fsmonitor_valid: bool,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Entry<'a, H: HashKind> {
    pub path: &'a [u8],
    pub mode: u32,
    pub id: Id<H>,
    pub stage: u8,
    pub flags: Flags,
    pub stat: StatData,
}

struct Extension {
    tag: [u8; 4],
    payload: Range<usize>,
}
/// Physical index, possibly the delta half of a split index. Use `Image`
/// to resolve a shared base and obtain logical slots.
pub struct Index<H: HashKind> {
    bytes: Vec<u8>,
    version: u32,
    end: usize,
    checksum: Id<H>,
    layout: layout::Layout,
    extensions: Vec<Extension>,
    monitor: Option<bitmap::Monitor>,
}
impl<H: HashKind> Index<H> {
    pub fn empty() -> Self {
        let mut bytes = b"DIRC\0\0\0\x02\0\0\0\0".to_vec();
        let mut digest = H::File::default();
        digest.update(&bytes);
        let checksum = digest.finish();
        bytes.extend_from_slice(checksum.as_bytes());
        Self {
            bytes,
            version: 2,
            end: 12,
            checksum,
            layout: layout::Layout::default(),
            extensions: Vec::new(),
            monitor: None,
        }
    }
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
    /// Check structure and order. Like ordinary Git reads, retain the trailer
    /// without hashing the file; integrity checks call `verify_checksum`.
    pub fn parse(bytes: Vec<u8>) -> Result<Self> {
        Self::parse_at(bytes, Timestamp::default(), false)
    }
    fn parse_at(bytes: Vec<u8>, time: Timestamp, nanos: bool) -> Result<Self> {
        Self::decode::<true, true>(bytes, time, nanos)
    }
    fn decode<const RANGES: bool, const RACY: bool>(bytes: Vec<u8>, time: Timestamp, nanos: bool) -> Result<Self> {
        let (body, trailer) =
            bytes.split_at_checked(bytes.len().checked_sub(H::LEN).ok_or_else(bad)?).ok_or_else(bad)?;
        let checksum = Id::<H>::from_bytes(trailer).ok_or_else(bad)?;
        let mut data = body;
        if take(&mut data, 4)? != b"DIRC" {
            return Err(bad());
        }
        let version = word(&mut data)?;
        if !(2..=4).contains(&version) {
            return Err(Error::unsupported("index version"));
        }
        let count = word(&mut data)? as usize;
        let layout = layout::Layout::read::<H, RANGES, RACY>(&mut data, body, count, version, time, nanos)?;
        let end = body.len() - data.len();
        let mut extensions = Vec::new();
        while !data.is_empty() {
            let tag: [u8; 4] = take(&mut data, 4)?.try_into().map_err(|_| bad())?;
            let len = word(&mut data)? as usize;
            let start = body.len() - data.len();
            take(&mut data, len)?;
            match &tag {
                b"TREE" | b"REUC" | b"UNTR" | b"FSMN" | b"EOIE" | b"IEOT" | b"link" | b"sdir" => {
                    extensions.push(Extension { tag, payload: start..body.len() - data.len() })
                }
                [b'A'..=b'Z', ..] => (),
                _ => return Err(Error::unsupported("mandatory index extension")),
            }
        }
        let mut index = Self { bytes, version, end, checksum, layout, extensions, monitor: None };
        if index.layout.unnamed && index.extension(b"link").is_none()
            || index.layout.sparse && index.extension(b"sdir").is_none()
        {
            return Err(bad());
        }
        if index.extension(b"sdir").is_some_and(|payload| !payload.is_empty()) {
            return Err(Error::unsupported("sparse directory extension payload"));
        }
        if let Some(link) = index.extension(b"link")
            && link.len() < H::LEN
        {
            return Err(bad());
        }
        if index.extension(b"link").is_none()
            && let Some(data) = index.extension(b"FSMN")
        {
            index.monitor = Some(bitmap::Monitor::parse(data, count)?);
        }
        Ok(index)
    }
    pub fn len(&self) -> usize {
        self.layout.rows.len()
    }
    pub fn is_empty(&self) -> bool {
        self.layout.rows.is_empty()
    }
    /// The stored trailer, not a digest calculated on read.
    pub fn checksum(&self) -> Id<H> {
        self.checksum
    }
    /// For fsck. An all-zero trailer denotes index.skipHash, as in Git's verify_hdr.
    pub fn verify_checksum(&self) -> Result<()> {
        if self.checksum.is_null() {
            return Ok(());
        }
        let end = self.bytes.len().checked_sub(H::LEN).ok_or_else(bad)?;
        let mut hash = H::File::default();
        hash.update(self.bytes.get(..end).ok_or_else(bad)?);
        if hash.finish() != self.checksum {
            return Err(Error::corrupt("index checksum"));
        }
        Ok(())
    }
    pub fn version(&self) -> u32 {
        self.version
    }
    pub fn extension(&self, tag: &[u8; 4]) -> Option<&[u8]> {
        let ext = self.extensions.iter().find(|e| &e.tag == tag)?;
        self.bytes.get(ext.payload.clone())
    }
    pub fn cursor(&self) -> Cursor<'_, H> {
        Cursor { index: self, position: 0 }
    }
    fn names(&self) -> &[u8] {
        if self.version == 4 { &self.layout.names } else { &self.bytes }
    }
    fn row(&self, n: usize) -> Result<Entry<'_, H>> {
        let span = self.layout.rows.get(n).ok_or_else(bad)?;
        span.entry(&self.bytes, span.path(self.names())?, self.monitor.as_ref().is_some_and(|m| m.valid(n)))
    }
    fn offset(&self, n: usize) -> Result<usize> {
        if n == self.len() {
            return Ok(self.end);
        }
        self.layout.rows.get(n).map(|s| s.offset as usize).ok_or_else(bad)
    }
    fn lower(&self, path: &[u8], stage: u8) -> usize {
        let names = self.names();
        self.layout.rows.partition_point(|s| s.path(names).is_ok_and(|p| (p, s.stage()) < (path, stage)))
    }
}

/// Lending cursor. Seeking never replays compressed entries.
pub struct Cursor<'a, H: HashKind> {
    index: &'a Index<H>,
    position: usize,
}
impl<'a, H: HashKind> Cursor<'a, H> {
    pub fn position(&self) -> usize {
        self.position
    }
    pub fn advance(&mut self) -> Result<Option<Entry<'a, H>>> {
        if self.index.extension(b"link").is_some() {
            return Err(Error::unsupported("iteration requires shared index"));
        }
        self.raw_advance()
    }
    /// Advance without decoding the stat fields and object name. The validated
    /// layout supplies the full pathname even after seeking into a v4 prefix run.
    pub fn advance_path(&mut self) -> Result<Option<&'a [u8]>> {
        if self.index.extension(b"link").is_some() {
            return Err(Error::unsupported("iteration requires shared index"));
        }
        if self.position == self.index.len() {
            return Ok(None);
        }
        let span = self.index.layout.rows.get(self.position).ok_or_else(bad)?;
        let path = span.path(self.index.names())?;
        self.position += 1;
        Ok(Some(path))
    }
    fn raw_advance(&mut self) -> Result<Option<Entry<'a, H>>> {
        if self.position == self.index.len() {
            return Ok(None);
        }
        let e = self.index.row(self.position)?;
        self.position += 1;
        Ok(Some(e))
    }
    pub fn seek(&mut self, n: usize) -> Result<()> {
        if n > self.index.len() {
            return Err(Error::invalid("index position"));
        }
        self.position = n;
        Ok(())
    }
    /// Entries below a directory, excluding a file of the same name.
    pub fn directory(&mut self, dir: &[u8]) -> Result<Range<usize>> {
        if self.index.extension(b"link").is_some() {
            return Err(Error::unsupported("range requires shared index"));
        }
        Ok(self.index.layout.directory(self.index.names(), dir))
    }
    pub fn get(&mut self, path: &[u8], stage: u8) -> Result<Option<Entry<'a, H>>> {
        if self.index.extension(b"link").is_some() {
            return Err(Error::unsupported("lookup requires shared index"));
        }
        self.position = self.index.lower(path, stage);
        Ok(self.raw_advance()?.filter(|e| e.path == path && e.stage == stage))
    }
}
