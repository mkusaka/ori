//! Materialize a plain index only when the caller supplies the named shared index.
mod additions;
mod base;
mod delta;
mod emit;
mod expand;
mod forward;
mod link;
mod merge;
mod policy;
mod rank;
mod record;
mod tally;
mod walk;
mod write;
pub use write::SplitWrite;

use super::{
    Entry, Flags, Index, StatData,
    bitmap::{bitmap, slot},
    decode::bad,
    encode, row,
};
use expand::Plain;
use fori_core::{Error, HashKind, Id, Result};

impl<'a> Plain<'a> {
    fn push<H: HashKind>(&mut self, e: Entry<'a, H>) -> Result<()> {
        expand::append(self, (e.stat, e.mode), e.id.as_bytes(), e.flags, e.stage, e.path).ok_or_else(bad)
    }
}
impl<H: HashKind> Index<H> {
    pub fn shared_id(&self) -> Result<Option<Id<H>>> {
        let Some(data) = self.extension(b"link") else { return Ok(None) };
        let (id, _) = link::parts(data, H::LEN).ok_or_else(bad)?;
        Ok(Some(Id::from_bytes(id).ok_or_else(bad)?))
    }
    pub fn expand_split(&self, base: &Self) -> Result<Self> {
        Ok(self.expand_at(base, Default::default(), false)?.0)
    }
    pub(super) fn expand_at(&self, base: &Self, time: super::Timestamp, nanos: bool) -> Result<(Self, Vec<u64>)> {
        let data = self.extension(b"link").ok_or_else(|| Error::invalid("not a split index"))?;
        let (id, maps) = link::parts(data, H::LEN).ok_or_else(bad)?;
        if !link::accepts(id == base.checksum.as_bytes(), || base.extension(b"link").is_some()) {
            return Err(Error::corrupt("wrong shared index"));
        }
        let (deleted, replaced) = link::maps(maps, |mut rest| {
            let words = bitmap(&mut rest, base.len())?;
            Ok::<_, Error>((words, rest))
        })?
        .ok_or_else(bad)?;
        let n = rank::count(&replaced);
        let len = self.len();
        if n > len {
            return Err(Error::invalid("index position"));
        }
        let read = |i| self.row(i);
        let mut next = additions::load(n, len, read)?;
        let mut out = Plain { bytes: b"DIRC\0\0\0\0\0\0\0\0".to_vec(), previous: b"", version: self.version, count: 0 };
        let ((), consumed) = base::scan(
            base.len(),
            &deleted,
            &replaced,
            (),
            |i| base.row(i),
            |(), mut entry, replacement| {
                if let Some(i) = replacement {
                    let update = self.row(i)?;
                    let path = slot::inherited(entry.path, update.path).ok_or_else(bad)?;
                    entry = Entry { path, ..update };
                }
                additions::drain(
                    &mut next,
                    len,
                    (),
                    read,
                    |e| merge::addition_first(e.path.cmp(entry.path), e.stage, entry.stage).ok_or_else(bad),
                    |(), e| out.push(e),
                )?;
                out.push(entry)
            },
        )?
        .ok_or_else(bad)?;
        additions::drain(&mut next, len, (), read, |_| Ok(true), |(), e| out.push(e))?;
        if consumed != n {
            return Err(bad());
        }
        out.bytes.get_mut(4..8).ok_or_else(bad)?.copy_from_slice(&out.version.to_be_bytes());
        out.bytes.get_mut(8..12).ok_or_else(bad)?.copy_from_slice(&out.count.to_be_bytes());
        forward::copy::<true>(&self.extensions, &self.bytes, &mut out.bytes).ok_or_else(bad)?;
        encode::finish::<H>(&mut out.bytes, 0, self.checksum.is_null())?;
        Ok((Self::parse_at(out.bytes, time, nanos)?, deleted))
    }
}
