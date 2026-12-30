//! Keep links from an incoming filtered pack separate from existing promises.
use fori_core::{Error, HashKind, Id, ObjectKind, Reason, Result};
use fori_odb::{Connectivity, ObjectStore, PackIndex};
use std::{collections::HashSet, fs, io::ErrorKind};

pub(super) enum LocalMode {
    Borrowed { filtered: bool },
    Plumbing { omitted: Option<ObjectKind> },
}

// index-pack's repack_local_links starts at stored edges leaving the incoming
// pack, not at all advertised alternate tips. The receiver resolves internal
// edges itself and checks the type of every external edge through this hook.
pub(super) struct LocalLinks<'a, H: HashKind, C> {
    links: &'a mut C,
    mode: LocalMode,
    tag: bool,
    roots: std::collections::BTreeSet<Id<H>>,
}

impl<H: HashKind, C: Connectivity<H>> Connectivity<H> for LocalLinks<'_, H, C> {
    fn received(&mut self, _: Id<H>, kind: ObjectKind, _: Option<&[u8]>) {
        self.tag = kind == ObjectKind::Tag;
    }

    fn check(&mut self, id: &Id<H>, expected: ObjectKind) -> Result<()> {
        match self.links.check(id, expected) {
            Ok(()) => {
                // index-pack protects tag targets but not direct tree-to-blob links.
                if matches!(self.mode, LocalMode::Borrowed { .. }) || self.tag || expected != ObjectKind::Blob {
                    self.roots.insert(*id);
                }
                Ok(())
            }
            Err(e) if matches!(e.reason(), Reason::Missing(_)) => match self.mode {
                LocalMode::Borrowed { filtered: false } => Err(Error::corrupt("missing object in unfiltered clone")),
                LocalMode::Borrowed { filtered: true } => Err(e),
                LocalMode::Plumbing { omitted } if omitted == Some(expected) => Ok(()),
                // The ODB normally allows absent blobs for any promisor pack.
                LocalMode::Plumbing { .. } => Err(Error::corrupt(format!("did not receive expected object {id}"))),
            },
            Err(e) => Err(e),
        }
    }
}

impl<'a, H: HashKind, C> LocalLinks<'a, H, C> {
    pub(super) fn new(links: &'a mut C, mode: LocalMode) -> Self {
        Self { links, mode, tag: false, roots: Default::default() }
    }

    pub(super) fn repack(
        self,
        options: &super::Options<'_, '_>,
        store: &ObjectStore<H>,
        verified: &fori_odb::Verified<'_, H>,
    ) -> Result<()> {
        if self.roots.is_empty() {
            return Ok(());
        }
        if matches!(self.mode, LocalMode::Plumbing { .. }) {
            let protection = crate::index_pack::protect_links(
                store,
                verified.ids(),
                self.roots.into_iter().collect(),
                &options.receive,
                options.config.boolean("core.multipackindex", true)?,
            )?;
            options.pack_guards.borrow_mut().extend(protection.and_then(|pack| pack.guard));
            return Ok(());
        }
        // A borrowed subtree must be complete, even if an incoming tree
        // independently promises one of the same blobs.
        let mut seen = verified.ids().collect();
        let mut history = fori_history::History::new(store, Default::default());
        let roots = self.roots.into_iter().collect::<Vec<_>>();
        let ids = crate::pack_objects::closure_with_hints(
            store,
            &mut history,
            &roots,
            &mut seen,
            Some(&mut Default::default()),
        )?;
        let storage = options.ctx.storage()?;
        let config = options.config;
        let tuning = fori_odb::PackOptions {
            window: usize::try_from(config.integer("pack.window", 10)?.max(0))
                .map_err(|_| Error::invalid("pack.window"))?,
            window_memory: usize::try_from(config.integer("pack.windowmemory", 0)?)
                .map_err(|_| Error::invalid("pack.windowMemory"))?,
            depth: usize::try_from(config.integer("pack.depth", 50)?).map_err(|_| Error::invalid("pack.depth"))?,
            compression: storage.pack_compression,
            threads: storage.pack_threads.unwrap_or(0),
            preserve_order: true,
            ..Default::default()
        };
        let source = &options.receive;
        let receive = fori_odb::ReceiveOptions {
            keep: source.keep.clone(),
            promisor: Some(Vec::new()),
            fsync_method: source.fsync_method,
            fsync_pack: source.fsync_pack,
            fsync_index: source.fsync_index,
            no_reverse_index: source.no_reverse_index,
            index_v1: source.index_v1,
            ..Default::default()
        };
        let pack = store.install_repack(&ids, &tuning, &receive)?;
        options.pack_guards.borrow_mut().extend(pack.guard);
        Ok(())
    }
}

// An unfiltered fetch may omit only existing promises, such as unchanged
// files referenced by an earlier filtered tree.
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
