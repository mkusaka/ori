use super::invalid;
use crate::{
    ObjectStore,
    pack::{self, Entry},
};
use fori_core::{Error, HashKind, Id, Result};
use std::os::unix::fs::FileExt;

pub(super) struct Reuse<H: HashKind> {
    pub(super) base: Option<Id<H>>,
    pub(super) size: usize,
    pub(super) compressed: Vec<u8>,
}
impl<H: HashKind> ObjectStore<H> {
    // The reader already resolved the object by ID. Only copy bytes from the
    // pinned file, and only where a v2 CRC covers this exact range.
    pub(super) fn reuse(&self, id: &Id<H>) -> Result<Option<Reuse<H>>> {
        for idx in self.indexes(false)?.iter() {
            let Some(crate::index::OpenedPack { file, end, .. }) = idx.opened.get() else { continue };
            let Some(pos) = idx.find(id)? else { continue };
            let order = idx.reverse()?;
            let at = order.binary_search_by_key(&pos, |row| row.0).map_err(|_| invalid())?;
            let row = order.get(at).ok_or_else(invalid)?.1;
            let Some(crc) = idx.crc(row)? else { continue };
            let next = order.get(at + 1).map_or(*end, |row| row.0);
            if next > *end {
                return Err(invalid());
            }
            let size = next.checked_sub(pos).ok_or_else(invalid)?;
            if size > 32 << 20 {
                return Ok(None);
            }
            let mut raw = vec![0; size as usize];
            file.read_exact_at(&mut raw, pos).map_err(|e| Error::io("read pack", &idx.path, e))?;
            if crc32fast::hash(&raw) != crc {
                return Err(Error::corrupt("bad packed object CRC"));
            }
            let mut bytes = raw.as_slice();
            let (entry, size) = pack::header(&mut bytes, pos)?;
            let base = match entry {
                Entry::Whole(_) => None,
                Entry::Ref(id) => Some(id),
                Entry::Ofs(off) => {
                    let i = order.binary_search_by_key(&off, |row| row.0).map_err(|_| invalid())?;
                    Some(idx.id(order.get(i).ok_or_else(invalid)?.1)?)
                }
            };
            let header = raw.len() - bytes.len();
            raw.drain(..header);
            return Ok(Some(Reuse { base, size: usize::try_from(size).map_err(|_| invalid())?, compressed: raw }));
        }
        Ok(None)
    }
}
