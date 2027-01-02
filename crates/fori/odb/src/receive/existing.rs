use super::{Decoder, Entry, Item, Region, Resolver, invalid};
use crate::{ObjectStore, index::PackStamp, pack::Catalog};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use std::io::{self, BufReader, Read, Write};

pub(super) enum CopyState {
    Absent,
    Local,
    Protect,
}

struct Compare<R> {
    input: R,
    differs: bool,
}
impl<R: Read> Write for Compare<R> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let mut buf = [0; 8192];
        for part in data.chunks(buf.len()) {
            let chunk = &mut buf[..part.len()];
            if let Err(err) = self.input.read_exact(chunk) {
                self.differs = err.kind() == io::ErrorKind::UnexpectedEof;
                return Err(err);
            }
            if chunk != part {
                self.differs = true;
                return Err(io::Error::new(io::ErrorKind::InvalidData, "existing object differs from incoming object"));
            }
        }
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl<H: HashKind> crate::Reader<'_, H> {
    /// Compare a recovered file with the complete verified blob without buffering either.
    pub fn verify_blob(&mut self, id: &Id<H>, input: impl Read) -> Result<()> {
        let mut compare = Compare { input, differs: false };
        if self.stream(id, &mut compare)? != ObjectKind::Blob
            || compare.input.read(&mut [0]).map_err(|_| invalid())? != 0
        {
            return Err(Error::invalid("recovered blob differs"));
        }
        Ok(())
    }
}

fn check<H: HashKind>(
    store: &ObjectStore<H>,
    id: &Id<H>,
    kind: ObjectKind,
    input: impl Read,
    inspection: Option<&Catalog<H>>,
) -> Result<()> {
    let mut compare = Compare { input, differs: false };
    let actual = if let Some(indexes) = inspection {
        let result = store.with_inspection_reader(indexes, |reader| match reader.stream(id, &mut compare) {
            Err(err) if reader.missing_frame(&err) => Ok(None),
            result => result.map(Some),
        });
        let Some(actual) = result.transpose() else { return Ok(()) };
        actual
    } else {
        store.stream(id, &mut compare)
    };
    // Distinguish a mismatch at the same name from a decoder or disk error.
    if compare.differs || actual? != kind || compare.input.read(&mut [0]).map_err(|_| invalid())? != 0 {
        return Err(Error::invalid(format!("SHA1 COLLISION FOUND WITH {id} !")));
    }
    Ok(())
}
impl<H: HashKind> Resolver<'_, H> {
    /// Record byte-checked local copies only for promisor link selection.
    pub(super) fn check_existing(
        &self,
        store: &ObjectStore<H>,
        items: &[Item<H>],
        source: Option<Id<H>>,
        promisor: bool,
        inspection: Option<&Catalog<H>>,
        inventory: Option<&crate::LooseInventory>,
    ) -> Result<Vec<CopyState>> {
        let indexes = match inspection {
            Some(indexes) => indexes.clone(),
            None => store.indexes(true)?,
        };
        // An empty receiver has no fanout directories. Avoid one failed stat per incoming object.
        let fanout = if inventory.is_some() { [true; 256] } else { store.fanout()? };
        if let Some(first) = indexes.iter().next() {
            // Only the first index is certain to be probed, and only when
            // no loose directory could satisfy the collision check first.
            if source.is_none() {
                let buckets = items.iter().map(|item| {
                    let byte = *item.resolved?.0.as_bytes().first()?;
                    (!fanout[usize::from(byte)]).then_some(byte)
                });
                if let Some(bytes) = first.prepare_lookups(buckets)? {
                    fori_core::trace::number("odb", "collision_index_bytes", bytes);
                }
            }
        } else if !fanout.contains(&true) {
            return Ok(Vec::new());
        }
        // verify-pack on a repository pack has just inflated and hashed
        // that pack. Its own index is not a second copy of the object.
        // Only skip the same physical entry, never a loose or other copy.
        let same_pack = source.and_then(|checksum| {
            let stamp = PackStamp::from(self.file.metadata().ok()?);
            indexes.iter().position(|index| {
                index.checksum() == checksum && index.path.metadata().is_ok_and(|meta| PackStamp::from(meta) == stamp)
            })
        });
        let mut local = Vec::new();
        let mut path = std::path::PathBuf::new();
        for (key, item) in items.iter().enumerate() {
            let (id, kind) = item.resolved.ok_or_else(invalid)?;
            let first = usize::from(*id.as_bytes().first().ok_or_else(invalid)?);
            let mut found = fanout[first]
                && inventory.is_none_or(|names| names.possible(&id))
                && store.loose_exists(&id, &mut path)?;
            if !found {
                for (n, idx) in indexes.iter().enumerate() {
                    if let Some(offset) = idx.find(&id)?
                        && (Some(n) != same_pack || offset != item.offset)
                    {
                        found = true;
                        break;
                    }
                }
            }
            if promisor {
                local.push(if found { CopyState::Local } else { CopyState::Absent });
            }
            if !found {
                continue;
            }
            if matches!(item.entry, Entry::Whole(_)) {
                let bytes = Region { file: self.file, pos: item.start, end: item.end };
                check(store, &id, kind, Decoder::new(BufReader::new(bytes)), inspection)?;
            } else {
                let bytes = self.reconstruct(items, key)?;
                check(store, &id, kind, bytes.as_slice(), inspection)?;
            }
        }
        Ok(local)
    }
}
