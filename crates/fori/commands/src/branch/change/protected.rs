use crate::{
    Context,
    worktree::{read, registrations, stable_registrations},
};
use fori_core::{Error, HashKind, Result};
use fori_refs::{RefName, RefStore, Target};
use std::{
    collections::HashMap,
    ffi::OsStr,
    fs,
    io::ErrorKind,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

type Occupant = (PathBuf, bool);

// A force update follows symbolic refs. Neither an equal terminal ID nor an
// unchanged first hop proves that we are still updating the same branch.
#[derive(PartialEq)]
pub(super) struct Reset<H: HashKind> {
    chain: Vec<Vec<u8>>,
    tip: Option<fori_core::Id<H>>,
}

impl<H: HashKind> Reset<H> {
    pub(super) fn read(
        ctx: &Context<'_>,
        store: &dyn RefStore<H>,
        name: RefName<'_>,
        first: Target<H>,
        selector: bool,
    ) -> Result<Self> {
        let reset = Self::follow(store, name, first, selector)?;
        let occupied = Protected::read(ctx, store, None)?;
        for slot in &reset.chain {
            if let Some((path, _)) = occupied.get(slot)? {
                let short = slot.strip_prefix(b"refs/heads/").unwrap_or(slot);
                return Err(Error::invalid(format!(
                    "cannot force update the branch '{}' used by worktree at '{}'",
                    String::from_utf8_lossy(short),
                    path.display()
                )));
            }
        }
        Ok(reset)
    }

    pub(super) fn follow(store: &dyn RefStore<H>, name: RefName<'_>, first: Target<H>, selector: bool) -> Result<Self> {
        let mut chain = vec![name.as_bytes().to_vec()];
        let resolved = fori_refs::Resolved::follow(name, Some(first), |next| {
            if selector && !next.as_bytes().starts_with(b"refs/heads/") {
                return Err(Error::unsupported("branch selector reset outside refs/heads"));
            }
            chain.push(next.as_bytes().to_vec());
            store.read(next)
        })?;
        Ok(Self { chain, tip: resolved.id })
    }

    pub(super) fn dangling(&self) -> bool {
        self.tip.is_none()
    }
}

// One check phase only. Never reuse a discovery snapshot after taking the branch locks.
pub(super) struct Protected {
    root: Option<PathBuf>,
    owners: Vec<Occupant>,
    names: HashMap<Vec<u8>, usize>,
    files: HashMap<(u64, u64), usize>,
}

impl Protected {
    pub(super) fn read<H: HashKind>(ctx: &Context<'_>, store: &dyn RefStore<H>, moving: Option<&[u8]>) -> Result<Self> {
        Self::collect(ctx, store, moving, false)
    }

    fn collect<H: HashKind>(
        ctx: &Context<'_>,
        store: &dyn RefStore<H>,
        moving: Option<&[u8]>,
        finishing_rebase: bool,
    ) -> Result<Self> {
        crate::fsck::retry_root_scan(&ctx.repo.layout, || Self::collect_once(ctx, store, moving, finishing_rebase))
    }

    fn collect_once<H: HashKind>(
        ctx: &Context<'_>,
        store: &dyn RefStore<H>,
        moving: Option<&[u8]>,
        finishing_rebase: bool,
    ) -> Result<Self> {
        let layout = &ctx.repo.layout;
        let mut uses = Self {
            root: (layout.ref_storage == fori_repo::RefStorage::Files).then(|| layout.ref_dirs().1.to_owned()),
            owners: Vec::new(),
            names: HashMap::new(),
            files: HashMap::new(),
        };
        for wt in stable_registrations(ctx)? {
            if wt.bare && moving.is_none() {
                continue;
            }
            let changed = || Error::invalid("worktree changed during branch check");
            let generation =
                (!wt.is_main()).then(|| crate::fsck::worktree_id(&wt.dir)?.ok_or_else(changed)).transpose()?;
            let bisect = wt.dir.join("BISECT_LOG");
            if bisect.try_exists().map_err(|e| Error::io("stat", &bisect, e))?
                && let Some(start) = read(&wt.dir.join("BISECT_START"))?
            {
                uses.owners.push((wt.root.clone(), true));
                uses.operation(&start)?;
            }
            let head = RefName::new(&wt.head)?;
            // A rename retargets only worktrees with the exact source spelling.
            let retarget = moving.is_some()
                && matches!(store.read(head)?, Some(Target::Symbolic(s)) if Some(s.as_slice()) == moving);
            let name = if !wt.bare && !retarget {
                Some(
                    wt.resolve_head(store)?.ok_or_else(|| Error::invalid("worktree changed during branch check"))?.name,
                )
            } else {
                None
            };
            uses.owners.push((wt.root, false));
            if let Some(name) = name {
                uses.insert(name)?;
            }
            for file in ["rebase-merge/head-name", "rebase-apply/head-name", "rebase-merge/update-refs"] {
                if finishing_rebase && wt.dir == layout.git_dir && file == "rebase-merge/update-refs" {
                    continue;
                }
                if let Some(data) = read(&wt.dir.join(file))? {
                    for line in data.split(|&b| b == b'\n').filter(|s| !s.is_empty()) {
                        uses.operation(line)?;
                    }
                }
            }
            if generation.is_some() && crate::fsck::worktree_id(&wt.dir)? != generation {
                return Err(changed());
            }
        }
        Ok(uses)
    }

    fn operation(&mut self, name: &[u8]) -> Result<()> {
        if name.starts_with(b"refs/") {
            self.insert(name.to_vec())?;
        }
        self.insert([b"refs/heads/".as_slice(), name].concat())
    }

    // Git allows creating the branch of an existing unborn checkout. Only
    // guard checkouts of this slot; an unrelated worktree can move freely.
    pub(super) fn unborn<H: HashKind>(
        ctx: &Context<'_>,
        store: &dyn RefStore<H>,
        name: &[u8],
    ) -> Result<Vec<(PathBuf, PathBuf)>> {
        let layout = &ctx.repo.layout;
        let root = (layout.ref_storage == fori_repo::RefStorage::Files).then(|| layout.ref_dirs().1);
        let mut owners = Vec::new();
        for wt in registrations(ctx)? {
            if wt.bare {
                continue;
            }
            let Some(head) = wt.resolve_head(store)? else { continue };
            if head.id.is_some() {
                continue;
            }
            if head.name != name {
                let Some(id) = Self::identity(root, &head.name)? else { continue };
                if Self::identity(root, name)? != Some(id) {
                    continue;
                }
            }
            owners.push((wt.dir, wt.root));
        }
        Ok(owners)
    }

    // Use actual storage identities, not core.ignoreCase or the checkout's filesystem.
    fn identity(root: Option<&Path>, name: &[u8]) -> Result<Option<(u64, u64)>> {
        let Some(root) = root else { return Ok(None) };
        if !name.starts_with(b"refs/heads/") || RefName::for_deletion(name).is_err() {
            return Ok(None);
        }
        let key = OsStr::from_bytes(name);
        let path = root.join(key);
        for candidate in [&path, &root.join("logs").join(key), &path.with_added_extension("lock")] {
            match fs::symlink_metadata(candidate) {
                Ok(m) if !m.is_dir() => return Ok(Some((m.dev(), m.ino()))),
                Ok(_) => (),
                Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => (),
                Err(e) => return Err(Error::io("inspect branch alias", candidate, e)),
            }
        }
        Ok(None)
    }

    fn insert(&mut self, name: Vec<u8>) -> Result<()> {
        let owner = self.owners.len() - 1;
        if let Some(id) = Self::identity(self.root.as_deref(), &name)? {
            self.files.entry(id).or_insert(owner);
        }
        self.names.entry(name).or_insert(owner);
        Ok(())
    }

    pub(super) fn get(&self, name: &[u8]) -> Result<Option<Occupant>> {
        let exact = self.names.get(name);
        let alias = if self.files.is_empty() {
            None
        } else {
            Self::identity(self.root.as_deref(), name)?.and_then(|id| self.files.get(&id))
        };
        Ok(exact.into_iter().chain(alias).min().map(|&i| self.owners[i].clone()))
    }
}

pub(crate) fn in_use_batch<H: HashKind>(
    ctx: &Context<'_>,
    store: &dyn RefStore<H>,
    names: &[&[u8]],
) -> Result<Vec<Option<Occupant>>> {
    occupied(ctx, store, names, false)
}

/// Ignore only the reservations this rebase is about to publish.
pub(crate) fn in_use_rebase_batch<H: HashKind>(
    ctx: &Context<'_>,
    store: &dyn RefStore<H>,
    names: &[&[u8]],
) -> Result<Vec<Option<Occupant>>> {
    occupied(ctx, store, names, true)
}

fn occupied<H: HashKind>(
    ctx: &Context<'_>,
    store: &dyn RefStore<H>,
    names: &[&[u8]],
    finishing_rebase: bool,
) -> Result<Vec<Option<Occupant>>> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let uses = Protected::collect(ctx, store, None, finishing_rebase)?;
    names.iter().map(|name| uses.get(name)).collect()
}
