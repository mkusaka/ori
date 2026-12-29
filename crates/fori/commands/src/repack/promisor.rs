//! Repack physical promisor members only. Their links may be deliberately absent.
use super::{Old, Pack, ReplacementProof, Stamp, catalogs, receive_options, split};
use crate::Context;
use fori_core::{Error, HashKind, Id, Result};
use fori_odb::{ObjectStore, PackOptions};
use std::collections::HashSet;
use std::path::Path;

pub(super) struct Batch<H: HashKind> {
    sources: Vec<(Old<H>, Stamp)>,
    ids: Vec<Id<H>>,
}

// Neither index format can keep pointing at a retired source. The ordinary
// geometric writer does not have a plan for replacing marked MIDX entries.
pub(super) fn standalone(dir: &Path) -> Result<bool> {
    for name in [
        "multi-pack-index",
        "multi-pack-index.lock",
        "multi-pack-index.d/multi-pack-index-chain",
        "multi-pack-index.d/multi-pack-index-chain.lock",
    ] {
        if Stamp::get(&dir.join(name))?.is_some() {
            return Ok(false);
        }
    }
    Ok(true)
}

fn eligible(path: &Path) -> Result<bool> {
    for suffix in ["keep", "mtimes", "bitmap"] {
        if Stamp::get(&path.with_extension(suffix))?.is_some() {
            return Ok(false);
        }
    }
    Ok(true)
}

impl<H: HashKind> Batch<H> {
    pub(super) fn plan(packs: Vec<Pack<H>>, factor: Option<usize>) -> Result<Option<Self>> {
        let mut sources = Vec::new();
        for pack in packs {
            if let Some(marker) = Stamp::get(&pack.path.with_extension("promisor"))?
                && eligible(&pack.path)?
            {
                sources.push((Old::for_expiry(pack)?, marker));
            }
        }
        if let Some(factor) = factor {
            sources.sort_by_key(|(old, _)| old.pack.catalog.count());
            let weights = sources.iter().map(|(old, _)| old.pack.catalog.count()).collect::<Vec<_>>();
            sources.truncate(split(&weights, factor)?);
        }
        if sources.len() < 2 {
            return Ok(None);
        }
        let mut ids = HashSet::new();
        for (old, _) in &mut sources {
            old.pack.verify()?;
            old.pack.mark(&mut ids)?;
        }
        if ids.is_empty() {
            return Ok(None);
        }
        let mut ids: Vec<_> = ids.into_iter().collect();
        ids.sort_unstable();
        Ok(Some(Self { sources, ids }))
    }

    pub(super) fn check(&self) -> Result<()> {
        for (old, marker) in &self.sources {
            let path = &old.pack.path;
            if !old.pack.verified_unchanged() || !marker.matches(&path.with_extension("promisor")) || !eligible(path)? {
                return Err(Error::invalid("promisor pack changed during repack"));
            }
        }
        Ok(())
    }

    pub(super) fn compact(self, ctx: &Context<'_>, store: &ObjectStore<H>, pack: &PackOptions) -> Result<()> {
        self.check()?;
        let dir = ctx.repo.layout.objects_dir.join("pack");
        if !standalone(&dir)? {
            return Err(Error::invalid("promisor pack index changed during repack"));
        }
        let mut options = receive_options(ctx)?;
        options.promisor = Some(Vec::new());
        let inputs = self.sources.iter().map(|(old, _)| &old.pack.catalog).collect::<Vec<_>>();
        let receipt = store.install_repack_from(&self.ids, pack, &options, &inputs)?;
        let missing = || Error::invalid("missing protected promisor replacement");
        let path = dir.join(format!("pack-{}.pack", receipt.checksum));
        if !receipt.protected_promisor(&path) {
            return Err(missing());
        }
        let mut replacement = catalogs::<H>(&dir)?.into_iter().find(|p| p.path == path).ok_or_else(missing)?;
        replacement.verify_output(&receipt)?;
        if replacement.catalog.count() != self.ids.len() {
            return Err(missing());
        }
        for (row, expected) in self.ids.iter().enumerate() {
            if replacement.catalog.id(row)? != *expected {
                return Err(Error::corrupt("promisor replacement membership changed"));
            }
        }
        for (old, source_marker) in self.sources {
            old.retire(ReplacementProof::Promisor { replacement: &replacement, receipt: &receipt, source_marker })?;
        }
        Ok(())
    }
}
