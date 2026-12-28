use super::{Batch, Connectivity, ReceiveOptions, ReceivedPack, Resolver, publish, scan, thin};
use crate::ObjectStore;
use fori_core::{Error, FileMode, HashKind, Result, TempFile};
use std::fs::File;
use std::io::{self, Read};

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
    pub(super) options: ReceiveOptions,
    store: &'a ObjectStore<H>,
}
pub struct Verified<'a, H: HashKind>(pub(super) Received<'a, H>);

impl<'a, H: HashKind> Received<'a, H> {
    pub fn verify(self, links: &mut impl Connectivity<H>) -> Result<Verified<'a, H>> {
        self.check(links, None)
    }
    /// A normal fetch always checks links and required tips, independently of fsckObjects.
    pub fn verify_tips(self, links: &mut impl Connectivity<H>, tips: &[fori_core::Id<H>]) -> Result<Verified<'a, H>> {
        self.check(links, Some(tips))
    }
    fn check(mut self, links: &mut impl Connectivity<H>, tips: Option<&[fori_core::Id<H>]>) -> Result<Verified<'a, H>> {
        let mut resolver = Resolver {
            file: self.source.file(),
            offsets: Default::default(),
            ids: Default::default(),
            cache: Default::default(),
            limit: self.store.options.delta_cache_bytes.unwrap_or(8 << 20),
        };
        let compression = self.options.compression.or(self.store.options.compression).unwrap_or(1);
        let items = &mut self.batch.items;
        let original = items.len();
        while !resolver.resolve(items, self.options.workers.unwrap_or(4))? {
            if !self.options.fix_thin || !resolver.append_base(self.store, items, compression)? {
                return Err(Error::corrupt("unresolved pack delta"));
            }
        }
        resolver.check_existing(self.store, items)?;
        if tips.is_some() || self.options.strict || self.options.fsck_objects {
            resolver.strict(items, links, &self.options, self.store, tips.is_some())?;
        }
        if let Some(tips) = tips {
            let mut local = self.store.reader();
            for tip in tips {
                if !resolver.ids.contains_key(tip) {
                    local.header(tip)?;
                }
            }
        }
        if original != items.len() {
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
    pub fn ids(&self) -> impl Iterator<Item = fori_core::Id<H>> + '_ {
        self.0.batch.items.iter().filter_map(|item| item.resolved.map(|(name, _)| name))
    }
    pub fn install(self) -> Result<ReceivedPack<H>> {
        let Received { source, batch, options, store } = self.0;
        let temp = match source {
            Source::Incoming(temp) => Some(temp),
            Source::Existing(_) => None,
        };
        publish::install(temp, batch, &store.root.join("pack"), &options, store.options.shared_repository)
    }
}
impl<H: HashKind> ObjectStore<H> {
    pub fn receive_file(&self, options: &ReceiveOptions) -> Result<Received<'_, H>> {
        if options.fix_thin {
            return Err(Error::invalid("--fix-thin requires --stdin"));
        }
        let path = options.pack_path.as_deref().ok_or_else(|| Error::invalid("missing pack path"))?;
        let file = File::open(path).map_err(|e| Error::io("open", path, e))?;
        let batch = scan(&file, io::sink(), false)?;
        Ok(Received { source: Source::Existing(file), batch, options: options.clone(), store: self })
    }
    pub fn receive(&self, input: impl Read, options: &ReceiveOptions) -> Result<Received<'_, H>> {
        if let Some(path) = &options.pack_path {
            match std::fs::symlink_metadata(path) {
                Ok(_) => return Err(Error::invalid("pack already exists")),
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(Error::io("stat", path, e)),
            }
        }
        if !(-1..=9).contains(&options.compression.or(self.options.compression).unwrap_or(1)) {
            return Err(Error::invalid("invalid pack compression"));
        }
        let mut temp = TempFile::new(&self.root.join("pack"), FileMode::ReadOnly)?;
        let batch = scan(input, &mut temp, options.pipe)?;
        Ok(Received { source: Source::Incoming(temp), batch, options: options.clone(), store: self })
    }
    pub fn index_file(&self, options: &ReceiveOptions) -> Result<ReceivedPack<H>> {
        self.receive_file(options)?.verify(&mut &*self)?.install()
    }
    pub fn receive_pack(&self, input: impl Read, options: &ReceiveOptions) -> Result<ReceivedPack<H>> {
        self.receive(input, options)?.verify(&mut &*self)?.install()
    }
}
