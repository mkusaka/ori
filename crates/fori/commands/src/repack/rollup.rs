//! A single fully selected tip has no inherited offsets or surviving members.
use super::{
    Context, Error, FileMode, HashKind, Id, ObjectStore, Old, Pack, Path, PathBuf, Result, Stamp, Write, fs, plain,
    prune_packed,
};
use crate::effects::bitmap::Sidecar;
use fori_core::Lock;
use fori_odb::PackIndex;

pub(super) struct Tip {
    chain: PathBuf,
    prior: Stamp,
    layer: PathBuf,
    stamp: Stamp,
    version: u8,
}

fn changed() -> Error {
    Error::invalid("incremental MIDX inputs changed")
}

pub(super) fn bare_layer(path: &Path) -> Result<bool> {
    Ok(Stamp::get(&path.with_extension("bitmap"))?.is_none() && Stamp::get(&path.with_extension("rev"))?.is_none())
}

impl Tip {
    pub(super) fn capture<H: HashKind>(ctx: &Context<'_>, store: &ObjectStore<H>, old: &[Old<H>]) -> Result<Self> {
        let root = &ctx.repo.layout.objects_dir;
        let dir = root.join("pack");
        let layers = dir.join("multi-pack-index.d");
        let chain = layers.join("multi-pack-index-chain");
        let version = ctx.repo.config.integer("midx.version", 1)?;
        let threshold = ctx.repo.config.integer("repack.midxnewlayerthreshold", 8)?;
        if !matches!(version, 1 | 2)
            || !layers.symlink_metadata().is_ok_and(|m| m.is_dir())
            || Stamp::get(&dir.join("multi-pack-index"))?.is_some()
            || Stamp::get(&dir.join("multi-pack-index.lock"))?.is_some()
            || Stamp::get(&chain.with_extension("lock"))?.is_some()
            || old.len() < 2
            || old.len() < threshold as usize
            || prune_packed::midx_catalogs::<H>(&dir)?.len() != old.len()
        {
            return Err(Error::unsupported("incremental MIDX requires a complete tip rollup"));
        }
        let prior = Stamp::get(&chain)?.ok_or_else(changed)?;
        let bytes = fs::read(&chain).map_err(|e| Error::io("read", &chain, e))?;
        let sum = Id::<H>::parse(bytes.strip_suffix(b"\n").ok_or_else(changed)?)?;
        let layer = layers.join(format!("multi-pack-index-{sum}.midx"));
        let stamp = Stamp::get(&layer)?.ok_or_else(changed)?;
        let indexed = store.visit_multi_pack_index(root, |_, _| {})?;
        if !bare_layer(&layer)?
            || indexed.len() != old.len()
            || old
                .iter()
                .any(|p| !indexed.contains(&p.pack.catalog.checksum()) || fori_odb::temporary_pack(&p.pack.path))
        {
            return Err(Error::unsupported("partial or bitmapped MIDX rollup"));
        }
        Ok(Self { chain, prior, layer, stamp, version: version as u8 })
    }

    pub(super) fn publish<H: HashKind>(
        self,
        ctx: &Context<'_>,
        old: &[Old<H>],
        packs: &[Pack<H>],
        copies: &mut Vec<(PathBuf, Stamp)>,
    ) -> Result<Stamp> {
        let [new] = packs else { return Err(changed()) };
        let root = &ctx.repo.layout.objects_dir;
        let flat = root.join("pack/multi-pack-index");
        let bytes = PackIndex::encode_multi_pack_layer(std::iter::once(&new.catalog), self.version, None, |_| false)?;
        let sum = Id::<H>::from_bytes(&bytes[bytes.len() - H::LEN..]).ok_or_else(changed)?;
        let layer = self.chain.with_file_name(format!("multi-pack-index-{sum}.midx"));
        let sync = ctx.storage()?.fsync_pack_metadata.then_some(ctx.storage()?.fsync_method);
        let mut lock = Lock::take(&self.chain, FileMode::Normal)?;
        let _flat = Lock::take(&flat, FileMode::Normal)?;
        let check = || -> Result<()> {
            if !self.prior.matches(&self.chain)
                || !self.stamp.matches(&self.layer)
                || !bare_layer(&self.layer)?
                || !bare_layer(&layer)?
                || Stamp::get(&flat)?.is_some()
                || !new.verified_unchanged()
                || Stamp::get(&new.path.with_extension("mtimes"))?.is_some()
                || prune_packed::midx_catalogs::<H>(&root.join("pack"))?.len() != old.len() + 1
            {
                return Err(changed());
            }
            for p in old {
                let path = &p.pack.path;
                if !plain(path)
                    || !p.pack.source_unchanged()
                    || Stamp::get(&path.with_extension("mtimes"))?.is_some()
                    || Stamp::get(&path.with_extension("rev"))? != p.reverse
                {
                    return Err(changed());
                }
            }
            Ok(())
        };
        check()?;
        if Stamp::get(&layer)?.is_none() {
            Sidecar::stage(&layer, None, &bytes, sync)?.publish()?;
        }
        let stamp = Stamp::get(&layer)?.ok_or_else(changed)?;
        if fs::read(&layer).map_err(|e| Error::io("read", &layer, e))? != bytes {
            return Err(changed());
        }
        writeln!(lock, "{sum}").map_err(|e| Error::io("write", &self.chain, e))?;
        if let Some(method) = sync {
            fori_core::fsync_with(lock.file(), method).map_err(|e| Error::io("sync", &self.chain, e))?;
        }
        let staged = lock.file().metadata().map_err(|e| Error::io("stat", &self.chain, e))?;
        check()?;
        if !stamp.matches(&layer) {
            return Err(changed());
        }
        lock.commit()?;
        let published = Stamp::get(&self.chain)?.filter(|s| s.published_from(&staged)).ok_or_else(changed)?;
        if ctx.objects::<H>()?.visit_multi_pack_index(root, |_, _| {})? != [new.catalog.checksum()] {
            return Err(changed());
        }
        copies.push((layer, stamp));
        copies.push((self.layer, self.stamp));
        Ok(published)
    }
}
