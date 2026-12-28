use crate::{Files, RefName};
use fori_core::{Error, HashKind, Id, Result};
use std::{fs, marker::PhantomData};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LogEntry<'a, H: HashKind> {
    pub old: Id<H>,
    pub new: Id<H>,
    pub committer: &'a [u8],
    pub timestamp: u64,
    pub timezone: &'a [u8],
    pub message: &'a [u8],
}

pub(crate) fn parse<H: HashKind>(line: &[u8]) -> Option<LogEntry<'_, H>> {
    let mut fields = line.splitn(3, |b| *b == b' ');
    let old = Id::from_hex(fields.next()?)?;
    let new = Id::from_hex(fields.next()?)?;
    let mut rest = fields.next()?.splitn(2, |b| *b == b'\t');
    let mut identity = rest.next()?.rsplitn(3, |b| *b == b' ');
    let timezone = identity.next()?;
    if !matches!(timezone, [b'+' | b'-', digits @ ..] if digits.len() == 4 && digits.iter().all(u8::is_ascii_digit)) {
        return None;
    }
    let timestamp = std::str::from_utf8(identity.next()?).ok()?.parse().ok()?;
    let committer = identity.next()?;
    if !committer.ends_with(b">") {
        return None;
    }
    Some(LogEntry { old, new, committer, timestamp, timezone, message: rest.next().unwrap_or_default() })
}

pub struct Reflog<H: HashKind>(Vec<u8>, PhantomData<H>);

impl<H: HashKind> Reflog<H> {
    pub fn from_bytes(data: Vec<u8>) -> Self {
        Self(data, PhantomData)
    }

    pub fn entries(&self) -> impl DoubleEndedIterator<Item = LogEntry<'_, H>> {
        // A concurrent append may leave a partial final line.
        let complete = memchr::memrchr(b'\n', &self.0).and_then(|i| self.0.get(..i)).unwrap_or_default();
        complete.split(|b| *b == b'\n').filter_map(parse)
    }

    pub fn at_index(&self, n: usize) -> Option<Id<H>> {
        let mut previous = None;
        for (index, entry) in self.entries().rev().enumerate() {
            if index == n {
                return Some(entry.new);
            }
            previous = (index.checked_add(1) == Some(n) && !entry.old.is_null()).then_some(entry.old);
        }
        previous
    }

    pub fn at_time(&self, seconds: u64) -> Option<Id<H>> {
        let mut oldest = None;
        for entry in self.entries().rev() {
            if entry.timestamp <= seconds {
                return Some(entry.new);
            }
            oldest = Some(if entry.old.is_null() { entry.new } else { entry.old });
        }
        oldest
    }
}

impl<H: HashKind> Files<H> {
    pub fn reflog(&self, name: RefName<'_>) -> Result<Reflog<H>> {
        let path = self.path(name, true)?;
        fs::read(&path).map(Reflog::from_bytes).map_err(|e| Error::io("read reflog", path, e))
    }
}
