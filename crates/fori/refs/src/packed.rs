use crate::RefName;
use fori_core::{Error, HashKind, Id, Result};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Peel<H: HashKind> {
    Unknown,
    NotTag,
    Peeled(Id<H>),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PackedRef<'a, H: HashKind> {
    pub name: RefName<'a>,
    pub id: Id<H>,
    pub peel: Peel<H>,
}

pub struct PackedRefs<'a, H: HashKind>(Vec<PackedRef<'a, H>>);

#[cfg(test)]
mod tests;

#[cfg(test)]
thread_local! {
    pub(crate) static DECODED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn line(input: &[u8]) -> Result<(&[u8], &[u8])> {
    let end = memchr::memchr(b'\n', input).ok_or_else(malformed)?;
    let (value, rest) = input.split_at(end);
    Ok((value, rest.strip_prefix(b"\n").ok_or_else(malformed)?))
}

fn malformed() -> Error {
    Error::corrupt("malformed packed-refs")
}

#[derive(Default)]
struct Traits {
    tags: bool,
    all: bool,
    sorted: bool,
}

impl Traits {
    fn read(input: &[u8]) -> Result<(Self, &[u8])> {
        let mut flags = Self::default();
        if !input.starts_with(b"#") {
            return Ok((flags, input));
        }
        let (header, rest) = line(input)?;
        let traits = header.strip_prefix(b"# pack-refs with:").ok_or_else(malformed)?;
        for word in traits.split(u8::is_ascii_whitespace) {
            match word {
                b"peeled" => flags.tags = true,
                b"fully-peeled" => flags.all = true,
                b"sorted" => flags.sorted = true,
                _ => (),
            }
        }
        Ok((flags, rest))
    }

    fn record<'a, H: HashKind>(
        &self,
        input: &'a [u8],
        unexpected: impl Fn() -> Error,
    ) -> Result<(PackedRef<'a, H>, &'a [u8])> {
        #[cfg(test)]
        DECODED.set(DECODED.get() + 1);
        // Hex validation rejects embedded newlines. Search only the variable name on success.
        let width = H::LEN.checked_mul(2).ok_or_else(malformed)?;
        let (hex, rest) = input.split_at_checked(width).ok_or_else(&unexpected)?;
        let id = Id::from_hex(hex).ok_or_else(&unexpected)?;
        let (name, mut rest) = line(rest.strip_prefix(b" ").ok_or_else(&unexpected)?)?;
        let name = RefName::new(name).map_err(|_| unexpected())?;
        let peel = if let Some(value) = rest.strip_prefix(b"^") {
            let (hex, tail) = value.split_at_checked(width).ok_or_else(malformed)?;
            rest = tail.strip_prefix(b"\n").ok_or_else(malformed)?;
            Peel::Peeled(Id::from_hex(hex).ok_or_else(malformed)?)
        } else if self.all || (self.tags && name.as_bytes().starts_with(b"refs/tags/")) {
            Peel::NotTag
        } else {
            Peel::Unknown
        };
        Ok((PackedRef { name, id, peel }, rest))
    }
}

/// One name offset per validated row, in reference order even for unsorted files.
/// Offsets belong to one immutable packed image and must be discarded with it.
pub(crate) struct PointIndex {
    names: Vec<usize>,
    has_literals: bool,
    traits: Traits,
}

impl PointIndex {
    pub(crate) fn build<H: HashKind>(input: &[u8], common: &std::path::Path) -> Result<Self> {
        Self::select::<H>(input, common, |_| true)
    }

    pub(crate) fn select<H: HashKind>(
        input: &[u8],
        common: &std::path::Path,
        keep: impl Fn(&[u8]) -> bool,
    ) -> Result<Self> {
        let mut names = Vec::new();
        let mut has_literals = false;
        PackedRefs::<H>::select(input, Some(common), |key| {
            // select visits validated names borrowed directly from this image in key order.
            let key = key.as_bytes();
            if keep(key) {
                has_literals |= !key.starts_with(b"refs/");
                names.push(key.as_ptr().addr() - input.as_ptr().addr());
            }
            false
        })?;
        Ok(Self { names, has_literals, traits: Traits::read(input)?.0 })
    }

