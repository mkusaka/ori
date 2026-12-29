//! Read-only object-name translation. Neither direction trusts the index
//! alone: verify the stored bytes and the complete converted dependency graph.
use crate::ObjectStore;
use fori_core::{Error, HashKind, Id, ObjectKind, Result, hash_object};
use std::{
    collections::{BTreeMap, HashSet},
    fs, io,
};

pub struct CompatMap<'a, H: HashKind, C: HashKind> {
    store: &'a ObjectStore<H>,
    forward: BTreeMap<Id<H>, Id<C>>,
    reverse: BTreeMap<Id<C>, Id<H>>,
}

fn invalid() -> Error {
    Error::corrupt("invalid compatibility object mapping")
}

impl<'a, H: HashKind, C: HashKind> CompatMap<'a, H, C> {
    pub fn open(store: &'a ObjectStore<H>) -> Result<Self> {
        if H::FORMAT == C::FORMAT {
            return Err(invalid());
        }
        let mut map = Self { store, forward: BTreeMap::new(), reverse: BTreeMap::new() };
        for kind in [ObjectKind::Blob, ObjectKind::Tree] {
            map.insert(hash_object(kind, b"")?, hash_object(kind, b"")?)?;
        }
        for dir in store.dirs() {
            let path = dir.join("loose-object-idx");
            let data = match fs::read(&path) {
                Ok(data) => data,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(Error::io("read", path, e)),
            };
            let rows = data.strip_prefix(b"# loose-object-idx\n").ok_or_else(invalid)?;
            for row in rows.split_inclusive(|&b| b == b'\n') {
                let row = row.strip_suffix(b"\n").ok_or_else(invalid)?;
                let (left, right) = row.split_at_checked(2 * H::LEN).ok_or_else(invalid)?;
                map.insert(Id::parse(left)?, Id::parse(right.strip_prefix(b" ").ok_or_else(invalid)?)?)?;
            }
        }
        Ok(map)
    }

    fn insert(&mut self, id: Id<H>, other: Id<C>) -> Result<()> {
        if id.is_null()
            || other.is_null()
            || self.forward.insert(id, other).is_some_and(|old| old != other)
            || self.reverse.insert(other, id).is_some_and(|old| old != id)
        {
            return Err(invalid());
        }
        Ok(())
    }

    pub fn storage(&self, other: Id<C>) -> Result<Id<H>> {
        Ok(self.read(other)?.0)
    }

    pub fn read(&self, other: Id<C>) -> Result<(Id<H>, ObjectKind, Vec<u8>)> {
        let id = *self.reverse.get(&other).ok_or_else(invalid)?;
        let (_, kind, bytes) = self.convert(id)?;
        Ok((id, kind, bytes))
    }

    pub fn convert(&self, root: Id<H>) -> Result<(Id<C>, ObjectKind, Vec<u8>)> {
        let mut pending = vec![root];
        let mut seen = HashSet::new();
        let mut result = None;
        let mut data = Vec::new();
        while let Some(id) = pending.pop() {
            if !seen.insert(id) {
                continue;
            }
            let expected = *self.forward.get(&id).ok_or_else(invalid)?;
            let kind = self.store.read(&id, &mut data)?;
            let mut child = |id| {
                pending.push(id);
                self.forward.get(&id).copied().ok_or_else(invalid)
            };
            let mut out = Vec::new();
            match kind {
                ObjectKind::Blob => out = std::mem::take(&mut data),
                ObjectKind::Tree => {
                    let mut rest = data.as_slice();
                    while !rest.is_empty() {
                        let end = rest.iter().position(|&b| b == 0).ok_or_else(invalid)? + 1;
                        let (name, tail) = rest.split_at(end);
                        let (raw, tail) = tail.split_at_checked(H::LEN).ok_or_else(invalid)?;
                        out.extend_from_slice(name);
                        out.extend_from_slice(child(Id::from_bytes(raw).ok_or_else(invalid)?)?.as_bytes());
                        rest = tail;
                    }
                }
                ObjectKind::Commit | ObjectKind::Tag => {
                    let mut headers = true;
                    for line in data.split_inclusive(|&b| b == b'\n') {
                        headers &= line != b"\n";
                        if headers && (line.starts_with(b"gpgsig") || line.starts_with(b"mergetag "))
                            || kind == ObjectKind::Tag && line.starts_with(b"-----BEGIN ")
                        {
                            return Err(Error::unsupported("signed compatibility object"));
                        }
                        if headers
                            && let Some(prefix) =
                                [b"tree ".as_slice(), b"parent ", b"object "].into_iter().find(|p| line.starts_with(p))
                        {
                            let raw =
                                line.strip_prefix(prefix).and_then(|s| s.strip_suffix(b"\n")).ok_or_else(invalid)?;
                            out.extend_from_slice(prefix);
                            out.extend_from_slice(child(Id::parse(raw)?)?.hex().as_bytes());
                            out.push(b'\n');
                        } else {
                            out.extend_from_slice(line);
                        }
                    }
                }
            }
            if hash_object(kind, &out)? != expected {
                return Err(invalid());
            }
            if id == root {
                result = Some((expected, kind, out));
            }
        }
        result.ok_or_else(invalid)
    }
}
