use std::ops::Range;

use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result};
use memchr::{memchr, memrchr};

#[derive(Debug)]
pub struct Commit<'a, H: HashKind> {
    pub tree: Id<H>,
    pub time: u64,
    parents: &'a [u8],
    raw: &'a [u8],
}

fn line(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let (head, tail) = bytes.split_at_checked(memchr(b'\n', bytes)?)?;
    Some((head, tail.strip_prefix(b"\n")?))
}

fn field<'a>(bytes: &mut &'a [u8], key: &[u8]) -> Result<&'a [u8]> {
    let (value, rest) =
        bytes.strip_prefix(key).and_then(line).ok_or_else(|| Error::corrupt("missing object header"))?;
    *bytes = rest;
    Ok(value)
}

fn timestamp(bytes: &[u8]) -> u64 {
    let negative = bytes.starts_with(b"-");
    let mut n = 0u64;
    for &digit in bytes.strip_prefix(b"-").unwrap_or(bytes) {
        if !digit.is_ascii_digit() {
            break;
        }
        let Some(next) = n.checked_mul(10).and_then(|n| n.checked_add(u64::from(digit - b'0'))) else {
            return u64::MAX;
        };
        n = next;
    }
    if negative { n.wrapping_neg() } else { n }
}

fn identity_time(identity: &[u8]) -> u64 {
    memrchr(b'>', identity)
        .and_then(|i| identity.get(i..)?.strip_prefix(b">"))
        .map_or(0, |date| timestamp(date.trim_ascii_start()))
}

// Author ordering uses split_ident_line: unlike commit dates, the zone must be present.
fn author_date(identity: &[u8]) -> Option<u64> {
    let identity = identity.split(|&b| b == b'\n').next()?;
    let start = memchr(b'<', identity)?;
    if identity.get(..start)?.contains(&0) {
        return None;
    }
    let end = memrchr(b'>', identity)?;
    if end <= start {
        return None;
    }
    let date = identity.get(end..)?.strip_prefix(b">")?.trim_ascii_start();
    let digits = date.iter().take_while(|b| b.is_ascii_digit()).count();
    let zone = date.get(digits..)?.trim_ascii_start();
    if digits == 0 || !matches!(zone, [b'+' | b'-', b'0'..=b'9', ..]) {
        return None;
    }
    Some(timestamp(date))
}

fn commit_time(rest: &[u8]) -> Option<u64> {
    let (_, rest) = line(rest.strip_prefix(b"author")?)?;
    Some(identity_time(line(rest.strip_prefix(b"committer")?)?.0))
}

pub fn encode_commit<H: HashKind>(
    tree: Id<H>,
    parents: &[Id<H>],
    author: &[u8],
    committer: &[u8],
    text: &[u8],
) -> Vec<u8> {
    let mut body = Commit::prefix(tree, parents.iter().copied(), author, committer);
    body.extend_from_slice(b"\n\n");
    body.extend_from_slice(text);
    body
}

impl<'a, H: HashKind> Commit<'a, H> {
    /// End at the committer, before the newline introducing optional headers.
    pub fn prefix(tree: Id<H>, parents: impl IntoIterator<Item = Id<H>>, author: &[u8], committer: &[u8]) -> Vec<u8> {
        let mut body = format!("tree {tree}\n").into_bytes();
        for parent in parents {
            body.extend_from_slice(b"parent ");
            body.extend_from_slice(parent.hex().as_bytes());
            body.push(b'\n');
        }
        for part in [b"author ".as_slice(), author, b"\ncommitter ", committer] {
            body.extend_from_slice(part);
        }
        body
    }

    pub fn parse(raw: &'a [u8]) -> Result<Self> {
        Self::collect(raw, |_| Ok(()))
    }

    pub(crate) fn collect(raw: &'a [u8], mut parent: impl FnMut(Id<H>) -> Result<()>) -> Result<Self> {
        let mut rest = raw;
        let tree = Id::parse(field(&mut rest, b"tree ")?)?;
        let start = rest;
        // Git leaves a short final fragment for the optional headers.
        while rest.len() > 7 + 2 * H::LEN && rest.starts_with(b"parent ") {
            parent(Id::parse(field(&mut rest, b"parent ")?)?)?;
        }
        if rest.is_empty() {
            return Err(Error::corrupt("truncated commit"));
        }
        let parents =
            start.get(..start.len().saturating_sub(rest.len())).ok_or_else(|| Error::corrupt("parent headers"))?;
        Ok(Self { tree, parents, time: commit_time(rest).unwrap_or_default(), raw })
    }

