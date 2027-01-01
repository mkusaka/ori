//! Rebuild one tip, absorbing complete older layers without repacking their members.
use super::{
    Context, Error, FileMode, HashKind, HashSet, Id, ObjectStore, Old, Pack, Path, PathBuf, Result, Stamp, Write,
    bitmap, fs, plain, prune_packed,
};
use crate::effects::bitmap::Sidecar;
use crate::multi_pack_index::{pack_name, read_reverse};
use fori_core::Lock;
use fori_odb::PackIndex;
use std::collections::HashMap;
use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt;

pub(super) struct Tip<H: HashKind> {
    chain: PathBuf,
    prior: Stamp,
    bases: HashSet<OsString>,
    base_rows: Vec<usize>,
    preferred: Option<OsString>,
    pub(super) missing_preference: bool,
    pub(super) append_only: bool,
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
    pub(super) fn bases(&self) -> &HashSet<OsString> {
        &self.bases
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
        let mut external = HashMap::new();
        for line in bytes.split_inclusive(|&b| b == b'\n') {
            let sum = Id::<H>::parse(line.strip_suffix(b"\n").ok_or_else(changed)?)?;
            names.push(sum);
            let path = layers.join(format!("multi-pack-index-{sum}.midx"));
            proof.pin(path.clone())?.ok_or_else(changed)?;
            let bitmap = proof.pin(path.with_extension("bitmap"))?;
            let reverse = proof.pin(path.with_extension("rev"))?;
            if let Some(stamp) = reverse {
                external.insert(sum, (path.with_extension("rev"), stamp));
            } else if bitmap.is_none() {
                proof.obsolete.push(path);
            }
        }
        let mut ends = Vec::new();
        let tip = *names.last().ok_or_else(changed)?;
        let mut external_only = false;
        let indexed = store.multi_pack_rollup(
            root,
            tip,
            |sum, len| {
                let Some((path, stamp)) = external.get(&sum) else { return Ok(None) };
                external_only = true;
                read_reverse(path, *stamp, len)
            },
            |sum, rows, packs, slot| ends.push((sum, rows, packs, slot)),
        )?;
        if !names.iter().copied().eq(ends.iter().map(|e| e.0)) {
            return Err(changed());
        }
        let (_, tip_rows, tip_packs, _) = ends.pop().ok_or_else(changed)?;
        let append_only = tip_packs < threshold as usize;
        let mut bases = HashSet::new();
        let mut base_rows = Vec::new();
        let mut preferred = None;
        let mut missing_preference = false;
        let mut remaining = indexed.as_slice();
        for (_, rows, count, slot) in ends {
            let (layer, rest) = remaining.split_at_checked(count).ok_or_else(changed)?;
            remaining = rest;
            bases.extend(layer.iter().map(|p| pack_name(p).to_owned()));
            base_rows.push(rows);
            // Git absorbs newest to oldest; the oldest preference wins.
            let Some(slot) = slot else {
                missing_preference = true;
                continue;
            };
            let path = layer.get(slot).ok_or_else(changed)?;
            preferred.get_or_insert_with(|| pack_name(path).to_owned());
        }
        let members = prune_packed::midx_catalogs::<H>(&dir)?;
        // All paths are in one directory. A checksum may have several names,
        // but each physical name must occur exactly once across the chain.
        let unique = indexed.iter().map(|p| pack_name(p)).collect::<HashSet<_>>();
        if indexed.len() != members.len()
            || unique.len() != members.len()
            || members.iter().any(|p| !unique.contains(pack_name(&p.path)) || fori_odb::temporary_pack(&p.path))
        {
            return Err(Error::unsupported("incomplete or below-threshold MIDX tip"));
        }
        // Geometry only considers standard names. Do not authorize a new
        // alias layout if one copy would be invisible to the split.
        let mut sums = HashSet::new();
        if members.iter().any(|p| !sums.insert(p.catalog.checksum())) {
            if bases.len() > 1
                || members.iter().any(|p| {
                    p.path.file_stem().and_then(|s| prune_packed::standard_hash(s.as_bytes()))
                        != Some(p.catalog.checksum().hex().as_str().as_bytes())
                })
            {
                return Err(Error::unsupported("nonstandard MIDX rollup aliases"));
            }
            // An aliased base requires a verified embedded permutation.
            if (missing_preference || external_only)
                && let Some(base) = members.iter().find(|p| bases.contains(pack_name(&p.path)))
                && members.iter().any(|p| p.path != base.path && p.catalog.checksum() == base.catalog.checksum())
            {
                return Err(Error::unsupported("ambiguous MIDX base preference"));
            }
        }
        if append_only {
            // With every physical pack indexed and the tip below threshold,
            // no donor contributes weight. Git can still absorb a tiny tip
            // when integer division makes its compaction threshold zero.
            let factor = ctx.repo.config.integer("repack.midxsplitfactor", 2)? as usize;
            // Every remaining layer must also stand alone: even an idle
            // append can require merging adjacent historical layers.
            let newer = base_rows.iter().copied().skip(1).chain(std::iter::once(tip_rows));
            if tip_rows < factor || base_rows.iter().zip(newer).any(|(older, rows)| rows >= older / factor) {
                return Err(Error::unsupported("incremental MIDX layers require compaction"));
            }
            bases.extend(remaining.iter().map(|p| pack_name(p).to_owned()));
        }
        Ok(Self {
            chain,
            prior,
            append_only,
            bases,
            base_rows,
            preferred,
            missing_preference,
            members,
            version: version as u8,
            maps: None,
            proof,
        })
    }

