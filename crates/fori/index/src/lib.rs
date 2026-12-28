//! The index, its extensions and edits.
#![forbid(unsafe_code)]

mod bitmap;
mod cache;
pub use cache::CacheTree;
mod decode;
mod encode;
mod merge;
pub use merge::{Edit, WriteOptions};
mod rewrite;
mod split;
mod stat;
#[cfg(test)]
mod storage_tests;
mod undo;
use decode::{bad, take, word};
use fori_core::{Error, FileDigest, HashKind, Id, Result};
pub use stat::{Comparison, StatData, StatOptions, Timestamp};
use std::ops::Range;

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

const BLOCK: usize = 64;
struct Restart {
    offset: usize,
    prefix: Range<usize>,
}
struct Extension {
    tag: [u8; 4],
    payload: Range<usize>,
}
pub struct Index<H: HashKind> {
    bytes: Vec<u8>,
    version: u32,
    count: usize,
    end: usize,
    checksum: Id<H>,
    points: Vec<Restart>,
    prefixes: Vec<u8>,
    extensions: Vec<Extension>,
    monitor: Option<bitmap::Monitor>,
    scratch_len: usize,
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
            count: 0,
            end: 12,
            checksum,
            points: Vec::new(),
            prefixes: Vec::new(),
            extensions: Vec::new(),
            monitor: None,
            scratch_len: 0,
        }
    }
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
    pub fn parse(bytes: Vec<u8>) -> Result<Self> {
        let (body, trailer) =
            bytes.split_at_checked(bytes.len().checked_sub(H::LEN).ok_or_else(bad)?).ok_or_else(bad)?;
        let checksum = Id::<H>::from_bytes(trailer).ok_or_else(bad)?;
        if !checksum.is_null() {
            let mut hash = H::File::default();
            hash.update(body);
            if hash.finish() != checksum {
                return Err(Error::corrupt("index checksum"));
            }
        }
        let mut data = body;
        if take(&mut data, 4)? != b"DIRC" {
            return Err(bad());
        }
        let version = word(&mut data)?;
        if !(2..=4).contains(&version) {
            return Err(Error::unsupported("index version"));
        }
        let count = word(&mut data)? as usize;
        let mut points = Vec::new();
        let mut prefixes = Vec::new();
        let mut scratch = Vec::new();
        let mut scratch_len = 0;
        let mut unnamed = false;
        let mut sparse = false;
        for i in 0..count {
            if version != 4 || i % BLOCK == 0 {
                let start = prefixes.len();
                if scratch.len() > body.len().saturating_sub(start) {
                    return Err(Error::unsupported("index restart storage limit"));
                }
                prefixes.extend_from_slice(&scratch);
                points.push(Restart { offset: body.len() - data.len(), prefix: start..prefixes.len() });
            }
            let e = decode::entry::<H>(&mut data, version, &mut scratch)?;
            unnamed |= e.path.is_empty();
            sparse |= e.mode == 0o040000;
            if version == 4 {
                scratch_len = scratch_len.max(e.path.len());
            }
        }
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
        let mut index =
            Self { bytes, version, count, end, checksum, points, prefixes, extensions, monitor: None, scratch_len };
        if unnamed && index.extension(b"link").is_none() || sparse && index.extension(b"sdir").is_none() {
            return Err(bad());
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
        self.count
    }
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }
    pub fn checksum(&self) -> Id<H> {
        self.checksum
    }
    pub fn version(&self) -> u32 {
        self.version
    }
    pub fn extension(&self, tag: &[u8; 4]) -> Option<&[u8]> {
        let ext = self.extensions.iter().find(|e| &e.tag == tag)?;
        self.bytes.get(ext.payload.clone())
    }
    pub fn cursor(&self) -> Cursor<'_, H> {
        Cursor { index: self, scratch: Vec::with_capacity(self.scratch_len), offset: 12, position: 0 }
    }
}

/// A lending cursor: compressed paths borrow its reusable reconstruction buffer.
pub struct Cursor<'a, H: HashKind> {
    index: &'a Index<H>,
    scratch: Vec<u8>,
    offset: usize,
    position: usize,
}
impl<H: HashKind> Cursor<'_, H> {
    pub fn position(&self) -> usize {
        self.position
    }
    pub fn advance(&mut self) -> Result<Option<Entry<'_, H>>> {
        if self.index.extension(b"link").is_some() {
            return Err(Error::unsupported("iteration requires shared index"));
        }
        self.raw_advance()
    }
    fn raw_advance(&mut self) -> Result<Option<Entry<'_, H>>> {
        if self.position == self.index.count {
            return Ok(None);
        }
        let mut data = self.index.bytes.get(self.offset..self.index.end).ok_or_else(bad)?;
        let mut e = decode::entry(&mut data, self.index.version, &mut self.scratch)?;
        e.flags.fsmonitor_valid = self.index.monitor.as_ref().is_some_and(|m| m.valid(self.position));
        self.offset = self.index.end - data.len();
        self.position += 1;
        Ok(Some(e))
    }
    pub fn seek(&mut self, n: usize) -> Result<()> {
        if n == self.index.count {
            self.offset = self.index.end;
            self.position = n;
            return Ok(());
        }
        if n > self.index.count {
            return Err(Error::invalid("index position"));
        }
        let stride = if self.index.version == 4 { BLOCK } else { 1 };
        let p = self.index.points.get(n / stride).ok_or_else(bad)?;
        self.scratch.clear();
        self.scratch.extend_from_slice(self.index.prefixes.get(p.prefix.clone()).ok_or_else(bad)?);
        self.offset = p.offset;
        self.position = n - n % stride;
        while self.position < n {
            self.raw_advance()?;
        }
        Ok(())
    }
    /// Index positions under a directory, excluding a file of the same name.
    /// The empty directory denotes the repository root.
    pub fn directory(&mut self, dir: &[u8]) -> Result<Range<usize>> {
        if self.index.extension(b"link").is_some() {
            return Err(Error::unsupported("range requires shared index"));
        }
        let dir = dir.strip_suffix(b"/").unwrap_or(dir);
        if dir.is_empty() {
            return Ok(0..self.index.count);
        }
        let mut bound = |end: bool| -> Result<usize> {
            let mut lo = 0;
            let mut hi = self.index.count;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                self.seek(mid)?;
                let e = self.advance()?.ok_or_else(bad)?;
                let cmp = e.path.iter().take(dir.len().saturating_add(1)).cmp(dir.iter().chain(std::iter::once(&b'/')));
                if cmp.is_lt() || (end && cmp.is_eq()) {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            Ok(lo)
        };
        Ok(bound(false)?..bound(true)?)
    }
    pub fn get(&mut self, path: &[u8], stage: u8) -> Result<Option<Entry<'_, H>>> {
        if self.index.extension(b"link").is_some() {
            return Err(Error::unsupported("lookup requires shared index"));
        }
        let mut lo = 0;
        let mut hi = self.index.count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            self.seek(mid)?;
            let e = self.advance()?.ok_or_else(bad)?;
            match (e.path, e.stage).cmp(&(path, stage)) {
                std::cmp::Ordering::Equal => {
                    self.seek(mid)?;
                    return self.advance();
                }
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
            }
        }
        Ok(None)
    }
}