    pub fn parents(&self) -> impl Iterator<Item = Id<H>> + 'a {
        self.parents
            .chunks_exact(8 + 2 * H::LEN)
            .filter_map(|entry| Id::from_hex(entry.strip_prefix(b"parent ")?.strip_suffix(b"\n")?))
    }

    pub fn author_time(&self) -> u64 {
        self.headers().find_map(|h| h.value(b"author")).and_then(author_date).unwrap_or_default()
    }

    pub fn headers(&self) -> impl Iterator<Item = Header<'a>> {
        headers(self.raw)
    }

    pub fn encoding(&self) -> Option<&'a [u8]> {
        self.headers().find_map(|h| h.value(b"encoding"))
    }

    pub fn signatures(&self) -> impl Iterator<Item = (Format, Range<usize>)> {
        self.headers().filter_map(|h| h.signature())
    }

    pub fn message(&self) -> &'a [u8] {
        message(self.raw)
    }
}

fn message(raw: &[u8]) -> &[u8] {
    memchr::memmem::find(raw, b"\n\n").and_then(|i| raw.get(i..)?.strip_prefix(b"\n\n")).unwrap_or_default()
}

/// Range includes the key, folded continuation lines and final newline if present.
#[derive(Debug)]
pub struct Header<'a> {
    pub range: Range<usize>,
    pub bytes: &'a [u8],
}

impl<'a> Header<'a> {
    pub fn value(&self, key: &[u8]) -> Option<&'a [u8]> {
        let value = self.bytes.strip_prefix(key)?.strip_prefix(b" ")?;
        Some(value.strip_suffix(b"\n").unwrap_or(value))
    }

    fn signature(self) -> Option<(Format, Range<usize>)> {
        let format = if self.bytes.starts_with(b"gpgsig ") {
            Format::Sha1
        } else if self.bytes.starts_with(b"gpgsig-sha256 ") {
            Format::Sha256
        } else {
            return None;
        };
        Some((format, self.range))
    }
}

fn headers(raw: &[u8]) -> impl Iterator<Item = Header<'_>> {
    let mut rest = raw;
    std::iter::from_fn(move || {
        if rest.is_empty() || rest.starts_with(b"\n") {
            return None;
        }
        let start = raw.len().checked_sub(rest.len())?;
        loop {
            rest = line(rest).map_or(&[][..], |(_, tail)| tail);
            if !rest.starts_with(b" ") {
                break;
            }
        }
        let range = start..raw.len().checked_sub(rest.len())?;
        Some(Header { bytes: raw.get(range.clone())?, range })
    })
}

#[derive(Debug)]
pub struct Tag<'a, H: HashKind> {
    pub target: Id<H>,
    pub kind: ObjectKind,
    pub name: &'a [u8],
    pub time: u64,
    raw: &'a [u8],
}

impl<'a, H: HashKind> Tag<'a, H> {
    pub fn parse(raw: &'a [u8]) -> Result<Self> {
        if raw.len() < 2 * H::LEN + 24 {
            return Err(Error::corrupt("short tag"));
        }
        let mut rest = raw;
        let target = Id::parse(field(&mut rest, b"object ")?)?;
        let ty = field(&mut rest, b"type ")?;
        let kind = ty
            .split(|b| *b == 0)
            .next()
            .filter(|_| ty.len() < 20)
            .and_then(ObjectKind::from_name)
            .ok_or_else(|| Error::corrupt("tag type"))?;
        let name = field(&mut rest, b"tag ")?;
        let time = rest
            .strip_prefix(b"tagger ")
            .and_then(|s| s.get(memchr(b'>', s)?..)?.strip_prefix(b">"))
            .and_then(line)
            .filter(|(_, tail)| !tail.is_empty())
            .map_or(0, |(date, _)| {
                let date = date.trim_ascii_start();
                timestamp(date.strip_prefix(b"+").unwrap_or(date))
            });
        Ok(Self { target, kind, name, time, raw })
    }

    pub fn message(&self) -> &'a [u8] {
        message(self.raw)
    }

    pub fn signatures(&self) -> impl Iterator<Item = (Format, Range<usize>)> {
        headers(self.raw).filter_map(|h| h.signature()).chain(self.detached().map(|range| (H::FORMAT, range)))
    }

    fn detached(&self) -> Option<Range<usize>> {
        // Armor prefixes from Git gpg-interface.c.
        const MARKERS: &[&[u8]] = &[
            b"-----BEGIN PGP SIGNATURE-----",
            b"-----BEGIN PGP MESSAGE-----",
            b"-----BEGIN SIGNED MESSAGE-----",
            b"-----BEGIN SSH SIGNATURE-----",
        ];
        // parse_signed_buffer chooses the last armor line. A tag message
        // may itself contain an example PGP message or an older signature.
        let mut end = self.raw.len();
        for line in self.raw.rsplit(|&b| b == b'\n') {
            let start = end.checked_sub(line.len())?;
            if MARKERS.iter().any(|m| line.starts_with(m)) {
                return Some(start..self.raw.len());
            }
            end = start.saturating_sub(1);
        }
        None
    }
}
