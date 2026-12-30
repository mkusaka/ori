use super::{objects, revision};
use crate::Context;
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_odb::ObjectStore;
use std::{collections::HashSet, ffi::OsString, os::unix::ffi::OsStrExt, sync::OnceLock};

// Only admit combinations supported by the bounded revision-input reader.
// Reject incompatible command-line modes and broken markers before stdin.
pub(super) fn preflight(ctx: &Context<'_>, args: &[OsString]) -> Result<()> {
    let mut stdin = false;
    for arg in args {
        match arg.as_bytes() {
            b"--stdin" if stdin => return Err(Error::invalid("duplicate --stdin")),
            b"--stdin" => stdin = true,
            b"--exclude-promisor-objects"
            | b"--objects"
            | b"--objects-edge"
            | b"--objects-edge-aggressive"
            | b"--quiet"
            | b"--count"
            | b"--children"
            | b"--parents"
            | b"--reverse"
            | b"--timestamp"
            | b"--topo-order"
            | b"--date-order"
            | b"--author-date-order"
            | b"--first-parent"
            | b"--not"
            | b"--all"
            | b"--branches"
            | b"--tags"
            | b"--remotes" => (),
            bytes if bytes.starts_with(b"-") => {
                return Err(Error::unsupported("modified promisor exclusion with stdin"));
            }
            _ => (),
        }
    }
    match ctx.repo.layout.format {
        fori_core::Format::Sha1 => super::connectivity::check_markers(ctx, &ctx.objects::<fori_core::Sha1>()?)?,
        fori_core::Format::Sha256 => super::connectivity::check_markers(ctx, &ctx.objects::<fori_core::Sha256>()?)?,
    };
    Ok(())
}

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

    pub(super) fn tips(
        &self,
        store: &ObjectStore<H>,
        revs: &mut Vec<&[u8]>,
        input: &std::ops::Range<usize>,
    ) -> Result<()> {
        let mut ignore = false;
        let mut kept = Vec::new();
        for (i, &arg) in revs.iter().enumerate() {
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
                if input.contains(&i) {
                    return Err(Error::invalid(format!("bad revision '{}'", String::from_utf8_lossy(arg))));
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
