//! Rebuild one tip, optionally absorbing a single-pack base into it.
use super::{
    Context, Error, FileMode, HashKind, HashSet, Id, ObjectStore, Old, Pack, Path, PathBuf, Result, Stamp, Write,
    bitmap, fs, plain, prune_packed,
};
use crate::effects::bitmap::Sidecar;
use fori_core::Lock;
use fori_odb::PackIndex;
use std::os::unix::ffi::OsStrExt;

pub(super) struct Tip<H: HashKind> {
    chain: PathBuf,
    prior: Stamp,
    base: Option<(Id<H>, usize)>,
    members: Vec<Pack<H>>,
    maps: Option<bitmap::Bitmaps>,
    version: u8,
    proof: Published,
}

pub(crate) struct Published {
    pub(super) stamp: Stamp,
    files: Vec<(PathBuf, Option<Stamp>)>,
    obsolete: Vec<PathBuf>,
}

fn changed() -> Error {
    Error::invalid("incremental MIDX inputs changed")
}

impl Published {
    fn pin(&mut self, path: PathBuf) -> Result<Option<Stamp>> {
        let stamp = Stamp::get(&path)?;
        self.files.push((path, stamp));
        Ok(stamp)
    }
    pub(super) fn check(&self) -> Result<()> {
        for (path, stamp) in &self.files {
            if Stamp::get(path)? != *stamp {
                return Err(changed());
            }
        }
        Ok(())
    }
    pub(super) fn cleanup(mut self, dir: &Path) -> Result<()> {
        // Never sweep detached layers or sidecars. Reacquire both locks and
        // retire only bare files named by the exact superseded generation.
        let chain = dir.join("multi-pack-index.d/multi-pack-index-chain");
        let flat = dir.join("multi-pack-index");
        let Ok(chain_lock) = Lock::take(&chain, FileMode::Normal) else { return Ok(()) };
        let Ok(flat_lock) = Lock::take(&flat, FileMode::Normal) else { return chain_lock.close().map(drop) };
        while let Some(path) = self.obsolete.pop() {
            if !self.stamp.matches(&chain) || Stamp::get(&flat)?.is_some() {
                break;
            }
            self.check()?;
            fs::remove_file(&path).map_err(|e| Error::io("retire MIDX layer", &path, e))?;
            self.files.retain(|(p, _)| *p != path);
        }
        // Finish retiring the superseded generation before reporting a delayed close error.
        flat_lock.close()?;
        chain_lock.close()?;
        Ok(())
    }
}

impl<H: HashKind> Tip<H> {
    pub(super) fn base(&self) -> Option<Id<H>> {
        self.base.map(|b| b.0)
    }

    pub(super) fn capture(ctx: &Context<'_>, store: &ObjectStore<H>) -> Result<Self> {
        let root = &ctx.repo.layout.objects_dir;
        let dir = root.join("pack");
        let layers = dir.join("multi-pack-index.d");
        let chain = layers.join("multi-pack-index-chain");
        let version = ctx.repo.config.integer("midx.version", 1)?;
        let threshold = ctx.repo.config.integer("repack.midxnewlayerthreshold", 8)?;
        if !matches!(version, 1 | 2)
            || store.dirs().nth(1).is_some()
            || !layers.symlink_metadata().is_ok_and(|m| m.is_dir())
            || Stamp::get(&dir.join("multi-pack-index"))?.is_some()
            || Stamp::get(&dir.join("multi-pack-index.lock"))?.is_some()
            || Stamp::get(&chain.with_extension("lock"))?.is_some()
        {
            return Err(Error::unsupported("incremental MIDX layout"));
        }
        let prior = Stamp::get(&chain)?.ok_or_else(changed)?;
        let bytes = fs::read(&chain).map_err(|e| Error::io("read", &chain, e))?;
        let mut proof = Published { stamp: prior, files: Vec::new(), obsolete: Vec::new() };
        let mut names = Vec::new();
        for line in bytes.split_inclusive(|&b| b == b'\n') {
            let sum = Id::<H>::parse(line.strip_suffix(b"\n").ok_or_else(changed)?)?;
            names.push(sum);
            let path = layers.join(format!("multi-pack-index-{sum}.midx"));
            proof.pin(path.clone())?.ok_or_else(changed)?;
            let bitmap = proof.pin(path.with_extension("bitmap"))?;
            let reverse = proof.pin(path.with_extension("rev"))?;
            if bitmap.is_none() && reverse.is_none() {
                proof.obsolete.push(path);
            }
        }
        let mut ends = Vec::new();
        let indexed = store.visit_multi_pack_base(root, None, None, |_, _| {}, |sum, rows| ends.push((sum, rows)))?;
        if !names.iter().copied().eq(ends.iter().map(|e| e.0)) {
            return Err(changed());
        }
        let base = match ends.as_slice() {
            [_] => None,
            [(sum, rows), _] => {
                let prefix = store.visit_multi_pack_base(root, Some(*sum), None, |_, _| {}, |_, _| {})?;
                let [id] = prefix.as_slice() else { return Err(Error::unsupported("ambiguous MIDX base preference")) };
                Some((*id, *rows))
            }
            _ => return Err(Error::unsupported("multi-base MIDX compaction")),
        };
        let members = prune_packed::midx_catalogs::<H>(&dir)?;
        let unique = indexed.iter().copied().collect::<HashSet<_>>();
        if indexed.len() != members.len()
            || unique.len() != members.len()
            || indexed.len() < threshold as usize + usize::from(base.is_some())
            || members.iter().any(|p| !unique.contains(&p.catalog.checksum()) || fori_odb::temporary_pack(&p.path))
        {
            return Err(Error::unsupported("incomplete or below-threshold MIDX tip"));
        }
        Ok(Self { chain, prior, base, members, version: version as u8, maps: None, proof })
    }

