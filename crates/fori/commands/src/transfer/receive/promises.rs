//! An unfiltered fetch can reuse an unchanged file from an earlier filtered
//! tree. Unlike a new filtered pack, it may omit only *existing* promises.
use fori_core::{Error, HashKind, Id, ObjectKind, Reason, Result};
use fori_odb::{Connectivity, ObjectStore, PackIndex};
use std::{collections::HashSet, fs, io::ErrorKind};

pub(super) struct Promises<'a, H: HashKind, C> {
    store: &'a ObjectStore<H>,
    links: C,
    indexes: Option<Vec<PackIndex<H>>>,
    blobs: Option<HashSet<Id<H>>>,
}

impl<'a, H: HashKind, C> Promises<'a, H, C> {
    pub(super) fn new(store: &'a ObjectStore<H>, links: C) -> Self {
        Self { store, links, indexes: None, blobs: None }
    }

    fn indexes(&mut self) -> Result<&[PackIndex<H>]> {
        if let Some(ref indexes) = self.indexes {
            return Ok(indexes);
        }
        let mut indexes = Vec::new();
        for dir in self.store.dirs() {
            let packs = dir.join("pack");
            let entries = match fs::read_dir(&packs) {
                Ok(entries) => entries,
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(Error::io("read directory", packs, e)),
            };
            for entry in entries {
                let path = entry.map_err(|e| Error::io("read directory", &packs, e))?.path();
                if path.extension().is_none_or(|ext| ext != "promisor") {
                    continue;
                }
                let pack = path.with_extension("pack");
                if !pack.is_file() || !path.with_extension("idx").is_file() {
                    continue;
                }
                let index = crate::verify_pack::index::<H>(&pack)?;
                index.verify_checksum()?;
                indexes.push(index);
            }
        }
        Ok(self.indexes.insert(indexes))
    }

    /// A server's delta header alone is not authority to fetch an arbitrary object.
    pub(super) fn delta_bases(&mut self, ids: &mut dyn Iterator<Item = Id<H>>) -> Result<Vec<Id<H>>> {
        let mut pending = HashSet::new();
        for id in ids {
            pending.insert(id);
            if pending.len() > 50_000 {
                return Err(Error::unsupported("multiple lazy fetch batches"));
            }
        }
        let mut bases = Vec::new();
        let mut reader = self.store.reader();
        let mut bytes = Vec::new();
        for index in self.indexes()? {
            for row in 0..index.count() {
                if pending.is_empty() {
                    return Ok(bases);
                }
                let member = index.id(row)?;
                if reader.header(&member)?.0 == ObjectKind::Blob {
                    continue;
                }
                let kind = reader.read(&member, &mut bytes)?;
                crate::fsck::links::<H>(kind, &bytes, false, |child, _| {
                    if pending.remove(&child) {
                        bases.push(child);
                    }
                })?;
            }
        }
        Ok(bases)
    }

    pub(super) fn promised(&mut self, id: &Id<H>, kind: ObjectKind) -> Result<bool> {
        // A stored promisor commit or tree promises its outgoing links. A local ref
        // alone proves nothing; a missing blob needs an explicit edge from a promisor.
        if kind != ObjectKind::Blob {
            for index in self.indexes()? {
                if index.find(id)?.is_some() {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        if let Some(blobs) = &self.blobs {
            return Ok(blobs.contains(id));
        }
        let mut blobs = HashSet::new();
        let mut reader = self.store.reader();
        let mut bytes = Vec::new();
        for index in self.indexes()? {
            for row in 0..index.count() {
                let member = index.id(row)?;
                if !matches!(reader.header(&member)?.0, ObjectKind::Tree | ObjectKind::Tag) {
                    continue;
                }
                let kind = reader.read(&member, &mut bytes)?;
                crate::fsck::links::<H>(kind, &bytes, false, |child, expected| {
                    if expected == ObjectKind::Blob {
                        blobs.insert(child);
                    }
                })?;
            }
        }
        let found = blobs.contains(id);
        self.blobs = Some(blobs);
        Ok(found)
    }
}

impl<H: HashKind, C: Connectivity<H>> Connectivity<H> for Promises<'_, H, &mut C> {
    fn received(&mut self, id: Id<H>, kind: ObjectKind, body: Option<&[u8]>) {
        self.links.received(id, kind, body);
    }
    fn check(&mut self, id: &Id<H>, expected: ObjectKind) -> Result<()> {
        match self.links.check(id, expected) {
            Err(e)
                if expected == ObjectKind::Blob
                    && matches!(e.reason(), Reason::Missing(_))
                    && self.promised(id, expected)? =>
            {
                Ok(())
            }
            other => other,
        }
    }
    fn check_parent(&mut self, commit: &Id<H>, parent: &Id<H>) -> Result<()> {
        self.links.check_parent(commit, parent)
    }
}
