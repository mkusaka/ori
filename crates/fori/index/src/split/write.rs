use super::{delta, delta::Changes, emit, policy, record, tally, walk};
use crate::{Entry, Index, bitmap, decode::bad, encode};
use fori_core::{Error, HashKind, Result};

/// A new base must be installed under its checksum before publishing the delta.
pub struct SplitWrite<H: HashKind> {
    pub base: Option<Index<H>>,
    pub delta: Vec<u8>,
}

impl Changes {
    fn compare<H: HashKind>(base: &Index<H>, current: &Index<H>, removed: &[u64]) -> Result<Self> {
        let mut changes = delta::new();
        let compressed = current.version == 4;
        // encode_split has already excluded linked inputs on both sides.
        let state = walk::compare(
            base.len(),
            current.len(),
            emit::start(),
            |i| base.row(i),
            |j| current.row(j),
            |i, before, entry| {
                tally::step(bitmap::set(removed, i), || entry.path.cmp(before.path), entry.stage, before.stage)
            },
            |state, edit| {
                let row =
                    record::route(&mut changes.deleted, &mut changes.replaced, edit, |a, b| a != b).ok_or_else(bad)?;
                emit::push(
                    state,
                    row,
                    |entry| entry.path,
                    |named, entry, path, previous| {
                        let out = if named { &mut changes.additions } else { &mut changes.replacements };
                        encode::entry(out, Entry { path, ..entry }, compressed, previous)
                    },
                )?
                .ok_or_else(bad)
            },
        )?;
        changes.count = state.count;
        changes.added = state.added;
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
        let mut changes = delta::new();
        let reuse = policy::select(base, self.len(), percent, |base| {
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
        let (id, fresh) = delta::resolve(&mut changes, reuse, || {
            let mut bytes = self.bytes.get(..self.end).ok_or_else(bad)?.to_vec();
            encode::finish::<H>(&mut bytes, 0, false)?;
            let index = Self::parse(bytes)?;
            Ok::<_, Error>((index.checksum, index))
        })?;
        let link = delta::payload(id.as_bytes(), &changes, |mut out, words| {
            bitmap::write(&mut out, words)?;
            Ok::<_, Error>(out)
        })?;
        let mut delta = delta::entries(self.version, &changes, &link, u32::to_be_bytes).ok_or_else(bad)?;
        super::forward::copy::<false>(&self.extensions, &self.bytes, &mut delta).ok_or_else(bad)?;
        encode::finish::<H>(&mut delta, 0, self.checksum.is_null())?;
        Ok(SplitWrite { base: fresh, delta })
    }
}
