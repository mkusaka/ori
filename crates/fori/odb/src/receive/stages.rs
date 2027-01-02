use super::{
    Batch, Connectivity, Entry, Progress, ReceiveOptions, ReceivePhase, ReceivedPack, Resolver, publish, scan_pages,
    thin,
};
use crate::{DEFAULT_DELTA_BASE_CACHE, ObjectStore, pack::Catalog};
use fori_core::{Error, FileMode, HashKind, Result, TempFile};
use std::fs::File;
use std::io::{self, Read};

fn too_large(limit: u64) -> Error {
    Error::invalid(format!("pack exceeds maximum allowed size ({limit} bytes)"))
}

pub(super) enum Source {
    Incoming(TempFile),
    Existing(File),
}
impl Source {
    pub(super) fn file(&self) -> &File {
        match self {
            Self::Incoming(temp) => temp.file(),
            Self::Existing(file) => file,
        }
    }
}

/// Only the private pack is writable. No index exists yet.
pub struct Received<'a, H: HashKind> {
    pub(super) source: Source,
    pub(super) batch: Batch<H>,
    pending: super::flight::Pending<H>,
    pub(super) options: ReceiveOptions,
    store: &'a ObjectStore<H>,
}
pub struct Verified<'a, H: HashKind>(pub(super) Received<'a, H>);

/// Keep the verified source available while selecting dependencies by ID.
pub struct VerifiedIds<'a, H: HashKind> {
    source: &'a Verified<'a, H>,
    items: std::slice::Iter<'a, super::Item<H>>,
}
impl<'a, H: HashKind> VerifiedIds<'a, H> {
    pub fn source(&self) -> &'a Verified<'a, H> {
        self.source
    }
}
impl<H: HashKind> Iterator for VerifiedIds<'_, H> {
    type Item = fori_core::Id<H>;
    fn next(&mut self) -> Option<Self::Item> {
        self.items.find_map(|item| item.resolved.map(|(id, _)| id))
    }
}

impl<H: HashKind> crate::Reader<'_, H> {
    /// Verify each physical pack independently, reusing the private duplicate catalog.
    pub fn fsck_pack(
        &mut self,
        pack: &std::path::Path,
        index: &crate::PackIndex<H>,
        loose: Option<&crate::LooseInventory>,
        mut found: impl FnMut(fori_core::Id<H>, fori_core::ObjectKind),
    ) -> Result<Option<Error>> {
        let indexes = self.fsck_indexes()?;
        let isolated = || Ok(!indexes.changed() && !self.store.fanout()?.contains(&true));
        if indexes.indexes.len() == 1
            && indexes.iter().any(|idx| idx.path == pack)
            && isolated().unwrap_or(false)
            && let Ok(report) = index.fsck_isolated(
                self.store.options.delta_cache_bytes.unwrap_or(DEFAULT_DELTA_BASE_CACHE),
                isolated,
                &mut found,
            )
        {
            return Ok(report);
        }
        // Damaged tables, multiple copies, and racing pack installs need the
        // physical scan and the usual collision and recovery diagnostics.
        let options = ReceiveOptions { pack_path: Some(pack.to_owned()), ..Default::default() };
        let received = self.store.receive_file(&options)?;
        received.inspect_with(indexes, false, loose, |verified, _, _| verified.fsck_index(index, found))
    }
}

struct InspectionLinks<'a, H: HashKind> {
    store: &'a ObjectStore<H>,
    indexes: Catalog<H>,
    external: bool,
}

impl<H: HashKind> Connectivity<H> for InspectionLinks<'_, H> {
    fn check(&mut self, id: &fori_core::Id<H>, expected: fori_core::ObjectKind) -> Result<()> {
        let (kind, _) = self.store.with_inspection_reader(&self.indexes, |reader| reader.stored_header(id))?;
        if kind != expected {
            return Err(Error::corrupt("wrong object type in pack link"));
        }
        self.external = true;
        Ok(())
    }
}

