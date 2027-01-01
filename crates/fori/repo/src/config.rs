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
#[derive(Clone, Debug)]
pub struct Source {
    pub scope: Scope,
    pub file: Option<PathBuf>,
}
#[derive(Clone, Debug)]
struct Entry {
    source: usize,
    line: usize,
    key: Range<usize>,
    collision: usize,
    // A ring lets the last-value lookup also yield all values in file order.
    next: usize,
    value: Option<Range<usize>>,
}
type KeyFilter<'a> = &'a dyn Fn(&[u8]) -> bool;

/// A read-only query still needs repository layout, trust and include
/// dependencies. Validate every line even when its value is not retained.
#[derive(Clone, Copy, Default)]
pub(crate) struct Selection<'a>(pub Option<KeyFilter<'a>>);
impl Selection<'_> {
    fn wants(self, key: &[u8]) -> bool {
        let Some(keep) = self.0 else { return true };
        matches!(
            key,
            b"core.repositoryformatversion"
                | b"core.bare"
                | b"core.worktree"
                | b"core.precomposeunicode"
                | b"include.path"
        ) || key.starts_with(b"extensions.")
            || key.starts_with(b"safe.")
            || key.starts_with(b"includeif.")
            || (key.starts_with(b"remote.") && key.ends_with(b".url"))
            || keep(key)
    }
}

// A miss can skip both normalization and the full lookup. Fold only the
// outer bytes: subsection case still matters in the exact comparison.
fn key_bit(key: &[u8]) -> u64 {
    let first = key.first().copied().unwrap_or_default().to_ascii_lowercase();
    let last = key.last().copied().unwrap_or_default().to_ascii_lowercase();
    1u64.rotate_left(key.len() as u32 ^ (u32::from(first) << 2) ^ u32::from(last))
}

const SMALL: usize = 8;

