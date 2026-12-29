use crate::{Entry, Index, bitmap, decode::bad, encode};
use fori_core::{Error, HashKind, Result};

/// A new base must be installed under its checksum before publishing the delta.
pub struct SplitWrite<H: HashKind> {
    pub base: Option<Index<H>>,
    pub delta: Vec<u8>,
}

#[derive(Default)]
struct Changes {
    deleted: Vec<u64>,
    replaced: Vec<u64>,
    replacements: Vec<u8>,
    additions: Vec<u8>,
    count: u32,
    added: u32,
    previous: Vec<u8>,
}

fn mark(words: &mut Vec<u64>, pos: usize) -> Result<()> {
    let word = pos / 64;
    words.resize(word + 1, 0);
    *words.last_mut().ok_or_else(bad)? |= 1 << (pos % 64);
    Ok(())
}

impl Changes {
    fn add<H: HashKind>(&mut self, entry: Entry<'_, H>, compressed: bool) -> Result<()> {
        encode::entry(&mut self.additions, entry, compressed, &self.previous)?;
        if compressed {
            self.previous.clear();
            self.previous.extend_from_slice(entry.path);
        }
        self.added = self.added.checked_add(1).ok_or_else(bad)?;
        self.count = self.count.checked_add(1).ok_or_else(bad)?;
        Ok(())
    }

    fn compare<H: HashKind>(base: &Index<H>, current: &Index<H>, removed: &[u64]) -> Result<Self> {
        let mut changes = Self::default();
        let mut old = base.cursor();
        let mut new = current.cursor();
        let mut next = new.advance()?;
        for pos in 0..base.len() {
            let before = old.advance()?.ok_or_else(bad)?;
            // Recreating a deleted path gives it a new entry, not a
            // replacement of the old base slot with the same name.
            if bitmap::set(removed, pos) {
                mark(&mut changes.deleted, pos)?;
                continue;
            }
            let key = (before.path, before.stage);
            while let Some(entry) = next
                && (entry.path, entry.stage) < key
            {
                changes.add(entry, current.version == 4)?;
                next = new.advance()?;
            }
            let Some(entry) = next.filter(|e| (e.path, e.stage) == key) else {
                mark(&mut changes.deleted, pos)?;
                continue;
            };
            if entry != before {
                mark(&mut changes.replaced, pos)?;
                encode::entry(&mut changes.replacements, Entry { path: b"", ..entry }, current.version == 4, b"")?;
                changes.count = changes.count.checked_add(1).ok_or_else(bad)?;
            }
            next = new.advance()?;
        }
        while let Some(entry) = next {
            changes.add(entry, current.version == 4)?;
            next = new.advance()?;
        }
        Ok(changes)
    }
}

impl<H: HashKind> Index<H> {
    /// Split a fully checked logical result. Only new names count towards
    /// maxPercentChange; replacements still belong to their base slots.
    pub fn split_write(&self, base: Option<&Self>, percent: u8) -> Result<SplitWrite<H>> {
        self.encode_split(base, &[], percent)
    }

    pub fn split_again(&self, original: &crate::Image<H>, percent: u8) -> Result<SplitWrite<H>> {
        self.encode_split(original.shared_base(), original.deleted_slots(), percent)
    }

    fn encode_split(&self, base: Option<&Self>, removed: &[u64], percent: u8) -> Result<SplitWrite<H>> {
        if percent > 100 || self.shared_id()?.is_some() || self.extension(b"sdir").is_some() {
            return Err(Error::invalid("invalid split index input"));
        }
        let mut changes = Changes::default();
        let mut fresh = None;
        let id = if let Some(base) = base
            && percent != 0
        {
            if base.shared_id()?.is_some() || base.extension(b"sdir").is_some() || base.checksum.is_null() {
                return Err(Error::corrupt("invalid shared index"));
            }
            changes = Changes::compare(base, self, removed)?;
            (u64::from(changes.added) * 100 <= self.len() as u64 * u64::from(percent)).then_some(base.checksum)
        } else {
            None
        };
        let id = match id {
            Some(id) => id,
            None => {
                changes = Changes::default();
                let mut bytes = self.bytes.get(..self.end).ok_or_else(bad)?.to_vec();
                encode::finish::<H>(&mut bytes, 0, false)?;
                let index = Self::parse(bytes)?;
                let id = index.checksum;
                fresh = Some(index);
                id
            }
        };
        let mut delta = b"DIRC".to_vec();
        delta.extend_from_slice(&self.version.to_be_bytes());
        delta.extend_from_slice(&changes.count.to_be_bytes());
        delta.extend_from_slice(&changes.replacements);
        delta.extend_from_slice(&changes.additions);
        let mut link = id.as_bytes().to_vec();
        bitmap::write(&mut link, &changes.deleted)?;
        bitmap::write(&mut link, &changes.replaced)?;
        delta.extend_from_slice(b"link");
        delta.extend_from_slice(&u32::try_from(link.len()).map_err(|_| bad())?.to_be_bytes());
        delta.extend_from_slice(&link);
        for ext in &self.extensions {
            if !matches!(&ext.tag, b"EOIE" | b"IEOT") {
                let start = ext.payload.start.checked_sub(8).ok_or_else(bad)?;
                delta.extend_from_slice(self.bytes.get(start..ext.payload.end).ok_or_else(bad)?);
            }
        }
        encode::finish::<H>(&mut delta, 0, self.checksum.is_null())?;
        Ok(SplitWrite { base: fresh, delta })
    }
}
