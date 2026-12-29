//! A submodule update fetches first, then checks out. Keep downloaded
//! objects private until the caller has checked every selected checkout.
use super::{
    Context, Error, HashKind, Id, ObjectStore, Options, Pending, RefName, Request, Result, config, effects, transfer,
};
use crate::fetch::Spec;
use std::path::{Path, PathBuf};

pub(crate) enum UpdateTarget<H: HashKind> {
    Remote { remote: Vec<u8>, branch: Vec<u8> },
    Pinned(Id<H>),
}

pub(crate) struct PreparedUpdate<H: HashKind> {
    pending: Pending<H>,
    admin: PathBuf,
    target: Id<H>,
}

impl<H: HashKind> PreparedUpdate<H> {
    pub(crate) fn target(&self) -> Id<H> {
        self.target
    }
    pub(crate) fn objects(&self) -> &Path {
        self.pending.scratch.path()
    }
    pub(crate) fn publish(self, child: &mut Context<'_>) -> Result<()> {
        if child.repo.layout.git_dir != self.admin
            || child.repo.layout.alternates.iter().any(|dir| dir == self.objects())
        {
            return Err(Error::invalid("submodule fetch destination changed or still uses staged alternates"));
        }
        let mut out = Vec::new();
        self.pending.publish(child, &mut out)?;
        child.out.write_all(&out).map_err(crate::output_error)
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
    let configured = remote.field(cfg, b".fetch")?.into_iter().map(Spec::fetch).collect::<Result<Vec<_>>>()?;
    let opts = Options { default_mode: Some(super::super::configured(child, None)?), ..Default::default() };
    let observed = transfer::updates::tracking(&*effects::refs::store::<H>(child)?, &[], &configured)?;
    let request = Request { action: b"fetch", opts, remote: &remote, specs: Vec::new(), configured, observed };
    let endpoint = fori_net::endpoint::Endpoint::parse(&remote.url).map_err(|e| Error::invalid(e.to_string()))?;
    if !transfer::allowed(cfg, endpoint.protocol(), false)? {
        return Err(Error::invalid("transport not allowed for submodule update"));
    }
    let peer = transfer::open_remote(cfg, &child.cwd, &remote)?;
    let pending = super::prepare(child, request, peer, wants, Some(remote.name), 0)?
        .ok_or_else(|| Error::invalid("submodule fetch rejected"))?;
    let target = match target {
        UpdateTarget::Pinned(id) => id,
        UpdateTarget::Remote { remote, branch } => {
            let name = [b"refs/remotes/".as_slice(), &remote, b"/", &branch].concat();
            let refs = effects::refs::store::<H>(child)?;
            let existing = refs.resolve(RefName::qualified(&name)?)?;
            let tracking = if branch == b"HEAD" && existing.name == name && existing.id.is_none() {
                let head = pending
                    .head
                    .as_deref()
                    .and_then(|h| h.strip_prefix(b"refs/heads/"))
                    .ok_or_else(|| Error::invalid("missing remote submodule HEAD"))?;
                [b"refs/remotes/".as_slice(), &remote, b"/", head].concat()
            } else {
                existing.name
            };
            pending
                .rows
                .iter()
                .find(|row| row.dest.as_deref() == Some(tracking.as_slice()))
                .map(|r| r.new)
                .or(existing.id)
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
    Ok(PreparedUpdate { pending, admin: layout.git_dir.clone(), target })
}
