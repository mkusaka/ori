use super::{policy, tally, walk, walk::Edit};
use crate::{Entry, Index, bitmap, bitmap::mark, decode::bad, encode};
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

impl Changes {
    fn add<H: HashKind>(&mut self, entry: Entry<'_, H>, compressed: bool) -> Result<()> {
        encode::entry(&mut self.additions, entry, compressed, &self.previous)?;
        if compressed {
            self.previous.clear();
            self.previous.extend_from_slice(entry.path);
        }
        (self.count, self.added) = tally::increment(self.count, self.added, true).ok_or_else(bad)?;
        Ok(())
    }

    fn compare<H: HashKind>(base: &Index<H>, current: &Index<H>, removed: &[u64]) -> Result<Self> {
        let mut changes = Self::default();
        let compressed = current.version == 4;
        // encode_split has already excluded linked inputs on both sides.
        walk::compare(
            base.len(),
            current.len(),
            (),
            |i| base.row(i),
            |j| current.row(j),
            |i, before, entry| {
                tally::step(bitmap::set(removed, i), || entry.path.cmp(before.path), entry.stage, before.stage)
            },
            |(), edit| match edit {
                Edit::Add(entry) => changes.add(entry, compressed),
                Edit::Delete(pos) => mark(&mut changes.deleted, pos),
                Edit::Match(pos, before, entry) => {
                    if entry != before {
                        mark(&mut changes.replaced, pos)?;
                        encode::entry(&mut changes.replacements, Entry { path: b"", ..entry }, compressed, b"")?;
                        (changes.count, changes.added) =
                            tally::increment(changes.count, changes.added, false).ok_or_else(bad)?;
                    }
                    Ok(())
                }
            },
        )?;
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
        if percent > 100 || !policy::plain(self.shared_id()?.is_some(), || self.extension(b"sdir").is_some(), || false)
        {
            return Err(Error::invalid("invalid split index input"));
        }
        let mut changes = Changes::default();
        let mut fresh = None;
        let id = policy::select(base, self.len(), percent, |base| {
            if !policy::plain(
                base.shared_id()?.is_some(),
                || base.extension(b"sdir").is_some(),
                || base.checksum.is_null(),
            ) {
                return Err(Error::corrupt("invalid shared index"));
            }
            changes = Changes::compare(base, self, removed)?;
            Ok((base.checksum, changes.added))
        })?;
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
        super::forward::copy::<false>(&self.extensions, &self.bytes, &mut delta).ok_or_else(bad)?;
        encode::finish::<H>(&mut delta, 0, self.checksum.is_null())?;
        Ok(SplitWrite { base: fresh, delta })
    }
}
