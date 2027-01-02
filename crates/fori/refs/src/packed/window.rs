//! An immutable packed-refs descriptor with one fixed read window.
use super::{Peel, PointIndex, Traits, malformed};
use crate::RefName;
use fori_core::{Error, HashKind, Id, Reason, Result};
use std::{
    fs::{File, Metadata},
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
};

const WINDOW: usize = 8192;
const LONG_LINE: &str = "long packed reference line";

type Found<H> = (Vec<u8>, Id<H>, Peel<H>);

pub(crate) struct View {
    path: PathBuf,
    common: PathBuf,
    file: Option<File>,
    stamp: Option<Metadata>,
    end: u64,
    start: u64,
    traits: Traits,
    page: Option<(u64, Vec<u8>)>,
    image: Option<(Vec<u8>, PointIndex)>,
}

impl View {
    pub(crate) fn open(path: &Path, common: &Path) -> Result<Self> {
        let (file, stamp) = match fori_core::open_regular(path) {
            Ok((file, stamp)) => (Some(file), Some(stamp)),
            Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {
                (None, None)
            }
            Err(e) => return Err(Error::io("read packed references", path, e)),
        };
        Ok(Self {
            path: path.to_owned(),
            common: common.to_owned(),
            end: stamp.as_ref().map_or(0, Metadata::len),
            file,
            stamp,
            start: 0,
            traits: Traits::default(),
            page: None,
            image: None,
        })
    }

    fn regular(&self) -> Result<&File> {
        self.file.as_ref().ok_or_else(malformed)
    }

    fn page(&mut self, pos: u64) -> Result<&[u8]> {
        let at = pos / WINDOW as u64 * WINDOW as u64;
        if self.page.as_ref().is_none_or(|(prior, _)| *prior != at) {
            let (_, mut bytes) = self.page.take().unwrap_or_default();
            bytes.resize((self.end.checked_sub(at).ok_or_else(malformed)?.min(WINDOW as u64)) as usize, 0);
            self.regular()?
                .read_exact_at(&mut bytes, at)
                .map_err(|e| Error::io("read packed references", &self.path, e))?;
            self.page = Some((at, bytes));
        }
        let (at, bytes) = self.page.as_ref().ok_or_else(malformed)?;
        bytes.get((pos - at) as usize..).ok_or_else(malformed)
    }

    fn line_at(&mut self, mut pos: u64, out: &mut Vec<u8>) -> Result<u64> {
        let start = out.len();
        while pos < self.end {
            let tail = self.page(pos)?;
            let end = memchr::memchr(b'\n', tail).map(|i| i + 1);
            let count = end.unwrap_or(tail.len());
            if out.len() - start + count > WINDOW {
                return Err(Error::unsupported(LONG_LINE));
            }
            out.extend_from_slice(&tail[..count]);
            pos += count as u64;
            if end.is_some() {
                return Ok(pos);
            }
        }
        Err(malformed())
    }

    fn line_start(&mut self, mut pos: u64, floor: u64) -> Result<u64> {
        let initial = pos;
        while pos > floor {
            let at = ((pos - 1) / WINDOW as u64 * WINDOW as u64).max(floor);
            let block = self.page(at)?.get(..(pos - at) as usize).ok_or_else(malformed)?;
            if let Some(i) = memchr::memrchr(b'\n', block) {
                return Ok(at + i as u64 + 1);
            }
            pos = at;
            if initial - pos > WINDOW as u64 {
                return Err(Error::unsupported(LONG_LINE));
            }
        }
        Ok(floor)
    }

