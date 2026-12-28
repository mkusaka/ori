use super::{
    ObjectStore, loose_path,
    pack::{self, Entry, Region},
};
use fori_core::{Error, HashKind, Id, ObjectKind, Reason, Result};
use std::fs::{self, File};
use std::io::{self, BufReader};
use std::os::unix::ffi::OsStrExt;

impl<H: HashKind> ObjectStore<H> {
    pub fn all_ids(&self) -> Result<Vec<Id<H>>> {
        let mut ids = Vec::new();
        for idx in self.indexes(true)?.iter() {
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
    pub fn read_many(&self, ids: &[Id<H>]) -> Result<Vec<(ObjectKind, Vec<u8>)>> {
        let indexes = self.indexes(false)?;
        let mut plan = Vec::with_capacity(ids.len());
        for (i, id) in ids.iter().enumerate() {
            let mut location = (usize::MAX, 0);
            for (pack, idx) in indexes.iter().enumerate() {
                // Planning is only a hint. Report any lookup error in request order below.
                if let Ok(Some(offset)) = idx.find(id) {
                    location = (pack, offset);
                    break;
                }
            }
            plan.push((location, i, *id));
        }
        plan.sort_unstable();
        let mut results = Vec::with_capacity(ids.len());
        for (_, i, id) in plan {
            let mut bytes = Vec::new();
            let result = self.read(&id, &mut bytes).map(|kind| (kind, bytes));
            results.push((i, result));
        }
        results.sort_unstable_by_key(|r| r.0);
        results.into_iter().map(|(_, r)| r).collect()
    }
    pub fn storage(&self, id: &Id<H>) -> Result<(u64, Id<H>)> {
        let bad = || Error::corrupt("invalid pack offset");
        for refresh in [false, true] {
            for idx in self.indexes(refresh)?.iter() {
                let Some(pos) = idx.find(id)? else { continue };
                let file = match File::open(&idx.path) {
                    Ok(f) => f,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(Error::io("open", &idx.path, e)),
                };
                let order = idx.reverse()?;
                let lookup = |offset| order.binary_search_by_key(&offset, |row| row.0).map_err(|_| bad());
                let i = lookup(pos)?;
                let end = match order.get(i + 1) {
                    Some(row) => row.0,
                    None => file
                        .metadata()
                        .map_err(|e| Error::io("stat", &idx.path, e))?
                        .len()
                        .checked_sub(H::LEN as u64)
                        .ok_or_else(bad)?,
                };
                let (entry, _) = pack::header(&mut BufReader::new(Region { file: &file, pos, end }), pos)?;
                let base = match entry {
                    Entry::Whole(_) => Id::null(),
                    Entry::Ref(id) => id,
                    Entry::Ofs(offset) => idx.id(order.get(lookup(offset)?).ok_or_else(bad)?.1)?,
                };
                return Ok((end.checked_sub(pos).ok_or_else(bad)?, base));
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
