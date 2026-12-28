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

fn malformed() -> Error {
    Error::corrupt("malformed packed-refs")
}

impl<'a, H: HashKind> PackedRefs<'a, H> {
    pub fn parse(input: &'a [u8]) -> Result<Self> {
        let Some(body) = input.strip_suffix(b"\n") else {
            return if input.is_empty() { Ok(Self(Vec::new())) } else { Err(malformed()) };
        };
        let mut lines = body.split(|b| *b == b'\n').peekable();
        let mut tags = false;
        let mut all = false;
        let mut sorted = false;
        if let Some(header) = lines.next_if(|line| line.starts_with(b"#")) {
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
        while let Some(line) = lines.next() {
            let (hex, rest) =
                line.split_at_checked(H::LEN.checked_mul(2).ok_or_else(malformed)?).ok_or_else(malformed)?;
            let id = Id::from_hex(hex).ok_or_else(malformed)?;
            let name = RefName::new(rest.strip_prefix(b" ").ok_or_else(malformed)?).map_err(|_| malformed())?;
            let peel = if let Some(line) = lines.next_if(|line| line.starts_with(b"^")) {
                Peel::Peeled(Id::from_hex(line.get(1..).ok_or_else(malformed)?).ok_or_else(malformed)?)
            } else if all || (tags && name.as_bytes().starts_with(b"refs/tags/")) {
                Peel::NotTag
            } else {
                Peel::Unknown
            };
            records.push(PackedRef { name, id, peel });
        }
        if !sorted {
            records.sort_unstable_by_key(|record| record.name);
        }
        if !records.is_sorted_by(|a, b| a.name < b.name) {
            return Err(malformed());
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