    fn lower_bound<H: HashKind>(&mut self, key: &[u8], exclusive: bool) -> Result<Option<Found<H>>> {
        let (mut lo, mut hi) = (self.start, self.end);
        let mut buf = Vec::new();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let mut start = self.line_start(mid, lo)?;
            if self.page(start)?.starts_with(b"^") {
                if start == lo {
                    return Err(malformed());
                }
                start = self.line_start(start - 1, lo)?;
            }
            buf.clear();
            let next = self.line_at(start, &mut buf)?;
            let (row, _) = self.traits.record::<H>(&buf, malformed)?;
            let cmp = row.name.as_bytes().cmp(key);
            if cmp.is_lt() || exclusive && cmp.is_eq() {
                lo = if next < self.end && self.page(next)?.starts_with(b"^") {
                    let after = self.line_at(next, &mut buf)?;
                    self.traits.record::<H>(&buf, malformed)?;
                    after
                } else {
                    next
                };
                // An inconsistent search interval isn't proof of absence.
                if lo > hi {
                    return Err(malformed());
                }
            } else {
                hi = start;
            }
        }
        if lo == self.end {
            return Ok(None);
        }
        buf.clear();
        let next = self.line_at(lo, &mut buf)?;
        if next < self.end && self.page(next)?.starts_with(b"^") {
            self.line_at(next, &mut buf)?;
        }
        let (row, _) = self.traits.record::<H>(&buf, malformed)?;
        let name = row.name.as_bytes();
        if name < key || exclusive && name == key {
            return Err(malformed());
        }
        Ok(Some((name.to_vec(), row.id, row.peel)))
    }

    fn legacy<H: HashKind>(&mut self) -> Result<()> {
        if self.image.is_none() {
            let mut bytes = vec![0; usize::try_from(self.end).map_err(|_| malformed())?];
            if let Some(file) = &self.file {
                file.read_exact_at(&mut bytes, 0).map_err(|e| Error::io("read packed references", &self.path, e))?;
            }
            let points = PointIndex::build::<H>(&bytes, &self.common)?;
            self.image = Some((bytes, points));
        }
        Ok(())
    }

    fn sorted(&mut self) -> Result<bool> {
        // One ordinary small-file read also handles legacy formats and precise diagnostics.
        if self.image.is_some() {
            return Ok(false);
        }
        if self.start != 0 {
            return Ok(true);
        }
        if self.end < (WINDOW * 8) as u64 || self.page(self.end - 1)? != b"\n" {
            return Ok(false);
        }
        let first = self.page(0)?;
        let (traits, rest) = Traits::read(first)?;
        if traits.sorted {
            self.start = (first.len() - rest.len()) as u64;
            self.traits = traits;
        }
        Ok(self.start != 0)
    }

    pub(crate) fn first<H: HashKind>(&mut self, prefix: &[u8], after: Option<&[u8]>) -> Result<Option<Found<H>>> {
        let found = (|| {
            if !self.sorted()? {
                return Ok(None);
            }
            let bound = after.map_or(prefix, |a| a.max(prefix));
            self.lower_bound(bound, after == Some(bound)).map(Some)
        })();
        let result = match found {
            Ok(Some(row)) => row.filter(|(name, _, _)| name.starts_with(prefix)),
            Err(e)
                if !matches!(e.reason(), Reason::Corrupt(_))
                    && !matches!(e.reason(), Reason::Unsupported(msg) if msg == LONG_LINE) =>
            {
                return Err(e);
            }
            _ => {
                self.legacy::<H>()?;
                let (bytes, index) = self.image.as_ref().ok_or_else(malformed)?;
                index
                    .scan::<H>(bytes, prefix, after)
                    .next()
                    .transpose()?
                    .map(|row| (row.name.as_bytes().to_vec(), row.id, row.peel))
            }
        };
        if let Some(stamp) = &self.stamp {
            let now = self.regular()?.metadata().map_err(|e| Error::io("stat packed references", &self.path, e))?;
            // Replacement can unlink the pinned inode; its contents remain usable.
            if stamp.len() != now.len() || stamp.modified().ok() != now.modified().ok() {
                return Err(Error::invalid("packed references changed during read"));
            }
        }
        Ok(result)
    }

    pub(crate) fn read_all<H: HashKind>(&mut self) -> Result<&[u8]> {
        self.legacy::<H>()?;
        self.image.as_ref().map(|(bytes, _)| bytes.as_slice()).ok_or_else(malformed)
    }

    pub(crate) fn lookup<H: HashKind>(&mut self, name: RefName<'_>) -> Result<Option<(Id<H>, Peel<H>)>> {
        Ok(self
            .first(name.as_bytes(), None)?
            .and_then(|(key, id, peel)| (key == name.as_bytes()).then_some((id, peel))))
    }
}
