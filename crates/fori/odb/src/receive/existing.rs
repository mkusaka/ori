use super::{Decoder, Entry, Item, Region, Resolver, invalid};
use crate::{ObjectStore, loose_path};
use fori_core::{Error, HashKind, Id, ObjectKind, Reason, Result};
use std::fs;
use std::io::{self, BufReader, Read, Write};

struct Compare<R>(R);
impl<R: Read> Write for Compare<R> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let mut buf = [0; 8192];
        for part in data.chunks(buf.len()) {
            let chunk = &mut buf[..part.len()];
            self.0.read_exact(chunk)?;
            if chunk != part {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "existing object differs from incoming object"));
            }
        }
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn check<H: HashKind>(store: &ObjectStore<H>, id: &Id<H>, kind: ObjectKind, input: impl Read) -> Result<()> {
    let mut compare = Compare(input);
    let actual = store.stream(id, &mut compare)?;
    if actual != kind || compare.0.read(&mut [0]).map_err(|_| invalid())? != 0 {
        return Err(Reason::Collision.into());
    }
    Ok(())
}
impl<H: HashKind> Resolver<'_, H> {
    pub(super) fn check_existing(&self, store: &ObjectStore<H>, items: &[Item<H>]) -> Result<()> {
        let indexes = store.indexes(true)?;
        // An empty receiver has no fanout directories. Avoid one failed stat per incoming object.
        let mut fanout = [false; 256];
        for root in store.dirs() {
            let entries = fs::read_dir(root).map_err(|e| Error::io("list", root, e))?;
            for entry in entries {
                let name = entry.map_err(|e| Error::io("list", root, e))?.file_name();
                if let Some(name) = name.to_str()
                    && name.len() == 2
                    && let Ok(byte) = u8::from_str_radix(name, 16)
                {
                    fanout[usize::from(byte)] = true;
                }
            }
        }
        if indexes.iter().len() == 0 && !fanout.contains(&true) {
            return Ok(());
        }
        for (key, item) in items.iter().enumerate() {
            let (id, kind) = item.resolved.ok_or_else(invalid)?;
            let first = usize::from(*id.as_bytes().first().ok_or_else(invalid)?);
            let mut found = false;
            if fanout[first] {
                for root in store.dirs() {
                    let path = loose_path(root, &id);
                    if path.try_exists().map_err(|e| Error::io("stat", path, e))? {
                        found = true;
                        break;
                    }
                }
            }
            if !found {
                for idx in indexes.iter() {
                    if idx.find(&id)?.is_some() {
                        found = true;
                        break;
                    }
                }
            }
            if !found {
                continue;
            }
            if matches!(item.entry, Entry::Whole(_)) {
                let bytes = Region { file: self.file, pos: item.start, end: item.end };
                check(store, &id, kind, Decoder::new(BufReader::new(bytes)))?;
            } else {
                let bytes = self.reconstruct(items, key)?;
                check(store, &id, kind, bytes.as_slice())?;
            }
        }
        Ok(())
    }
}
