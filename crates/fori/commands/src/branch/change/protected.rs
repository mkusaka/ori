use crate::{
    Context,
    worktree::{read, registrations},
};
use fori_core::{Error, HashKind, Result};
use fori_refs::{RefName, RefStore, Target};
use std::{
    collections::HashMap,
    ffi::OsStr,
    fs,
    io::ErrorKind,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::PathBuf,
};

type Occupant = (PathBuf, bool);

// One check phase only. Never reuse a discovery snapshot after taking the branch locks.
pub(super) struct Protected {
    root: Option<PathBuf>,
    owners: Vec<Occupant>,
    names: HashMap<Vec<u8>, usize>,
    files: HashMap<(u64, u64), usize>,
}

impl Protected {
    pub(super) fn read<H: HashKind>(ctx: &Context<'_>, store: &dyn RefStore<H>, moving: Option<&[u8]>) -> Result<Self> {
        let layout = &ctx.repo.layout;
        let mut uses = Self {
            root: (layout.ref_storage == fori_repo::RefStorage::Files).then(|| layout.ref_dirs().1.to_owned()),
            owners: Vec::new(),
            names: HashMap::new(),
            files: HashMap::new(),
        };
        for wt in registrations(ctx)? {
            if wt.bare && moving.is_none() {
                continue;
            }
            let bisect = wt.dir.join("BISECT_LOG");
            if bisect.try_exists().map_err(|e| Error::io("stat", &bisect, e))?
                && let Some(start) = read(&wt.dir.join("BISECT_START"))?
            {
                uses.owners.push((wt.root.clone(), true));
                uses.operation(&start)?;
            }
            uses.owners.push((wt.root, false));
            let head = RefName::new(&wt.head)?;
            // A rename retargets only worktrees with the exact source spelling.
            let retarget = moving.is_some()
                && matches!(store.read(head)?, Some(Target::Symbolic(s)) if Some(s.as_slice()) == moving);
            if !wt.bare && !retarget {
                uses.insert(store.resolve(head)?.name)?;
            }
            for file in ["rebase-merge/head-name", "rebase-apply/head-name", "rebase-merge/update-refs"] {
                if let Some(data) = read(&wt.dir.join(file))? {
                    for line in data.split(|&b| b == b'\n').filter(|s| !s.is_empty()) {
                        uses.operation(line)?;
                    }
                }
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

    // Use actual storage identities, not core.ignoreCase or the checkout's filesystem.
    fn identity(&self, name: &[u8]) -> Result<Option<(u64, u64)>> {
        let Some(root) = &self.root else { return Ok(None) };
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
        if let Some(id) = self.identity(&name)? {
            self.files.entry(id).or_insert(owner);
        }
        self.names.entry(name).or_insert(owner);
        Ok(())
    }

    pub(super) fn get(&self, name: &[u8]) -> Result<Option<Occupant>> {
        let exact = self.names.get(name);
        let alias = if self.files.is_empty() { None } else { self.identity(name)?.and_then(|id| self.files.get(&id)) };
        Ok(exact.into_iter().chain(alias).min().map(|&i| self.owners[i].clone()))
    }
}

pub(crate) fn in_use_batch<H: HashKind>(
    ctx: &Context<'_>,
    store: &dyn RefStore<H>,
    names: &[&[u8]],
) -> Result<Vec<Option<Occupant>>> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let uses = Protected::read(ctx, store, None)?;
    names.iter().map(|name| uses.get(name)).collect()
}
