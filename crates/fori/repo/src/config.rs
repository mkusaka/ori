use fori_core::{Error, Result};
use std::{collections::HashMap, ops::Range, path::PathBuf};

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
    value: Option<Range<usize>>,
}
#[derive(Default, Debug)]
pub struct Config {
    sources: Vec<Source>,
    data: Vec<u8>,
    entries: Vec<Entry>,
    last: HashMap<Box<[u8]>, usize>,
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
        let key = if let Some(old) = self.last.get_mut(key) {
            let prev = std::mem::replace(old, i);
            self.entries[prev].key.clone()
        } else {
            self.last.insert(key.into(), i);
            self.store(key)
        };
        let value = value.map(|v| self.store(v));
        self.entries.push(Entry { source, key, value });
    }
    fn value(&self, e: &Entry) -> Option<&[u8]> {
        e.value.clone().map(|r| &self.data[r])
    }
    pub fn entries(&self) -> impl DoubleEndedIterator<Item = (&Source, &[u8], Option<&[u8]>)> {
        self.entries.iter().map(|e| (&self.sources[e.source], &self.data[e.key.clone()], self.value(e)))
    }
    pub fn all<'a>(&'a self, key: &'a str) -> impl Iterator<Item = Option<&'a [u8]>> {
        self.entries().filter_map(move |(_, k, v)| (key.as_bytes() == k).then_some(v))
    }
    pub fn raw(&self, key: &str) -> Option<Option<&[u8]>> {
        self.last.get(key.as_bytes()).map(|i| self.value(&self.entries[*i]))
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
    integer(v).map(|i| i != 0)
}
fn number_error() -> Error {
    Error::invalid("invalid config number")
}
fn integer(v: &[u8]) -> Result<i64> {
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
    let n = i128::from_str_radix(num, radix).map_err(|_| number_error())?;
    n.checked_mul(if neg { -scale } else { scale }).and_then(|x| i64::try_from(x).ok()).ok_or_else(number_error)
}