impl<'a, H: HashKind> Received<'a, H> {
    pub fn verify(self, links: &mut impl Connectivity<H>) -> Result<Verified<'a, H>> {
        self.verify_with_bases(links, None, |_| Ok(None))
    }
    /// A normal fetch always checks links and required tips, independently of fsckObjects.
    pub fn verify_tips(self, links: &mut impl Connectivity<H>, tips: &[fori_core::Id<H>]) -> Result<Verified<'a, H>> {
        self.verify_with_bases(links, Some(tips), |_| Ok(None))
    }
    /// An empty partial clone can establish connectivity by proving that
    /// every wanted tip is in this verified promisor pack.
    pub fn verify_promisor_clone(
        self,
        links: &mut impl Connectivity<H>,
        tips: &[fori_core::Id<H>],
    ) -> Result<Verified<'a, H>> {
        let mut checks = super::fsck::Checks::new(self.store);
        checks.promisor_tips = true;
        self.verify_inner(&mut checks, links, Some(tips), |_| Ok(None))
    }
    /// Offer unresolved REF_DELTA bases once, only after exhausting the pack and local store.
    pub fn verify_with_bases(
        self,
        links: &mut impl Connectivity<H>,
        tips: Option<&[fori_core::Id<H>]>,
        recover: impl FnOnce(&mut dyn Iterator<Item = fori_core::Id<H>>) -> Result<Option<ObjectStore<H>>>,
    ) -> Result<Verified<'a, H>> {
        let mut checks = super::fsck::Checks::new(self.store);
        self.verify_inner(&mut checks, links, tips, recover)
    }

    /// Direct index-pack reports missing .gitmodules after installation. Unlike
    /// inspection, it must check collisions against the full writable catalog.
    pub fn verify_for_index(
        self,
        links: &mut impl Connectivity<H>,
        has_promisor: impl Fn() -> Result<bool>,
    ) -> Result<(Verified<'a, H>, Vec<fori_core::Id<H>>)> {
        let mut checks = super::fsck::Checks::new(self.store);
        checks.index_pack_promisor = Some(&has_promisor);
        let verified = self.verify_inner(&mut checks, links, None, |_| Ok(None))?;
        Ok((verified, checks.missing_modules))
    }

    /// Read-only pack inspection may skip structurally unusable duplicate packs.
    /// Keep the receipt borrowed: publication requires normal verification.
    /// The reporting callback may run before a queued external blob check fails.
    /// Only the final result indicates success.
    pub fn inspect<T>(
        self,
        connected: bool,
        report: impl FnOnce(&Verified<'a, H>, bool, &[fori_core::Id<H>]) -> Result<T>,
    ) -> Result<T> {
        let indexes = self.store.inspection_indexes()?;
        self.inspect_with(indexes, connected, None, report)
    }

    fn inspect_with<T>(
        self,
        indexes: Catalog<H>,
        connected: bool,
        loose: Option<&crate::LooseInventory>,
        report: impl FnOnce(&Verified<'a, H>, bool, &[fori_core::Id<H>]) -> Result<T>,
    ) -> Result<T> {
        let mut links = InspectionLinks { store: self.store, indexes: indexes.clone(), external: false };
        let mut checks = super::fsck::Checks::new(self.store);
        checks.inspection = Some(&indexes);
        checks.loose_inventory = loose;
        let verified = self.verify_inner(&mut checks, &mut links, connected.then_some(&[]), |_| Ok(None))?;
        let output = report(&verified, links.external, &checks.missing_modules)?;
        checks.queued?;
        Ok(output)
    }

    fn verify_inner(
        mut self,
        checks: &mut super::fsck::Checks<'_, H>,
        links: &mut impl Connectivity<H>,
        tips: Option<&[fori_core::Id<H>]>,
        recover: impl FnOnce(&mut dyn Iterator<Item = fori_core::Id<H>>) -> Result<Option<ObjectStore<H>>>,
    ) -> Result<Verified<'a, H>> {
        let _verify = fori_core::trace::region("odb", "verify_received");
        let resolve = fori_core::trace::region("odb", "resolve_received");
        let mut progress = self.pending.finish()?.unwrap_or_else(|| {
            let mut progress = super::flight::Progress::default();
            progress.waiting.loose = self.batch.loose.clone();
            progress
        });
        if !progress.items.is_empty() {
            self.batch.items = progress.items;
        }
        let mut resolver = Resolver {
            file: self.source.file(),
            offsets: progress.offsets,
            ids: progress.ids,
            cache: progress.cache,
            limit: self.store.options.delta_cache_bytes.unwrap_or(DEFAULT_DELTA_BASE_CACHE),
        };
        let compression = self.options.compression.or(self.store.options.compression).unwrap_or(1);
        let items = &mut self.batch.items;
        let original = items.len();
        if let Some(report) = self.options.progress {
            let (mut total, mut resolved) = (0, 0);
            for item in items.iter().filter(|item| !matches!(item.entry, Entry::Whole(_))) {
                total += 1;
                resolved += u64::from(item.resolved.is_some());
            }
            if let Some(mut delta) = Progress::new(report, ReceivePhase::Resolving, total) {
                // Work already completed by the receipt worker contributes once.
                for done in 0..=resolved {
                    delta.update(done);
                }
                progress.waiting.progress = Some(delta);
            }
        }
        let mut recover = Some(recover);
        let mut refreshed = None;
        while !resolver.advance(items, self.options.workers.unwrap_or(4), &mut progress.waiting)? {
            let unresolved = || Error::corrupt("unresolved pack delta");
            if !self.options.fix_thin {
                return Err(unresolved());
            }
            if resolver.append_base(refreshed.as_ref().unwrap_or(self.store), items, compression)? {
                continue;
            }
            let recover = recover.take().ok_or_else(unresolved)?;
            let mut ids = items.iter().filter_map(|item| match item.entry {
                super::Entry::Ref(id) if item.resolved.is_none() && !resolver.ids.contains_key(&id) => Some(id),
                _ => None,
            });
            let store = recover(&mut ids)?.ok_or_else(unresolved)?;
            if !resolver.append_base(&store, items, compression)? {
                return Err(unresolved());
            }
            refreshed = Some(store);
        }
        if let Some(delta) = progress.waiting.progress.take() {
            delta.finish();
        }
        drop(resolve);
        let collisions = fori_core::trace::region("odb", "received_collisions");
        if resolver.ids.len() != items.len() {
            if self.options.strict {
                return Err(Error::corrupt("duplicate pack object"));
            }
            for key in 0..items.len() {
                let (id, kind) = items.get(key).and_then(|v| v.resolved).ok_or_else(super::invalid)?;
                let first = *resolver.ids.get(&id).ok_or_else(super::invalid)?;
                if first == key {
                    continue;
                }
                if items.get(first).and_then(|v| v.resolved) != Some((id, kind))
                    || resolver.reconstruct(items, first)? != resolver.reconstruct(items, key)?
                {
                    return Err(Error::corrupt("conflicting copies of pack object"));
                }
                items.get_mut(key).ok_or_else(super::invalid)?.redundant = true;
            }
        }
        let source = matches!(self.source, Source::Existing(_)).then_some(self.batch.checksum);
        // Like Git's thin repair, read and hash a local base, but do not
        // compare it back to the same store as if the peer supplied it.
        let compared = if self.options.retain_loose && self.options.promisor.is_none() && refreshed.is_none() {
            items.get(..original).ok_or_else(super::invalid)?
        } else {
            items.as_slice()
        };
        let mut local = resolver.check_existing(
            self.store,
            compared,
            source,
            self.options.promisor.is_some(),
            checks.inspection,
            checks.loose_inventory,
        )?;
        drop(collisions);
        // An empty collision catalog also proves that no outgoing tree
        // link can name a local object that needs promisor protection.
        checks.promisor_tips = checks.promisor_tips
            && self.options.promisor.is_some()
            && !self.options.strict
            && !self.options.fsck_objects
            && original == items.len()
            && local.is_empty()
            && {
                let _tips = fori_core::trace::region("odb", "promisor_tips");
                tips.is_some_and(|tips| tips.iter().all(|tip| resolver.ids.contains_key(tip)))
            };
        let check_links = tips.is_some() || self.options.promisor.is_some();
        if check_links || self.options.strict || self.options.fsck_objects {
            let _links = fori_core::trace::region("odb", "received_links");
            resolver.strict(items, links, &self.options, checks, check_links, &mut local)?;
        }
        if let Some(tips) = tips.filter(|_| !checks.promisor_tips) {
            let _tips = fori_core::trace::region("odb", "received_tips");
            let mut local = self.store.reader();
            for tip in tips {
                if !resolver.ids.contains_key(tip) {
                    local.stored_header(tip)?;
                }
            }
        }
        if original != items.len() {
            let _seal = fori_core::trace::region("odb", "seal_thin_pack");
            self.batch.checksum = thin::finish(self.source.file(), items)?;
        }
        drop(resolver);
        Ok(Verified(self))
    }
}
impl<H: HashKind> Verified<'_, H> {
    /// Only the incoming set, not objects already available in the repository.
    pub fn contains(&self, id: &fori_core::Id<H>) -> bool {
        self.0.batch.items.iter().any(|item| item.resolved.is_some_and(|(name, _)| name == *id))
    }
    pub fn ids(&self) -> VerifiedIds<'_, H> {
        VerifiedIds { source: self, items: self.0.batch.items.iter() }
    }

    pub(crate) fn visit_selected(
        &self,
        selected: &std::collections::BTreeMap<fori_core::Id<H>, fori_core::ObjectKind>,
        mut visit: impl FnMut(fori_core::Id<H>, fori_core::ObjectKind, &[u8]) -> Result<()>,
    ) -> Result<()> {
        let batch = &self.0.batch;
        let resolver = self.resolver()?;
        let mut remaining = selected.len();
        for (key, item) in batch.items.iter().enumerate() {
            let (id, kind) = item.resolved.ok_or_else(super::invalid)?;
            if item.redundant {
                continue;
            }
            let Some(expected) = selected.get(&id) else { continue };
            if *expected != kind {
                return Err(Error::corrupt("object link type mismatch"));
            }
            let data = resolver.reconstruct(&batch.items, key)?;
            if fori_core::hash_object(kind, &data)? != id {
                return Err(super::invalid());
            }
            visit(id, kind, &data)?;
            remaining = remaining.checked_sub(1).ok_or_else(super::invalid)?;
        }
        if remaining != 0 {
            return Err(super::invalid());
        }
        Ok(())
    }

    fn resolver(&self) -> Result<Resolver<'_, H>> {
        let Received { source, batch, store, .. } = &self.0;
        let mut resolver = Resolver {
            file: source.file(),
            offsets: Default::default(),
            ids: Default::default(),
            cache: Default::default(),
            limit: store.options.delta_cache_bytes.unwrap_or(DEFAULT_DELTA_BASE_CACHE),
        };
        for (key, item) in batch.items.iter().enumerate() {
            let (id, _) = item.resolved.ok_or_else(super::invalid)?;
            resolver.offsets.insert(item.offset, key);
            if !item.redundant {
                resolver.ids.insert(id, key);
            }
        }
        Ok(resolver)
    }
    /// Publish small transfers as individual loose objects. Never retain a
    /// second copy of the incoming pack or publish a partially decoded set.
    pub fn install_loose(self) -> Result<Vec<u8>> {
        let _install = fori_core::trace::region("odb", "install_loose");
        let Received { batch, store, options, .. } = &self.0;
        if options.promisor.is_some() || options.keep.is_some() {
            return Err(Error::invalid("a pack marker requires packed installation"));
        }
        let stage = fori_core::trace::region("odb", "stage_loose");
        // Only an uncached delta needs the ID and offset tables again.
        let mut resolver = None;
        let mut whole = Vec::new();
        let mut loose = store.transaction();
        for (key, item) in batch.items.iter().enumerate() {
            let (id, kind) = item.resolved.ok_or_else(super::invalid)?;
            let decoded;
            let data = match batch.loose.as_ref().and_then(|slots| slots.get(key)).and_then(|slot| slot.get()) {
                Some(body) => body.as_slice(),
                None if matches!(item.entry, Entry::Whole(_)) => {
                    let region = super::Region { file: self.0.source.file(), pos: item.start, end: item.end };
                    crate::pack::inflate(region, item.size, &mut whole)?;
                    whole.as_slice()
                }
                None => {
                    let resolver = match &resolver {
                        Some(resolver) => resolver,
                        None => resolver.insert(self.resolver()?),
                    };
                    decoded = resolver.reconstruct(&batch.items, key)?;
                    decoded.as_slice()
                }
            };
            if loose.write(kind, data)? != id {
                return Err(super::invalid());
            }
        }
        drop(resolver);
        drop(stage);
        let _publish = fori_core::trace::region("odb", "publish_loose");
        let Received { source, batch, store, .. } = self.0;
        if let Source::Incoming(temp) = source {
            publish::discard_pack_draft(temp)?;
            // Removal changes the pack directory. Start the post-install walk
            // on its new snapshot instead of promoting the old index twice.
            store.forget_catalog()?;
        }
        loose.commit()?;
        Ok(batch.tail)
    }
    pub fn install(self) -> Result<ReceivedPack<H>> {
        let _install = fori_core::trace::region("odb", "install_pack");
        let Received { source, batch, options, store, .. } = self.0;
        let temp = match source {
            Source::Incoming(temp) => Some(temp),
            Source::Existing(_) => None,
        };
        publish::install(temp, batch, &store.root.join("pack"), &options, store.options.shared_repository)
    }
}
impl<H: HashKind> ObjectStore<H> {
    /// `unpack-objects -n` checks the container and compressed streams only.
    pub fn check_pack_stream(input: impl Read) -> Result<Vec<u8>> {
        Ok(scan_pages::<H>(input, io::sink(), true, None, false, None)?.tail)
    }
    pub fn receive_file(&self, options: &ReceiveOptions) -> Result<Received<'_, H>> {
        if options.fix_thin || options.promisor.is_some() {
            return Err(Error::invalid("thin or promisor pack requires --stdin"));
        }
        let path = options.pack_path.as_deref().ok_or_else(|| Error::invalid("missing pack path"))?;
        let (file, meta) = crate::open_pack_file(path).map_err(|e| Error::io("open", path, e))?;
        let limit = options.max_input_size;
        if limit != 0 && meta.len() > limit {
            return Err(too_large(limit));
        }
        let progress = options.progress.map(|report| (report, ReceivePhase::Indexing));
        let batch = scan_pages(&file, io::sink(), false, None, false, progress)?;
        Ok(Received {
            source: Source::Existing(file),
            batch,
            pending: Default::default(),
            options: options.clone(),
            store: self,
        })
    }
    pub(crate) fn pack_temp(&self) -> Result<TempFile> {
        let dir = self.root.join("pack");
        match TempFile::new(&dir, FileMode::ReadOnly) {
            Err(error) if error.is_not_found() => {
                // A freshly initialized repository can legitimately lack
                // objects/pack. Another receiver may be creating it too.
                match std::fs::create_dir(&dir) {
                    Ok(()) => crate::write::share_directory(&dir, self.options.shared_repository)?,
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
                    Err(e) => return Err(Error::io("create pack directory", dir, e)),
                }
                TempFile::new(&dir, FileMode::ReadOnly)
            }
            result => result,
        }
    }
    pub fn receive(&self, input: impl Read, options: &ReceiveOptions) -> Result<Received<'_, H>> {
        let _receive = fori_core::trace::region("odb", "scan_received");
        if options.promisor.is_some() && (options.pack_path.is_some() || options.output.is_some()) {
            return Err(Error::invalid("promisor packs require canonical names"));
        }
        if let Some(path) = &options.pack_path {
            match std::fs::symlink_metadata(path) {
                Ok(metadata) if options.adopt_identical && metadata.is_file() => (),
                Ok(_) => return Err(Error::invalid("pack already exists")),
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(Error::io("stat", path, e)),
            }
        }
        if !(-1..=9).contains(&options.compression.or(self.options.compression).unwrap_or(1)) {
            return Err(Error::invalid("invalid pack compression"));
        }
        let temp = self.pack_temp()?;
        let mut producer = super::flight::Producer::new(
            temp.file(),
            options.workers.unwrap_or(4),
            self.options.delta_cache_bytes.unwrap_or(DEFAULT_DELTA_BASE_CACHE),
        );
        let limit = options.max_input_size;
        let progress = options.progress.map(|report| (report, ReceivePhase::Receiving));
        let batch = if limit == 0 {
            scan_pages(input, temp.file(), options.pipe, Some(&mut producer), options.retain_loose, progress)?
        } else {
            // Read at most one byte past the boundary. Buffered protocol
            // bytes following the pack do not count against the limit.
            let mut bounded = input.take(limit.saturating_add(1));
            let result = scan_pages(
                &mut bounded,
                temp.file(),
                options.pipe,
                Some(&mut producer),
                options.retain_loose,
                progress,
            );
            if bounded.limit() == 0 && limit != u64::MAX && !matches!(&result, Ok(batch) if !batch.tail.is_empty()) {
                return Err(too_large(limit));
            }
            result?
        };
        let pending = producer.close();
        Ok(Received { source: Source::Incoming(temp), batch, pending, options: options.clone(), store: self })
    }
    pub fn index_file(&self, options: &ReceiveOptions) -> Result<ReceivedPack<H>> {
        self.receive_file(options)?.verify(&mut &*self)?.install()
    }
    /// Check the producer's close and retire its private input before publishing the received copy.
    pub fn receive_spooled_pack(&self, mut spool: TempFile, options: &ReceiveOptions) -> Result<ReceivedPack<H>> {
        publish::close_writer(&mut spool)?;
        let received = self.receive(spool.file(), options)?;
        spool.release_private()?;
        received.verify(&mut &*self)?.install()
    }
    pub fn receive_pack(&self, input: impl Read, options: &ReceiveOptions) -> Result<ReceivedPack<H>> {
        self.receive(input, options)?.verify(&mut &*self)?.install()
    }
}
