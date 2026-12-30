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

fn line(input: &[u8]) -> Result<(&[u8], &[u8])> {
    let end = memchr::memchr(b'\n', input).ok_or_else(malformed)?;
    let (value, rest) = input.split_at(end);
    Ok((value, rest.strip_prefix(b"\n").ok_or_else(malformed)?))
}

fn malformed() -> Error {
    Error::corrupt("malformed packed-refs")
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
        wanted: impl Fn(RefName<'_>) -> bool,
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
        let mut remaining = input;
        let mut tags = false;
        let mut all = false;
        let mut sorted = false;
        if remaining.starts_with(b"#") {
            let (header, rest) = line(remaining)?;
            remaining = rest;
            let traits = header.strip_prefix(b"# pack-refs with:").ok_or_else(malformed)?;
            for word in traits.split(u8::is_ascii_whitespace) {
                match word {
                    b"peeled" => tags = true,
                    b"fully-peeled" => all = true,
                    b"sorted" => sorted = true,
                    _ => (),
                }
            }
        }
        let mut records = Vec::new();
        let mut previous = None;
        let width = H::LEN.checked_mul(2).ok_or_else(malformed)?;
        while !remaining.is_empty() {
            // Hex validation rejects embedded newlines. Search only the variable
            // name on success, but report the original physical line on error.
            let unexpected = || bad_line("unexpected", remaining.split(|&b| b == b'\n').next().unwrap_or_default());
            let (hex, rest) = remaining.split_at_checked(width).ok_or_else(unexpected)?;
            let id = Id::from_hex(hex).ok_or_else(unexpected)?;
            let (name, rest) = line(rest.strip_prefix(b" ").ok_or_else(unexpected)?)?;
            let name = RefName::new(name).map_err(|_| unexpected())?;
            remaining = rest;
            let peel = if let Some(value) = remaining.strip_prefix(b"^") {
                let (hex, rest) = value.split_at_checked(width).ok_or_else(malformed)?;
                remaining = rest.strip_prefix(b"\n").ok_or_else(malformed)?;
                Peel::Peeled(Id::from_hex(hex).ok_or_else(malformed)?)
            } else if all || (tags && name.as_bytes().starts_with(b"refs/tags/")) {
                Peel::NotTag
            } else {
                Peel::Unknown
            };
            if sorted {
                if previous.replace(name).is_some_and(|old| old >= name) {
                    return Err(malformed());
                }
                if !wanted(name) {
                    continue;
                }
            }
            records.push(PackedRef { name, id, peel });
        }
        if !sorted {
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
