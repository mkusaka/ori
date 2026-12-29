use super::{objects, revision};
use crate::Context;
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_odb::ObjectStore;
use std::{collections::HashSet, sync::OnceLock};

// Pack membership stops traversal even for a duplicate loose object. Direct
// links out of the pack only excuse missing objects, never the next generation.
pub(super) struct Boundary<H: HashKind> {
    packed: Vec<Id<H>>,
    configured: bool,
    links: OnceLock<HashSet<Id<H>>>,
}

impl<H: HashKind> Boundary<H> {
    pub(super) fn load(ctx: &Context<'_>, store: &ObjectStore<H>) -> Result<Self> {
        let mut packed = Vec::new();
        for pack in objects::packs(store, Some("promisor"))? {
            pack.verify_checksum()?;
            for i in 0..pack.count() {
                packed.push(pack.id(i)?);
            }
        }
        packed.sort_unstable();
        packed.dedup();
        Ok(Self { packed, configured: crate::fsck::has_promisor(ctx)?, links: OnceLock::new() })
    }

    pub(super) fn contains(&self, id: &Id<H>) -> bool {
        self.packed.binary_search(id).is_ok()
    }

    // Ordinary hits need only the indexes. Decode links once, on the first gap.
    pub(super) fn promised(&self, store: &ObjectStore<H>, id: &Id<H>) -> Result<bool> {
        if !self.configured {
            return Ok(false);
        }
        if self.links.get().is_none() {
            let mut links = HashSet::new();
            let mut buf = Vec::new();
            for &member in &self.packed {
                read_links(store, member, &mut buf, |child| {
                    links.insert(child);
                })?;
            }
            self.links.get_or_init(|| links);
        }
        Ok(self.links.get().is_some_and(|links| links.contains(id)))
    }

    pub(super) fn tips(&self, store: &ObjectStore<H>, revs: &mut Vec<&[u8]>) -> Result<()> {
        let mut ignore = false;
        let mut kept = Vec::new();
        for &arg in revs.iter() {
            if arg == b"--ignore-missing" {
                ignore = true;
                continue;
            }
            let name = arg.strip_prefix(b"^").unwrap_or(arg);
            let parents = name.strip_suffix(b"^@");
            if let Some(id) = Id::<H>::from_hex(parents.unwrap_or(name))
                && !objects::present(store, &id)?
            {
                if ignore || parents.is_some() && self.promised(store, &id)? {
                    continue;
                }
                if parents.is_some() {
                    return Err(Error::invalid(format!("bad object {id}")));
                }
                return Err(revision::unknown_argument(arg));
            }
            kept.push(arg);
        }
        *revs = kept;
        Ok(())
    }
}

pub(super) fn read_links<H: HashKind>(
    store: &ObjectStore<H>,
    id: Id<H>,
    buf: &mut Vec<u8>,
    mut visit: impl FnMut(Id<H>),
) -> Result<()> {
    if store.header(&id)?.0 != ObjectKind::Blob {
        let kind = store.read(&id, buf)?;
        crate::fsck::links::<H>(kind, buf, false, |child, _| visit(child))?;
    }
    Ok(())
}
