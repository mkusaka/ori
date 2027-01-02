use super::{Entry, Item, Region, Resolver, invalid, io_error};
use crate::{ObjectStore, write::compress};
use fori_core::{FileDigest, HashKind, Id, ObjectKind, Reason, Result};
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::FileExt;
use zlib_rs::Deflate;

fn encode(kind: ObjectKind, data: &[u8], level: i32) -> Result<(Vec<u8>, usize)> {
    use crate::produce::output::{header_bytes, type_code};
    let mut encoded = Vec::new();
    header_bytes(type_code(kind), data.len(), &mut encoded);
    let header_len = encoded.len();
    let mut z = Deflate::new(level, true, 15);
    if !data.is_empty() {
        compress(&mut z, data, &mut encoded)?;
    }
    compress(&mut z, &[], &mut encoded)?;
    Ok((encoded, header_len))
}
impl<H: HashKind> Resolver<'_, H> {
    // Resolve children before appending another base: a previously missing ID may now be local to the pack.
    pub(super) fn append_base(&self, store: &ObjectStore<H>, items: &mut Vec<Item<H>>, level: i32) -> Result<bool> {
        let mut data = Vec::new();
        for item in items.iter() {
            let Entry::Ref(id) = item.entry else { continue };
            if item.resolved.is_some() || self.ids.contains_key(&id) {
                continue;
            }
            let kind = match store.read(&id, &mut data) {
                Ok(kind) => kind,
                Err(e) if matches!(e.reason(), Reason::Missing(_)) => continue,
                Err(e) => return Err(e),
            };
            let (encoded, len) = encode(kind, &data, level)?;
            let offset = items.last().ok_or_else(invalid)?.end;
            let end = offset.checked_add(encoded.len() as u64).ok_or_else(invalid)?;
            self.file.write_all_at(&encoded, offset).map_err(io_error)?;
            items.push(Item {
                offset,
                start: offset + len as u64,
                end,
                size: data.len() as u64,
                work: data.len() as u64,
                crc: crc32fast::hash(&encoded),
                entry: Entry::Whole(kind),
                resolved: Some((id, kind)),
                redundant: false,
            });
            return Ok(true);
        }
        Ok(false)
    }
}
pub(super) fn finish<H: HashKind>(file: &File, items: &[Item<H>]) -> Result<Id<H>> {
    let count = u32::try_from(items.len()).map_err(|_| invalid())?;
    seal(file, count, items.last().ok_or_else(invalid)?.end)
}

pub(crate) fn seal<H: HashKind>(file: &File, count: u32, end: u64) -> Result<Id<H>> {
    file.write_all_at(&count.to_be_bytes(), 8).map_err(io_error)?;
    let mut region = Region { file, pos: 0, end };
    // On the heap: transfers run this deep into a possibly small stack.
    let mut buf = vec![0; 65536];
    let mut hash = H::File::default();
    while region.pos < end {
        let n = region.read(&mut buf).map_err(io_error)?;
        if n == 0 {
            return Err(invalid());
        }
        hash.update(&buf[..n]);
    }
    let id = hash.finish();
    file.write_all_at(id.as_bytes(), end).map_err(io_error)?;
    Ok(id)
}
