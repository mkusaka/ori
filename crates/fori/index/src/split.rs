//! Materialize a plain index only when the caller supplies the named shared index.
mod write;
pub use write::SplitWrite;

use super::{
    Entry, Index,
    bitmap::{bitmap, set},
    decode::{bad, take},
    encode,
};
use fori_core::{Error, HashKind, Id, Result};

struct Plain {
    bytes: Vec<u8>,
    previous: Vec<u8>,
    version: u32,
    count: u32,
}
impl Plain {
    fn push<H: HashKind>(&mut self, e: Entry<'_, H>) -> Result<()> {
        if e.path.is_empty() {
            return Err(bad());
        }
        if self.version == 2 && (e.flags.intent_to_add || e.flags.skip_worktree) {
            self.version = 3;
        }
        self.count = self.count.checked_add(1).ok_or_else(bad)?;
        encode::entry(&mut self.bytes, e, self.version == 4, &self.previous)?;
        if self.version == 4 {
            self.previous.clear();
            self.previous.extend_from_slice(e.path);
        }
        Ok(())
    }
}
impl<H: HashKind> Index<H> {
    pub fn shared_id(&self) -> Result<Option<Id<H>>> {
        let Some(mut data) = self.extension(b"link") else { return Ok(None) };
        Ok(Some(Id::from_bytes(take(&mut data, H::LEN)?).ok_or_else(bad)?))
    }
    pub fn expand_split(&self, base: &Self) -> Result<Self> {
        Ok(self.expand_at(base, Default::default(), false)?.0)
    }
    pub(super) fn expand_at(&self, base: &Self, time: super::Timestamp, nanos: bool) -> Result<(Self, Vec<u64>)> {
        let mut data = self.extension(b"link").ok_or_else(|| Error::invalid("not a split index"))?;
        if take(&mut data, H::LEN)? != base.checksum.as_bytes() || base.extension(b"link").is_some() {
            return Err(Error::corrupt("wrong shared index"));
        }
        let (deleted, replaced) = if data.is_empty() {
            (Vec::new(), Vec::new())
        } else {
            (bitmap(&mut data, base.len())?, bitmap(&mut data, base.len())?)
        };
        if !data.is_empty() {
            return Err(bad());
        }
        let n = replaced.iter().map(|w| w.count_ones() as usize).sum();
        let mut changes = self.cursor();
        let mut additions = self.cursor();
        additions.seek(n)?;
        let mut next = additions.raw_advance()?;
        let mut original = base.cursor();
        let mut out =
            Plain { bytes: b"DIRC\0\0\0\0\0\0\0\0".to_vec(), previous: Vec::new(), version: self.version, count: 0 };
        for pos in 0..base.len() {
            let mut entry = original.advance()?.ok_or_else(bad)?;
            if set(&deleted, pos) {
                if set(&replaced, pos) {
                    return Err(bad());
                }
                continue;
            }
            if set(&replaced, pos) {
                let update = changes.raw_advance()?.ok_or_else(bad)?;
                if !update.path.is_empty() {
                    return Err(bad());
                }
                entry = Entry { path: entry.path, ..update };
            }
            while let Some(e) = next
                && (e.path, e.stage) < (entry.path, entry.stage)
            {
                out.push(e)?;
                next = additions.raw_advance()?;
            }
            if next.is_some_and(|e| (e.path, e.stage) == (entry.path, entry.stage)) {
                return Err(bad());
            }
            out.push(entry)?;
        }
        while let Some(e) = next {
            out.push(e)?;
            next = additions.raw_advance()?;
        }
        if changes.position() != n {
            return Err(bad());
        }
        out.bytes.get_mut(4..8).ok_or_else(bad)?.copy_from_slice(&out.version.to_be_bytes());
        out.bytes.get_mut(8..12).ok_or_else(bad)?.copy_from_slice(&out.count.to_be_bytes());
        for ext in &self.extensions {
            if matches!(&ext.tag, b"link" | b"IEOT" | b"EOIE") {
                continue;
            }
            let start = ext.payload.start.checked_sub(8).ok_or_else(bad)?;
            out.bytes.extend_from_slice(self.bytes.get(start..ext.payload.end).ok_or_else(bad)?);
        }
        encode::finish::<H>(&mut out.bytes, 0, self.checksum.is_null())?;
        Ok((Self::parse_at(out.bytes, time, nanos)?, deleted))
    }
}
