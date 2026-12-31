//! A submodule update fetches first, then checks out. Keep downloaded
//! objects private until the caller has checked every selected checkout.
use super::{
    Context, Error, HashKind, Id, ObjectStore, Options, Pending, RefName, Request, Result, config, effects, transfer,
};
use crate::fetch::explicit_spec;
use std::path::{Path, PathBuf};

pub(crate) enum UpdateTarget<H: HashKind> {
    Remote { remote: Vec<u8>, branch: Vec<u8> },
    Pinned(Id<H>),
}

/// A mismatched tip was not preflighted and cannot be checked out.
#[must_use]
pub(crate) enum PublishedTarget<H: HashKind> {
    Prepared,
    Mismatch(Option<Id<H>>),
}

pub(crate) struct PreparedUpdate<H: HashKind> {
    pending: Pending<H>,
    admin: PathBuf,
    remote_head: Option<Vec<u8>>,
    target: Id<H>,
}

impl<H: HashKind> PreparedUpdate<H> {
    pub(crate) fn target(&self) -> Id<H> {
        self.target
    }
    pub(crate) fn objects(&self) -> &Path {
        self.pending.scratch.path()
    }
    pub(crate) fn publish(self, child: &mut Context<'_>) -> Result<PublishedTarget<H>> {
        if child.repo.layout.git_dir != self.admin
            || child.repo.layout.alternates.iter().any(|dir| dir == self.objects())
        {
            return Err(Error::invalid("submodule fetch destination changed or still uses staged alternates"));
        }
        let mut out = Vec::new();
        let status = self.pending.publish(child, &mut out)?;
        child.out.write_all(&out).map_err(crate::output_error)?;
        if status != crate::ExitStatus::Success {
            return Err(Error::invalid("submodule fetch failed"));
        }
        // Updating the tracking symref is best effort for fetch, but a
        // checkout must never use a predicted update that did not happen.
        if let Some(name) = self.remote_head {
            let actual = effects::refs::store::<H>(child)?.resolve(RefName::qualified(&name)?)?.id;
            if actual != Some(self.target) {
                return Ok(PublishedTarget::Mismatch(actual));
            }
        }
        Ok(PublishedTarget::Prepared)
    }
}

pub(crate) fn prepare_update<H: HashKind>(child: &Context<'_>, target: UpdateTarget<H>) -> Result<PreparedUpdate<H>> {
    let cfg = &child.repo.config;
    let layout = &child.repo.layout;
    if layout.common_dir != layout.git_dir
        || layout.worktree.is_none()
        || cfg.boolean("fetch.prune", false)?
        || cfg.boolean("fetch.writecommitgraph", false)?
        || crate::submodule::children::partial(&child.repo)
    {
        return Err(Error::unsupported("submodule update fetch policy"));
    }
    let (requested, wants) = match &target {
        UpdateTarget::Remote { remote, .. } => (Some(remote.as_slice()), Vec::new()),
        UpdateTarget::Pinned(id) => (None, vec![*id]),
    };
    let remote = config::fetch_remote(cfg, Some(layout), requested)?;
    if !config::names(cfg).contains(remote.name) {
        return Err(Error::invalid("missing configured submodule remote"));
    }
    let configured = remote.field(cfg, b".fetch")?.into_iter().map(explicit_spec::<H>).collect::<Result<Vec<_>>>()?;
    let mut opts = Options::default();
    opts.configure(cfg)?;
    let observed = transfer::updates::fetch_tracking(&*effects::refs::store::<H>(child)?, &[], &configured, opts.tags)?;
    let follow = opts.follow_head::<H>(child, &remote, &[], &configured)?;
    let request = Request { action: b"fetch", opts, remote: &remote, specs: Vec::new(), configured, observed, follow };
    let endpoint = fori_net::endpoint::Endpoint::parse(&remote.url).map_err(|e| Error::invalid(e.to_string()))?;
    if !transfer::allowed(cfg, endpoint.protocol(), false)? {
        return Err(Error::invalid("transport not allowed for submodule update"));
    }
    let peer = transfer::open_remote(cfg, &child.cwd, &remote)?;
    let pending = super::prepare(child, request, peer, wants, Some(remote.name), 0, None)?
        .ok_or_else(|| Error::invalid("submodule fetch rejected"))?;
    let mut remote_head = None;
    let target = match target {
        UpdateTarget::Pinned(id) => id,
        UpdateTarget::Remote { remote, branch } => {
            let name = [b"refs/remotes/".as_slice(), &remote, b"/", &branch].concat();
            let refs = effects::refs::store::<H>(child)?;
            let existing = refs.resolve(RefName::qualified(&name)?)?;
            let mut tracking = existing.name;
            let mut current = existing.id;
            if branch == b"HEAD"
                && let Some((policy, head)) = &pending.head
                && (matches!(policy, super::RemoteHead::Replace { .. }) || tracking == name && current.is_none())
                && let Some(short) = head.strip_prefix(b"refs/heads/")
            {
                tracking = [b"refs/remotes/".as_slice(), &remote, b"/", short].concat();
                current = refs.resolve(RefName::qualified(&tracking)?)?.id;
            }
            if branch == b"HEAD" {
                remote_head = Some(name);
            }
            pending
                .rows
                .iter()
                .find(|row| row.dest.as_deref() == Some(tracking.as_slice()))
                .map(|r| r.new)
                .or(current)
                .ok_or_else(|| Error::invalid("missing submodule remote branch"))?
        }
    };
    let mut alternates = layout.alternates.clone();
    alternates.insert(0, layout.objects_dir.clone());
    let store =
        ObjectStore::open(pending.scratch.path(), &fori_odb::StoreOptions { alternates, ..Default::default() })?;
    if store.header(&target)?.0 != fori_core::ObjectKind::Commit {
        return Err(Error::invalid("submodule update target is not a commit"));
    }
    Ok(PreparedUpdate { pending, admin: layout.git_dir.clone(), remote_head, target })
}
