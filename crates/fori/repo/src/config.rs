use fori_core::{Error, Result};
use std::{borrow::Cow, collections::HashMap, hash::BuildHasher, ops::Range, path::PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    System,
    Global,
    Local,
    Worktree,
    Command,
}
#[derive(Debug)]
pub struct Source {
    pub scope: Scope,
    pub file: Option<PathBuf>,
}
#[derive(Debug)]
struct Entry {
    source: usize,
    key: Range<usize>,
    collision: Option<usize>,
    value: Option<Range<usize>>,
}
#[derive(Default, Debug)]
pub struct Config {
    sources: Vec<Source>,
    data: Vec<u8>,
    entries: Vec<Entry>,
    last: HashMap<u64, usize>,
}
impl Config {
    pub(crate) fn append(&mut self, other: Self) {
        if self.entries.is_empty() {
            *self = other;
            return;
        }
        let base = self.sources.len();
        self.sources.extend(other.sources);
        for e in other.entries {
            self.push(base + e.source, &other.data[e.key], e.value.map(|r| &other.data[r]))
        }
    }
    pub(crate) fn indexed(&self) -> impl Iterator<Item = (usize, &Source, &[u8], Option<&[u8]>)> {
        self.entries.iter().map(|e| (e.source, &self.sources[e.source], &self.data[e.key.clone()], self.value(e)))
    }
    pub fn source(&mut self, source: Source) -> usize {
        let id = self.sources.len();
        self.sources.push(source);
        id
    }
    pub fn parse(&mut self, source: Source, bytes: &[u8]) -> Result<()> {
        let id = self.source(source);
        super::parse(bytes, |k, v| {
            self.push(id, k, v);
            Ok(())
        })
    }
    fn store(&mut self, b: &[u8]) -> Range<usize> {
        let start = self.data.len();
        self.data.extend_from_slice(b);
        start..self.data.len()
    }
    pub(crate) fn push(&mut self, source: usize, key: &[u8], value: Option<&[u8]>) {
        let i = self.entries.len();
        let hash = self.last.hasher().hash_one(key);
        let previous = self.last.insert(hash, i);
        let (key, collision) = if let Some(old) = previous.map(|j| &self.entries[j])
            && &self.data[old.key.clone()] == key
        {
            (old.key.clone(), old.collision)
        } else {
            (self.store(key), previous)
        };
        let value = value.map(|v| self.store(v));
        self.entries.push(Entry { source, key, collision, value });
    }
    fn value(&self, e: &Entry) -> Option<&[u8]> {
        e.value.clone().map(|r| &self.data[r])
    }
    pub fn entries(&self) -> impl DoubleEndedIterator<Item = (&Source, &[u8], Option<&[u8]>)> {
        self.entries.iter().map(|e| (&self.sources[e.source], &self.data[e.key.clone()], self.value(e)))
    }
    pub fn all<'a>(&'a self, key: &'a str) -> impl Iterator<Item = Option<&'a [u8]>> {
        let key = canonical(key.as_bytes());
        self.entries().filter_map(move |(_, k, v)| (key.as_ref() == k).then_some(v))
    }
    pub fn raw(&self, key: &str) -> Option<Option<&[u8]>> {
        let key = canonical(key.as_bytes());
        let hash = self.last.hasher().hash_one(key.as_ref());
        let mut pos = *self.last.get(&hash)?;
        loop {
            let e = &self.entries[pos];
            if &self.data[e.key.clone()] == key.as_ref() {
                return Some(self.value(e));
            }
            pos = e.collision?;
        }
    }
    pub fn get(&self, key: &str) -> Option<&[u8]> {
        self.raw(key).flatten()
    }
    pub fn boolean(&self, key: &str, default: bool) -> Result<bool> {
        match self.raw(key) {
            None => Ok(default),
            Some(v) => boolean(v),
        }
    }
    pub fn integer(&self, key: &str, default: i64) -> Result<i64> {
        match self.raw(key) {
            None => Ok(default),
            Some(Some(v)) => integer(v),
            _ => Err(number_error()),
        }
    }
}
fn canonical(key: &[u8]) -> Cow<'_, [u8]> {
    let first = memchr::memchr(b'.', key).unwrap_or(key.len());
    let last = memchr::memrchr(b'.', key).unwrap_or(first);
    let mut normalized = Cow::Borrowed(key);
    for (i, &c) in key.iter().enumerate() {
        if (i < first || i > last) && c.is_ascii_uppercase() {
            normalized.to_mut()[i] = c.to_ascii_lowercase()
        }
    }
    normalized
}
pub(crate) fn boolean(value: Option<&[u8]>) -> Result<bool> {
    let Some(v) = value else { return Ok(true) };
    for (word, b) in [
        (b"yes".as_slice(), true),
        (b"on", true),
        (b"true", true),
        (b"", false),
        (b"no", false),
        (b"off", false),
        (b"false", false),
    ] {
        if v.eq_ignore_ascii_case(word) {
            return Ok(b);
        }
    }
    i32::try_from(integer(v)?).map(|i| i != 0).map_err(|_| number_error())
}
fn number_error() -> Error {
    Error::invalid("invalid config number")
}
pub(crate) fn integer(v: &[u8]) -> Result<i64> {
    let (digits, scale) = match v.split_last() {
        Some((b'k' | b'K', r)) => (r, 1024),
        Some((b'm' | b'M', r)) => (r, 1 << 20),
        Some((b'g' | b'G', r)) => (r, 1 << 30),
        _ => (v, 1),
    };
    let text = std::str::from_utf8(digits).map_err(|_| number_error())?.trim_ascii_start();
    let neg = text.starts_with('-');
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    let (num, radix) = if let Some(hex) = unsigned.strip_prefix("0x").or_else(|| unsigned.strip_prefix("0X")) {
        (hex, 16)
    } else if unsigned.starts_with('0') {
        (unsigned, 8)
    } else {
        (unsigned, 10)
    };
    if num.starts_with(['+', '-']) {
        return Err(number_error());
    }
    let n = i128::from_str_radix(num, radix).map_err(|_| number_error())?;
    n.checked_mul(if neg { -scale } else { scale }).and_then(|x| i64::try_from(x).ok()).ok_or_else(number_error)
}