    pub(crate) fn lookup<'a, H: HashKind>(
        &self,
        input: &'a [u8],
        name: RefName<'_>,
    ) -> Result<Option<PackedRef<'a, H>>> {
        // A :short listing probes one literal per row. Most packs have no literal names.
        if !self.has_literals && !name.as_bytes().starts_with(b"refs/") {
            return Ok(None);
        }
        let found = self.names.binary_search_by(|&offset| Self::name(input, offset).cmp(name.as_bytes()));
        let Ok(slot) = found else { return Ok(None) };
        self.record(input, self.names[slot]).map(Some)
    }

    fn name(input: &[u8], offset: usize) -> &[u8] {
        let tail = &input[offset..];
        &tail[..memchr::memchr(b'\n', tail).unwrap_or(tail.len())]
    }

    fn record<'a, H: HashKind>(&self, input: &'a [u8], offset: usize) -> Result<PackedRef<'a, H>> {
        let start = offset.checked_sub(2 * H::LEN + 1).ok_or_else(malformed)?;
        Ok(self.traits.record(&input[start..], malformed)?.0)
    }

    /// Seek by validated names rather than physical offsets: an unsorted file
    /// can have its next logical row earlier in the byte image.
    pub(crate) fn scan<'a, H: HashKind>(
        &'a self,
        input: &'a [u8],
        prefix: &'a [u8],
        after: Option<&[u8]>,
    ) -> impl Iterator<Item = Result<PackedRef<'a, H>>> + 'a {
        let start = self.names.partition_point(|&offset| {
            let key = Self::name(input, offset);
            key < prefix || after.is_some_and(|last| key <= last)
        });
        self.names[start..]
            .iter()
            .copied()
            .take_while(move |&offset| Self::name(input, offset).starts_with(prefix))
            .map(move |offset| self.record(input, offset))
    }
}

impl<'a, H: HashKind> PackedRefs<'a, H> {
    pub fn parse(input: &'a [u8]) -> Result<Self> {
        Self::parse_in(input, None)
    }

    pub(crate) fn parse_in(input: &'a [u8], common: Option<&std::path::Path>) -> Result<Self> {
        Self::select(input, common, |_| true)
    }

    /// Point queries on sorted images retain only the requested row. Still
    /// validate every record, ordering and peel before returning the answer.
    pub(crate) fn lookup(
        input: &'a [u8],
        common: &std::path::Path,
        name: RefName<'_>,
    ) -> Result<Option<PackedRef<'a, H>>> {
        Ok(Self::select(input, Some(common), |key| key == name)?.get(name))
    }

    pub(crate) fn select(
        input: &'a [u8],
        common: Option<&std::path::Path>,
        mut wanted: impl FnMut(RefName<'_>) -> bool,
    ) -> Result<Self> {
        let bad_line = |reason: &str, line: &[u8]| {
            let Some(common) = common else { return malformed() };
            let path = common.join("packed-refs");
            let display = std::env::current_dir().ok().and_then(|cwd| path.strip_prefix(cwd).ok()).unwrap_or(&path);
            Error::invalid(format!("{reason} line in {}: {}", display.display(), String::from_utf8_lossy(line)))
        };
        if input.is_empty() {
            return Ok(Self(Vec::new()));
        }
        if !input.ends_with(b"\n") {
            return Err(bad_line("unterminated", input.rsplit(|b| *b == b'\n').next().unwrap_or_default()));
        }
        let (traits, mut remaining) = Traits::read(input)?;
        let mut records = Vec::new();
        let mut previous = None;
        while !remaining.is_empty() {
            let (record, rest) = traits.record(remaining, || {
                bad_line("unexpected", remaining.split(|&b| b == b'\n').next().unwrap_or_default())
            })?;
            remaining = rest;
            let name = record.name;
            if traits.sorted {
                if previous.replace(name).is_some_and(|old| old >= name) {
                    return Err(malformed());
                }
                if !wanted(name) {
                    continue;
                }
            }
            records.push(record);
        }
        if !traits.sorted {
            records.sort_unstable_by_key(|record| record.name);
            if !records.is_sorted_by(|a, b| a.name < b.name) {
                return Err(malformed());
            }
            records.retain(|r| wanted(r.name));
        }
        Ok(Self(records))
    }

    pub fn scan<'s>(&'s self, prefix: &'s [u8]) -> impl Iterator<Item = PackedRef<'a, H>> + 's {
        let start = self.0.partition_point(|r| r.name.as_bytes() < prefix);
        self.0.iter().skip(start).take_while(move |r| r.name.as_bytes().starts_with(prefix)).copied()
    }

    pub fn get(&self, name: RefName<'_>) -> Option<PackedRef<'a, H>> {
        let pos = self.0.binary_search_by(|r| r.name.as_bytes().cmp(name.as_bytes())).ok()?;
        self.0.get(pos).copied()
    }
}
