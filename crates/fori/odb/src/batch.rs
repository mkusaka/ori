use super::{
    ObjectStore, loose_path,
    pack::{Entry, Region},
};
use fori_core::{Error, HashKind, Id, Reason, Result};
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;

/// Pack recency in an ordered series of display metadata requests.
// shortcut: nested revision lookups do not update this order; share it if their duplicate choices matter.
#[derive(Default)]
pub struct StorageOrder<H: HashKind> {
    catalog: Option<std::sync::Weak<super::pack::Snapshot<H>>>,
    slots: Vec<usize>,
}

impl<H: HashKind> ObjectStore<H> {
    pub fn all_ids(&self) -> Result<Vec<Id<H>>> {
        let mut ids = Vec::new();
        for idx in self.indexes(true)?.iter() {
            idx.bulk()?;
            if self.packs.report.is_some() {
                idx.check_offset_pointers()?;
            }
            for i in 0..idx.count {
                ids.push(idx.id(i)?);
            }
        }
        for dir in self.dirs() {
            for bucket in fs::read_dir(dir).map_err(|e| Error::io("list", dir, e))? {
                let bucket = bucket.map_err(|e| Error::io("list", dir, e))?;
                let name = bucket.file_name();
                let prefix = name.as_bytes();
                if prefix.len() != 2 || !prefix.iter().all(u8::is_ascii_hexdigit) || !bucket.path().is_dir() {
                    continue;
                }
                let mut hex = [0; 64];
                let full = hex.get_mut(..2 * H::LEN).ok_or_else(|| Error::unsupported("hash length"))?;
                full.split_at_mut(2).0.copy_from_slice(prefix);
                for entry in fs::read_dir(bucket.path()).map_err(|e| Error::io("list", dir, e))? {
                    let name = entry.map_err(|e| Error::io("list", dir, e))?.file_name();
                    let bytes = name.as_bytes();
                    if bytes.len() == full.len() - 2 {
                        full.split_at_mut(2).1.copy_from_slice(bytes);
                        if let Some(id) = Id::from_hex(full) {
                            ids.push(id);
                        }
                    }
                }
            }
        }
        ids.sort_unstable();
        ids.dedup();
        Ok(ids)
    }
    /// The order in which Git visits objects when any order will do: loose
    /// ones first, then each pack from its start, so that delta bases are near.
    pub fn sort_by_place(&self, ids: &mut [Id<H>]) -> Result<()> {
        let catalog = self.indexes(false)?;
        // A failed lookup only loses the order; reading the object reports it.
        ids.sort_by_cached_key(|id| {
            catalog.iter().enumerate().find_map(|(pack, idx)| Some((pack, idx.find(id).ok().flatten()?)))
        });
        Ok(())
    }
    pub fn storage(&self, id: &Id<H>) -> Result<(u64, Id<H>)> {
        self.storage_ordered(id, None)
    }

    /// Report the copy selected by sequential display queries, not a write-side lookup.
    pub fn display_storage(&self, id: &Id<H>, order: &mut StorageOrder<H>) -> Result<(u64, Id<H>)> {
        // Pack recency must never promote an alternate ahead of the primary store.
        if self.dirs().nth(1).is_some() {
            return self.storage(id);
        }
        self.storage_ordered(id, Some(order))
    }

    fn storage_ordered(&self, id: &Id<H>, mut order: Option<&mut StorageOrder<H>>) -> Result<(u64, Id<H>)> {
        if *id == self.empty_tree {
            return Ok((0, Id::null()));
        }
        let bad = || Error::corrupt("invalid pack offset");
        for refresh in [false, true] {
            let catalog = self.indexes(refresh)?;
            let preferred = if let Some(state) = &mut order {
                if state
                    .catalog
                    .as_ref()
                    .is_none_or(|prior| !std::ptr::eq(prior.as_ptr(), std::sync::Arc::as_ptr(&catalog)))
                {
                    state.catalog = Some(std::sync::Arc::downgrade(&catalog));
                    state.slots.clear();
                    state.slots.extend(0..catalog.indexes.len());
                }
                catalog.preferred(id)?.map(|(slot, _)| slot)
            } else {
                None
            };
            for step in 0..catalog.indexes.len() + usize::from(preferred.is_some()) {
                let (slot, recency) = if let Some(slot) = preferred.filter(|_| step == 0) {
                    (slot, None)
                } else {
                    let position = step - usize::from(preferred.is_some());
                    let slot = order.as_ref().map_or(position, |state| state.slots[position]);
                    if Some(slot) == preferred {
                        continue;
                    }
                    (slot, Some(position))
                };
                let Some(idx) = catalog.indexes.get(slot).and_then(super::pack::Slot::loaded) else { continue };
                let Some(pos) = idx.find(id)? else { continue };
                let (file, meta) = match crate::open_pack_file(&idx.path) {
                    Ok(f) => f,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(Error::io("open", &idx.path, e)),
                };
                let position = |at| idx.storage_position(at, self.options.in_memory_reverse_index, self.packs.report);
                let end = match position(pos)?.1 {
                    Some(end) => end,
                    None => meta.len().checked_sub(H::LEN as u64).ok_or_else(bad)?,
                };
                let (entry, _) = Region { file: &file, pos, end }.header::<H>()?;
                let base = match entry {
                    Entry::Whole(_) => Id::null(),
                    Entry::Ref(id) => id,
                    Entry::Ofs(offset) => idx.id(position(offset)?.0)?,
                };
                let size = end.checked_sub(pos).ok_or_else(bad)?;
                if let Some(state) = &mut order
                    && let Some(position) = recency
                {
                    state.slots[..=position].rotate_right(1);
                }
                return Ok((size, base));
            }
            for dir in self.dirs() {
                let path = loose_path(dir, id);
                match fs::metadata(&path) {
                    Ok(m) => return Ok((m.len(), Id::null())),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(Error::io("stat", path, e)),
                }
            }
        }
        Err(Reason::Missing(id.to_string()).into())
    }
}