    pub(super) fn plan(
        &mut self,
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        old: &[Old<H>],
        ids: &[Id<H>],
        bitmap: bool,
    ) -> Result<()> {
        if self.append_only {
            if !old.is_empty() || !self.prior.matches(&self.chain) {
                return Err(changed());
            }
            return self.proof.check();
        }
        if old.len() < 2 {
            return Err(Error::unsupported("no incremental MIDX tip rollup"));
        }
        let count = self.members.len();
        let retired = old.iter().map(|o| (pack_name(&o.pack.path), o.pack.catalog.checksum())).collect::<HashSet<_>>();
        self.members.retain(|p| !retired.contains(&(pack_name(&p.path), p.catalog.checksum())));
        if self.members.len() + old.len() != count {
            return Err(changed());
        }
        // Git weighs the input packs, including copies shared across donors.
        let mut rows = old.iter().try_fold(0usize, |n, p| n.checked_add(p.pack.catalog.count()).ok_or_else(changed))?;
        if self.bases.len() == 1 {
            // Preserve existing loose-heavy rollups until we can retain an unabsorbed prefix.
            rows = rows.max(ids.len());
        }
        for p in &mut self.members {
            if !self.bases.contains(pack_name(&p.path)) {
                rows = rows.checked_add(p.catalog.count()).ok_or_else(changed)?;
            }
            for ext in ["pack", "idx", "rev", "keep", "mtimes", "promisor", "bitmap"] {
                self.proof.pin(p.path.with_extension(ext))?;
            }
            p.verify()?;
        }
        let factor = ctx.repo.config.integer("repack.midxsplitfactor", 2)? as usize;
        for &n in self.base_rows.iter().rev() {
            if rows < n / factor {
                return Err(Error::unsupported("MIDX tip requires an unabsorbed base"));
            }
            rows = rows.checked_add(n).ok_or_else(changed)?;
        }
        if bitmap {
            let all = super::midx_members(&self.members, ids)?;
            self.maps = Some(
                bitmap::Bitmaps::for_plan(ctx, store, &all, &self.members)?
                    .ok_or_else(|| Error::unsupported("incomplete MIDX bitmap closure"))?,
            );
        }
        self.proof.check()
    }

    pub(super) fn publish(mut self, ctx: &Context<'_>, old: &[Old<H>], packs: &[Pack<H>]) -> Result<Published> {
        let first = packs.first().ok_or_else(changed)?;
        let expected = self.members.len() + packs.len();
        for pack in packs {
            for ext in ["mtimes", "promisor"] {
                if self.proof.pin(pack.path.with_extension(ext))?.is_some() {
                    return Err(changed());
                }
            }
        }
        let root = &ctx.repo.layout.objects_dir;
        let flat = root.join("pack/multi-pack-index");
        let preferred = if let Some(base) = &self.preferred {
            self.members.iter().find(|p| pack_name(&p.path) == base).ok_or_else(changed)?
        } else {
            self.members.iter().max_by_key(|p| p.catalog.count()).unwrap_or(first)
        };
        let name = preferred.path.file_stem().ok_or_else(changed)?.as_bytes();
        let indexes = self.members.iter().chain(packs).map(|p| &p.catalog);
        let (bytes, order) = if self.maps.is_some() {
            PackIndex::encode_bitmapped_multi_pack_layer(indexes, self.version, name, &HashSet::new())?
        } else {
            // A preferred base also decides duplicate ownership without a bitmap.
            let owner = self.preferred.as_ref().map(|_| name);
            (PackIndex::encode_multi_pack_layer(indexes, self.version, owner, |_| false)?, Vec::new())
        };
        let sum = Id::<H>::from_bytes(&bytes[bytes.len() - H::LEN..]).ok_or_else(changed)?;
        let layer = self.chain.with_file_name(format!("multi-pack-index-{sum}.midx"));
        let maps = if self.maps.is_some() && Stamp::get(&layer.with_extension("bitmap"))?.is_some() {
            crate::multi_pack_index::layer_bitmap(layer.parent().ok_or_else(changed)?, sum, self.maps, &order, true)?
        } else {
            self.maps.map(|m| m.encode(sum, order.into_iter())).transpose()?
        };
        let sync = ctx.storage()?.fsync_pack_metadata.then_some(ctx.storage()?.fsync_method);
        let mut lock = Lock::take(&self.chain, FileMode::Normal)?;
        let _flat = Lock::take(&flat, FileMode::Normal)?.close()?;
        let check = || -> Result<()> {
            if !self.prior.matches(&self.chain)
                || Stamp::get(&flat)?.is_some()
                || packs.iter().any(|p| !p.verified_unchanged())
                || prune_packed::midx_catalogs::<H>(&root.join("pack"))?.len() != old.len() + expected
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
        // A split may reproduce every input pack. Verify the active layer
        // byte-for-byte below, but never retire it as a superseded generation.
        self.proof.obsolete.retain(|path| path != &layer);
        if self.proof.pin(layer.with_extension("rev"))?.is_some() {
            return Err(changed());
        }
        for (path, data) in [(layer.clone(), Some(bytes)), (layer.with_extension("bitmap"), maps)] {
            if let Some(data) = data {
                let adopted = Stamp::get(&path)?.is_some();
                if !adopted {
                    Sidecar::stage(&path, None, &data, sync)?.publish()?;
                }
                let stamp = self.proof.pin(path.clone())?.ok_or_else(changed)?;
                crate::multi_pack_index::verify_layer_file(&path, stamp, &data, sync.filter(|_| adopted))?;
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
        let actual = ctx.objects::<H>()?.visit_multi_pack_paths(root, |_, _| {})?;
        let names = actual.iter().map(|p| pack_name(p)).collect::<HashSet<_>>();
        if actual.len() != expected
            || names.len() != actual.len()
            || !self.members.iter().chain(packs).all(|p| names.contains(pack_name(&p.path)))
        {
            return Err(changed());
        }
        Ok(self.proof)
    }
}
