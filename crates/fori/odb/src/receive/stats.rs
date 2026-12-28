use super::{Entry, Verified, invalid};
use crate::PackIndex;
use fori_core::{HashKind, Id, ObjectKind, Result};

#[derive(Debug)]
pub struct PackStat<H: HashKind> {
    pub id: Id<H>,
    pub kind: ObjectKind,
    pub offset: u64,
    pub packed_size: u64,
    /// Inflated size of the entry, i.e. instructions for a delta.
    pub size: u64,
    pub base: Option<Id<H>>,
    pub depth: usize,
}
impl<H: HashKind> Verified<'_, H> {
    /// Compare independently scanned objects to the supplied index, in pack order.
    pub fn verify_index(&self, index: &PackIndex<H>) -> Result<Vec<PackStat<H>>> {
        index.verify_checksum()?;
        let batch = &self.0.batch;
        if batch.checksum != index.checksum() || batch.items.len() != index.count() {
            return Err(invalid());
        }
        let order = index.reverse()?;
        let mut rows = Vec::with_capacity(order.len());
        let mut parents = Vec::with_capacity(order.len());
        for (item, &(offset, row)) in batch.items.iter().zip(order) {
            let (id, kind) = item.resolved.ok_or_else(invalid)?;
            if item.offset != offset
                || index.id(row)? != id
                || index.find(&id)? != Some(offset)
                || index.crc(row)?.is_some_and(|crc| crc != item.crc)
            {
                return Err(invalid());
            }
            let parent = match item.entry {
                Entry::Whole(_) => None,
                Entry::Ofs(pos) => Some(pos),
                Entry::Ref(base) => Some(index.find(&base)?.ok_or_else(invalid)?),
            };
            let parent =
                parent.map(|pos| order.binary_search_by_key(&pos, |r| r.0).map_err(|_| invalid())).transpose()?;
            let base = parent.map(|i| order.get(i).ok_or_else(invalid).and_then(|r| index.id(r.1))).transpose()?;
            parents.push(parent);
            rows.push(PackStat {
                id,
                kind,
                offset,
                packed_size: item.end.checked_sub(offset).ok_or_else(invalid)?,
                size: item.size,
                base,
                depth: 0,
            });
        }
        // REF deltas can name a later entry. Collapse each path once.
        let mut chain = Vec::new();
        for mut i in 0..rows.len() {
            while let Some(parent) = parents.get_mut(i).ok_or_else(invalid)?.take() {
                chain.push(i);
                i = parent;
            }
            let mut depth = rows.get(i).ok_or_else(invalid)?.depth;
            while let Some(child) = chain.pop() {
                depth += 1;
                rows.get_mut(child).ok_or_else(invalid)?.depth = depth;
            }
        }
        Ok(rows)
    }
}
