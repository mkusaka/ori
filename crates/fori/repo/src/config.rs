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
    line: usize,
    key: Range<usize>,
    collision: usize,
    // A ring lets the last-value lookup also yield all values in file order.
    next: usize,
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
            self.push_at(base + e.source, e.line, &other.data[e.key], e.value.map(|r| &other.data[r]))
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
        super::parse::located(bytes, |line, k, v| {
            self.push_at(id, line, k, v);
            Ok(())
        })
        .map_err(|error| match &self.sources[id].file {
            Some(path) => Error::invalid(format!("{error} in file {}", path.display())),
            None => error,
        })
    }
    /// Physical line of the last value for a normalized key. Overrides have no file line.
    pub fn line(&self, key: &[u8]) -> Option<usize> {
        let hash = self.last.hasher().hash_one(key);
        let index = self.find(*self.last.get(&hash)?, key)?;
        self.entry_line(index)
    }
    pub fn entry_line(&self, index: usize) -> Option<usize> {
        let line = self.entries.get(index)?.line;
        (line != 0).then_some(line)
    }
    fn store(&mut self, b: &[u8]) -> Range<usize> {
        let start = self.data.len();
        self.data.extend_from_slice(b);
        start..self.data.len()
    }
    pub(crate) fn push(&mut self, source: usize, key: &[u8], value: Option<&[u8]>) {
        self.push_at(source, 0, key, value);
    }
    pub(crate) fn push_at(&mut self, source: usize, line: usize, key: &[u8], value: Option<&[u8]>) {
        let i = self.entries.len();
        let hash = self.last.hasher().hash_one(key);
        let head = self.last.insert(hash, i).unwrap_or(usize::MAX);
        let (key, collision, next) = if let Some(j) = self.find(head, key) {
            let old = &mut self.entries[j];
            let next = std::mem::replace(&mut old.next, i);
            (old.key.clone(), if j == head { old.collision } else { head }, next)
        } else {
            (self.store(key), head, i)
        };
        let value = value.map(|v| self.store(v));
        self.entries.push(Entry { source, line, key, collision, next, value });
    }
    fn value(&self, e: &Entry) -> Option<&[u8]> {
        e.value.clone().map(|r| &self.data[r])
    }
    pub fn entries(&self) -> impl DoubleEndedIterator<Item = (&Source, &[u8], Option<&[u8]>)> {
        self.entries.iter().map(|e| (&self.sources[e.source], &self.data[e.key.clone()], self.value(e)))
    }
    fn find(&self, mut pos: usize, key: &[u8]) -> Option<usize> {
        while let Some(e) = self.entries.get(pos) {
            if &self.data[e.key.clone()] == key {
                return Some(pos);
            }
            pos = e.collision;
        }
        None
    }
    fn lookup(&self, key: &str) -> Option<usize> {
        let key = canonical(key.as_bytes());
        let hash = self.last.hasher().hash_one(key.as_ref());
        self.find(*self.last.get(&hash)?, &key)
    }
    pub fn all<'a>(&'a self, key: &str) -> impl Iterator<Item = Option<&'a [u8]>> + use<'a> {
        let last = self.lookup(key);
        let mut next = last.map(|i| self.entries[i].next);
        std::iter::from_fn(move || {
            let i = next?;
            let entry = &self.entries[i];
            next = (Some(i) != last).then_some(entry.next);
            Some(self.value(entry))
        })
    }
    pub fn raw(&self, key: &str) -> Option<Option<&[u8]>> {
        Some(self.value(&self.entries[self.lookup(key)?]))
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
#[test]
fn physical_lines_survive_merge_and_syntax_errors() -> Result<()> {
    let source = || Source { scope: Scope::Local, file: Some("cfg".into()) };
    let mut config = Config::default();
    config.parse(source(), b"[x]a=old\n")?;
    let mut next = Config::default();
    next.parse(source(), b"# note\r\n[x]\r\nb=plain\na=one\\\ntwo\nflag\n")?;
    config.append(next);
    assert_eq!(config.line(b"x.a"), Some(4));
    assert_eq!(config.line(b"x.flag"), Some(6));
    assert_eq!(config.entry_line(0), Some(1));
    for data in [b"# note\n[x\n".as_slice(), b"[x]\na = \"bad\n", b"[x]\na garbage\n"] {
        assert_eq!(Config::default().parse(source(), data).unwrap_err().to_string(), "bad config line 2 in file cfg");
    }
    Ok(())
}

#[test]
fn unqueried_entries_share_key_and_value_storage() {
    let mut config = Config::default();
    let input = b"[demo]\nunused=unchanged\n".repeat(4096);
    config.parse(Source { scope: Scope::Local, file: None }, &input).unwrap();
    assert_eq!(config.last.len(), 1);
    assert_eq!(config.entries.len(), 4096);
    assert_eq!(config.data.len(), b"demo.unused".len() + 4096 * b"unchanged".len());
    let arena = config.data.as_ptr_range();
    for (_, key, value) in config.entries() {
        assert_eq!(key.as_ptr(), config.data.as_ptr());
        assert!(arena.contains(&value.unwrap().as_ptr()));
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
pub fn boolean(value: Option<&[u8]>) -> Result<bool> {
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
pub fn integer(v: &[u8]) -> Result<i64> {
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