#[derive(Clone, Default, Debug)]
pub struct Config {
    /// Invocation overrides, separate from repository configuration keys.
    pub pathspec_defaults: crate::PathspecDefaults,
    sources: Vec<Source>,
    data: Vec<u8>,
    entries: Vec<Entry>,
    key_bits: u64,
    last: HashMap<u64, usize>,
    pub(crate) includes: bool,
    pub(crate) extensions: bool,
}
impl Config {
    pub fn pathspec(&self, prefix: &[u8], args: &[std::ffi::OsString]) -> fori_core::Result<crate::Pathspec> {
        crate::Pathspec::parse_with(prefix, args, self.pathspec_defaults)
    }
    /// Filesystem comparisons have no worktree root or attribute source.
    pub fn pathspec_no_repository(&self, args: &[std::ffi::OsString]) -> Result<crate::Pathspec> {
        crate::Pathspec::parse_args(None, args, self.pathspec_defaults)
    }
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
        self.parse_selected(source, bytes, Selection::default())
    }
    pub(crate) fn parse_selected(&mut self, source: Source, bytes: &[u8], select: Selection<'_>) -> Result<()> {
        let id = self.source(source);
        super::parse::located(bytes, |line, k, v| {
            if select.wants(k) {
                // Bound the initial reservation and skip it for filtered files.
                if self.entries.is_empty() {
                    self.data.reserve(bytes.len().min(256));
                    if bytes.len() >= 128 {
                        self.entries.reserve(SMALL);
                    }
                }
                self.push_at(id, line, k, v);
            }
            Ok(())
        })
        .map_err(|error| match &self.sources[id].file {
            Some(path) => Error::invalid(format!("{error} in file {}", path.display())),
            None => error,
        })
    }
    /// Physical line of the last value for a normalized key. Overrides have no file line.
    pub fn line(&self, key: &[u8]) -> Option<usize> {
        let index = self.last_index(key)?;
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
        self.includes |= key == b"include.path" || key.starts_with(b"includeif.");
        self.extensions |= key.starts_with(b"extensions.");
        // The usual single core section fits in a few cache lines. Avoid
        // building a hash table for it; promote once, keeping value rings.
        if i == SMALL {
            self.last.reserve(SMALL * 2);
            for (pos, entry) in self.entries.iter_mut().enumerate() {
                let hash = self.last.hasher().hash_one(&self.data[entry.key.clone()]);
                entry.collision = self.last.insert(hash, pos).unwrap_or(usize::MAX);
            }
        }
        let bit = key_bit(key);
        let (head, previous) = if i < SMALL {
            (usize::MAX, if self.key_bits & bit == 0 { None } else { self.last_index(key) })
        } else {
            let hash = self.last.hasher().hash_one(key);
            let head = self.last.insert(hash, i).unwrap_or(usize::MAX);
            (head, self.find(head, key))
        };
        self.key_bits |= bit;
        let (key, collision, next) = if let Some(j) = previous {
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
    /// Keep valueless entries: some callers use the last declaration, others the last value.
    pub fn branch_values<'a>(
        &'a self,
        name: &[u8],
        suffix: &[u8],
    ) -> impl DoubleEndedIterator<Item = Option<&'a [u8]>> {
        self.entries().filter_map(move |(_, key, value)| {
            (key.strip_prefix(b"branch.")?.strip_suffix(suffix)? == name).then_some(value)
        })
    }

    pub fn remote_fields<'a>(&'a self, suffix: &[u8]) -> impl Iterator<Item = (&'a [u8], Option<&'a [u8]>)> {
        self.entries()
            .filter_map(move |(_, key, value)| Some((key.strip_prefix(b"remote.")?.strip_suffix(suffix)?, value)))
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
    fn last_index(&self, key: &[u8]) -> Option<usize> {
        if self.last.is_empty() {
            return self.entries.iter().rposition(|e| &self.data[e.key.clone()] == key);
        }
        let hash = self.last.hasher().hash_one(key);
        self.find(*self.last.get(&hash)?, key)
    }
    fn lookup(&self, key: &str) -> Option<usize> {
        if self.key_bits & key_bit(key.as_bytes()) == 0 {
            return None;
        }
        self.last_index(&canonical(key.as_bytes()))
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
        Ok(self.optional_integer(key)?.unwrap_or(default))
    }
    pub(crate) fn optional_integer(&self, key: &str) -> Result<Option<i64>> {
        self.raw(key).map(|v| integer(v.ok_or_else(number_error)?)).transpose()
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
fn selective_parse_validates_skipped_values_and_retains_dependencies() -> Result<()> {
    let source = || Source { scope: Scope::Local, file: None };
    let mut c = Config::default();
    let selection = Selection(Some(&|k| k == b"x.keep"));
    c.parse_selected(source(), b"[x]\ndrop=1\nkeep=a\nkeep=b\n[remote \"r\"]url=x\n[include]path=file\n[safe]directory=*\n[extensions]objectformat=sha256\n", selection)?;
    assert_eq!(c.entries().count(), 6);
    assert_eq!(c.line(b"x.keep"), Some(4));
    assert_eq!(c.get("x.drop"), None);
    assert!(c.parse_selected(source(), b"[x]\ndrop=\\q\n", selection).is_err());
    Ok(())
}

#[test]
fn negative_filter_matches_linear_lookup_across_appends() -> Result<()> {
    let mut config = Config::default();
    let mut queries = vec![String::new(), "X".into(), "DEMO.Sub.Field".into(), "demo.sub.field".into()];
    // Same length and same outer bytes; these deliberately share a bit.
    for n in 0..32 {
        queries.push(format!("Demo.Sub.Key{n:02}z"));
        queries.push(format!("DEMO.sub.KEY{n:02}Z"));
    }
    for count in [0, 1, 7, 8, 9, 16, 32] {
        let mut next = Config::default();
        let source = next.source(Source { scope: Scope::Command, file: None });
        for n in config.entries.len()..count {
            let key = format!("demo.Sub.key{n:02}z");
            next.push(source, key.as_bytes(), Some(&[n as u8]));
        }
        config.append(next);
        for query in &queries {
            let normalized = canonical(query.as_bytes());
            let expected = config.entries().rev().find(|(_, k, _)| *k == normalized.as_ref()).map(|(_, _, v)| v);
            assert_eq!(config.raw(query), expected, "{query} at {count}");
        }
    }
    assert_eq!(config.key_bits.count_ones(), 1);
    let mut more = Config::default();
    more.parse(Source { scope: Scope::Worktree, file: None }, b"[Demo \"Sub\"]\nkey00Z\nfield=\nkey00z=last\n")?;
    config.append(more);
    assert_eq!(config.raw("Demo.Sub.FIELD"), Some(Some(b"".as_slice())));
    assert_eq!(config.raw("Demo.sub.FIELD"), None);
    assert_eq!(config.line(b"demo.Sub.key00z"), Some(4));
    assert!(config.all("DEMO.Sub.KEY00Z").eq([Some([0].as_slice()), None, Some(b"last")]));
    Ok(())
}

#[test]
fn filter_saturation_never_replaces_an_exact_match() {
    let mut config = Config::default();
    let source = config.source(Source { scope: Scope::Local, file: None });
    for len in 1..=64 {
        let key = "a".repeat(len);
        config.push(source, key.as_bytes(), Some(key.as_bytes()));
    }
    assert_eq!(config.key_bits, u64::MAX);
    for len in 1..=130 {
        let key = "a".repeat(len);
        assert_eq!(config.get(&key.to_ascii_uppercase()), (len <= 64).then_some(key.as_bytes()));
        assert_eq!(config.get(&"b".repeat(len)), None);
    }
}

#[test]
fn selected_parse_reserves_only_for_retained_entries() -> Result<()> {
    let source = || Source { scope: Scope::Local, file: None };
    let mut c = Config::default();
    let input = b"[demo]\nignored=value\n".repeat(128);
    c.parse_selected(source(), &input, Selection(Some(&|_| false)))?;
    assert_eq!((c.entries.capacity(), c.data.capacity(), c.key_bits), (0, 0, 0));
    let mut mixed = input;
    mixed.extend_from_slice(b"[Core]\nBare=false\n");
    c.parse_selected(source(), &mixed, Selection(Some(&|_| false)))?;
    assert_eq!(c.entries.len(), 1);
    assert!(c.data.capacity() < mixed.len());
    assert!(!c.boolean("CORE.BARE", true)?);
    Ok(())
}

#[test]
fn small_config_promotes_without_losing_order_or_lines() -> Result<()> {
    let mut c = Config::default();
    let source = || Source { scope: Scope::Local, file: None };
    c.parse(source(), b"[A \"Sub\"]\nx=one\nx\nx=two\n")?;
    assert!(c.last.is_empty());
    for _ in 0..2 {
        assert_eq!(c.get("A.Sub.X"), Some(b"two".as_slice()));
        assert_eq!(c.get("a.sub.x"), None);
        assert_eq!(c.line(b"a.Sub.x"), Some(4));
        assert_eq!(c.all("a.Sub.x").collect::<Vec<_>>(), [Some(b"one".as_slice()), None, Some(b"two")]);
        c.parse(source(), b"[b]\na\nb\nc\nd\ne\nf\n")?;
    }
    assert!(!c.last.is_empty());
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
    if !key.iter().any(u8::is_ascii_uppercase) {
        return Cow::Borrowed(key);
    }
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
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConfigNumberError {
    InvalidUnit,
    OutOfRange,
}

impl ConfigNumberError {
    pub fn reason(self) -> &'static str {
        match self {
            Self::InvalidUnit => "invalid unit",
            Self::OutOfRange => "out of range",
        }
    }
}

pub fn checked_integer(v: &[u8]) -> std::result::Result<i64, ConfigNumberError> {
    let n = scaled_integer(v, true)?;
    i64::try_from(n).map_err(|_| ConfigNumberError::OutOfRange)
}

pub fn integer(v: &[u8]) -> Result<i64> {
    checked_integer(v).map_err(|_| number_error())
}

pub fn unsigned(v: &[u8]) -> Result<u64> {
    // Reject the sign even when the magnitude is zero.
    if v.contains(&b'-') {
        return Err(number_error());
    }
    u64::try_from(scaled_integer(v, false).map_err(|_| number_error())?).map_err(|_| number_error())
}

fn scaled_integer(v: &[u8], signed: bool) -> std::result::Result<i128, ConfigNumberError> {
    use ConfigNumberError::{InvalidUnit, OutOfRange};
    let start = v.iter().position(|b| !matches!(b, b' ' | b'\t'..=b'\r')).ok_or(InvalidUnit)?;
    let (neg, digits) = match &v[start..] {
        [sign @ (b'+' | b'-'), rest @ ..] => (*sign == b'-', rest),
        rest => (false, rest),
    };
    let (digits, radix) = match digits {
        [b'0', b'x' | b'X', rest @ ..] => (rest, 16),
        [b'0', ..] => (digits, 8),
        _ => (digits, 10),
    };
    // Git checks strtoimax overflow before examining the suffix, then checks the scaled result.
    let mut n = 0i128;
    let mut end = 0;
    for &b in digits {
        let Some(d) = char::from(b).to_digit(radix) else { break };
        n = n * i128::from(radix) + i128::from(d);
        if n > i128::from(u64::MAX) {
            return Err(OutOfRange);
        }
        end += 1;
    }
    if end == 0 {
        return Err(InvalidUnit);
    }
    if neg {
        n = -n;
    }
    if signed && i64::try_from(n).is_err() {
        return Err(OutOfRange);
    }
    let scale = match &digits[end..] {
        [] => 1,
        [b'k' | b'K'] => 1024,
        [b'm' | b'M'] => 1 << 20,
        [b'g' | b'G'] => 1 << 30,
        _ => return Err(InvalidUnit),
    };
    Ok(n * scale)
}

#[test]
fn signed_number_diagnostics() {
    use ConfigNumberError::{InvalidUnit, OutOfRange};
    for input in ["", " ", "K", "-", "++1", "0x", "0x+1", "08", "1KiB", "2147483648x", "1 "] {
        assert_eq!(checked_integer(input.as_bytes()), Err(InvalidUnit), "{input}");
    }
    for input in ["9223372036854775808x", "-9223372036854775809", "8589934592g", "0x8000000000000000"] {
        assert_eq!(checked_integer(input.as_bytes()), Err(OutOfRange), "{input}");
    }
    assert_eq!(checked_integer(&[b'9'; 1024]), Err(OutOfRange));
    assert_eq!(checked_integer(b"\x0b-0X8000000000000000"), Ok(i64::MIN));
    assert_eq!(checked_integer(b" +017k"), Ok(15 << 10));
}

#[test]
fn scaled_integer_limits() -> Result<()> {
    assert_eq!(integer(b"-8589934592G")?, i64::MIN);
    assert_eq!(integer(b"0x7fffffffffffffff")?, i64::MAX);
    assert_eq!(integer(b"-0")?, 0);
    assert!(integer(b"-9223372036854775809").is_err());
    assert!(integer(b"8589934592g").is_err());
    assert_eq!(unsigned(b"8589934592g")?, 1 << 63);
    assert_eq!(unsigned(b"  +017K")?, 15 << 10);
    assert_eq!(unsigned(b"0xffffffffffffffff")?, u64::MAX);
    assert_eq!(unsigned(b"18446744073709551615")?, u64::MAX);
    for bad in
        ["-0", " -1M", "08", "++1", "", "18446744073709551616", "17179869184G", "0x1000000000000000000000000000000G"]
    {
        assert!(unsigned(bad.as_bytes()).is_err(), "{bad}");
    }
    Ok(())
}