    pub(super) fn plan(
        &mut self,
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        old: &[Old<H>],
        ids: &[Id<H>],
        bitmap: bool,
    ) -> Result<()> {
        if old.len() < 2 {
            return Err(Error::unsupported("no incremental MIDX tip rollup"));
        }
        let count = self.members.len();
        self.members.retain(|p| {
            !old.iter().any(|o| o.pack.path == p.path && o.pack.catalog.checksum() == p.catalog.checksum())
        });
        if self.members.len() + old.len() != count {
            return Err(changed());
        }
        let mut rows = ids.len();
        let base = self.base();
        for p in &mut self.members {
            if base != Some(p.catalog.checksum()) {
                rows = rows.checked_add(p.catalog.count()).ok_or_else(changed)?;
            }
            for ext in ["pack", "idx", "rev", "keep", "mtimes", "promisor", "bitmap"] {
                self.proof.pin(p.path.with_extension(ext))?;
            }
            p.verify()?;
        }
        let factor = ctx.repo.config.integer("repack.midxsplitfactor", 2)? as usize;
        if self.base.is_some_and(|(_, n)| rows < n / factor) {
            return Err(Error::unsupported("MIDX tip requires an unabsorbed base"));
        }
        if bitmap {
            let all = super::midx_members(&self.members, ids)?;
            self.maps = Some(
                bitmap::Bitmaps::for_midx(ctx, store, &all, &self.members, None)?
                    .ok_or_else(|| Error::unsupported("incomplete MIDX bitmap closure"))?,
            );
        }
        self.proof.check()
    }

    pub(super) fn publish(mut self, ctx: &Context<'_>, old: &[Old<H>], packs: &[Pack<H>]) -> Result<Published> {
        let [new] = packs else { return Err(changed()) };
        let root = &ctx.repo.layout.objects_dir;
        let flat = root.join("pack/multi-pack-index");
        let preferred = self
            .members
            .iter()
            .max_by_key(|p| (Some(p.catalog.checksum()) == self.base(), p.catalog.count()))
            .unwrap_or(new);
        let indexes = self.members.iter().chain(packs).map(|p| &p.catalog);
        let (bytes, order) = if self.maps.is_some() {
            let name = preferred.path.file_stem().ok_or_else(changed)?.as_bytes();
            PackIndex::encode_bitmapped_multi_pack_layer(indexes, self.version, name, &HashSet::new())?
        } else {
            (PackIndex::encode_multi_pack_layer(indexes, self.version, None, |_| false)?, Vec::new())
        };
        let sum = Id::<H>::from_bytes(&bytes[bytes.len() - H::LEN..]).ok_or_else(changed)?;
        let layer = self.chain.with_file_name(format!("multi-pack-index-{sum}.midx"));
        let maps = self.maps.map(|m| m.encode(sum, order.into_iter())).transpose()?;
        let sync = ctx.storage()?.fsync_pack_metadata.then_some(ctx.storage()?.fsync_method);
        let mut lock = Lock::take(&self.chain, FileMode::Normal)?;
        let _flat = Lock::take(&flat, FileMode::Normal)?.close()?;
        let check = || -> Result<()> {
            if !self.prior.matches(&self.chain)
                || Stamp::get(&flat)?.is_some()
                || !new.verified_unchanged()
                || Stamp::get(&new.path.with_extension("mtimes"))?.is_some()
                || prune_packed::midx_catalogs::<H>(&root.join("pack"))?.len() != old.len() + self.members.len() + 1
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
        self.proof.check()?;
        if self.proof.obsolete.contains(&layer) || self.proof.pin(layer.with_extension("rev"))?.is_some() {
            return Err(changed());
        }
        for (path, data) in [(layer.clone(), Some(bytes)), (layer.with_extension("bitmap"), maps)] {
            if let Some(data) = data {
                if Stamp::get(&path)?.is_none() {
                    Sidecar::stage(&path, None, &data, sync)?.publish()?;
                }
                self.proof.pin(path.clone())?.ok_or_else(changed)?;
                if fs::read(&path).map_err(|e| Error::io("read", &path, e))? != data {
                    return Err(changed());
                }
            } else if self.proof.pin(path)?.is_some() {
                return Err(changed());
            }
        }
        writeln!(lock, "{sum}").map_err(|e| Error::io("write", &self.chain, e))?;
        if let Some(method) = sync {
            fori_core::fsync_with(lock.file(), method).map_err(|e| Error::io("sync", &self.chain, e))?;
        }
        let staged = lock.file().metadata().map_err(|e| Error::io("stat", &self.chain, e))?;
        check()?;
        self.proof.check()?;
        lock.commit()?;
        self.proof.stamp = Stamp::get(&self.chain)?.filter(|s| s.published_from(&staged)).ok_or_else(changed)?;
        let actual = ctx.objects::<H>()?.visit_multi_pack_index(root, |_, _| {})?;
        if actual.len() != self.members.len() + 1
            || !self.members.iter().chain(packs).all(|p| actual.contains(&p.catalog.checksum()))
        {
            return Err(changed());
        }
        Ok(self.proof)
    }
}
