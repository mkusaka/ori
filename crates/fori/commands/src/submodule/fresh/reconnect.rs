//! Reuse the retained repository without consulting its old worktree or
//! running a clone. A missing target is fetched into private storage.
use super::{Context, Error, HashKind, Id, Parent, Path, Repository, Result, Stamp, revision, settings, stage, switch};
use crate::{
    effects::{claim::Claimed, gitlink},
    fetch::submodules::{PreparedUpdate, PublishedTarget, UpdateTarget, prepare_update},
    submodule::children::{self, identity},
};
use std::{ffi::OsString, io, path::PathBuf};

pub(super) struct Retained<H: HashKind> {
    head: fori_refs::Resolved<H>,
    inputs: Parent,
    alternates: Option<Box<Alternates>>,
    identity: (u64, u64),
    former: Option<Vec<u8>>,
    fetch: Option<Box<PreparedUpdate<H>>>,
}

// Keep the offline borrow graph fixed across reconnect. A clone can move its
// admin during publication, so only retained checkouts bind existing stores.
#[derive(PartialEq)]
struct Alternates {
    stamp: Stamp,
    stores: Option<Vec<(PathBuf, (u64, u64))>>,
}

impl Alternates {
    fn capture(admin: &Path, retained: bool) -> Result<Option<Box<Self>>> {
        let objects = admin.join("objects");
        let file = objects.join("info/alternates");
        let Some(stamp) = Stamp::get(&file)? else { return Ok(None) };
        let stores = if retained {
            // Relative entries can expand to full paths for every planned sibling.
            if stamp.len > 64 << 10 {
                return Err(Error::unsupported("large retained submodule alternates file"));
            }
            let mut dirs = Vec::new();
            crate::clone::inherited(&objects, &mut dirs)?;
            if dirs.len() > 64 {
                return Err(Error::unsupported("too many retained submodule alternates"));
            }
            let mut stores = Vec::with_capacity(dirs.len());
            for dir in dirs {
                let store = identity(&dir)?;
                if Stamp::get(&dir.join("info/alternates"))?.is_some() {
                    return Err(Error::unsupported("chained retained submodule alternates"));
                }
                stores.push((dir, store));
            }
            if Stamp::get(&file)? != Some(stamp) {
                return Err(Error::invalid("retained submodule alternates changed during discovery"));
            }
            Some(stores)
        } else {
            None
        };
        Ok(Some(Box::new(Self { stamp, stores })))
    }
}

// The two directories may move from private staging to their public names.
// Compare the original files at the new location, never adopt a public baseline.
#[derive(PartialEq)]
pub(crate) struct Checkout<H: HashKind> {
    location: children::Location,
    config: Option<Stamp>,
    private_config: Option<Stamp>,
    alternates: Option<Box<Alternates>>,
    head_file: Option<Stamp>,
    index: Option<Stamp>,
    head: fori_refs::Resolved<H>,
}

impl<H: HashKind> Checkout<H> {
    fn capture(repo: &Repository, retained: bool) -> Result<Self> {
        let layout = &repo.layout;
        let root = layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing submodule worktree"))?;
        let admin = &layout.git_dir;
        if layout.common_dir != *admin || root.join(".git") == *admin {
            return Err(Error::invalid("submodule gitdir changed before checkout"));
        }
        Ok(Self {
            location: children::Location::capture(repo)?,
            config: Stamp::get(&admin.join("config"))?,
            private_config: Stamp::get(&admin.join("config.worktree"))?,
            alternates: Alternates::capture(admin, retained)?,
            head_file: Stamp::get(&admin.join("HEAD"))?,
            index: Stamp::get(&layout.index_file)?,
            head: revision::head::<H>(layout)?,
        })
    }

    pub(crate) fn cloned(repo: &Repository) -> Result<Self> {
        let checkout = Self::capture(repo, false)?;
        if checkout.index.is_some() {
            return Err(Error::invalid("unexpected index in new submodule"));
        }
        Ok(checkout)
    }

    pub(super) fn check_admin(&self, admin: &Path) -> Result<()> {
        if self.location.admin != identity(admin)?
            || self.config != Stamp::get(&admin.join("config"))?
            || self.private_config != Stamp::get(&admin.join("config.worktree"))?
            || self.alternates.as_ref().map(|a| a.stamp) != Stamp::get(&admin.join("objects/info/alternates"))?
            || self.head_file != Stamp::get(&admin.join("HEAD"))?
            || self.index != Stamp::get(&admin.join("index"))?
        {
            return Err(Error::invalid("staged submodule changed during publication"));
        }
        Ok(())
    }

    // Reconnecting a staged admin creates a new worktree. Relativizing an
    // in-place clone changes only the pointer and its reciprocal setting.
    pub(crate) fn linked(mut self, previous: &Repository, repo: &Repository) -> Result<Self> {
        let root = repo.layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing submodule worktree"))?;
        if repo.config.get("core.worktree") != Some(&crate::rev_parse::relative(&repo.layout.git_dir, root))
            || !settings(&previous.config).eq(settings(&repo.config))
        {
            return Err(Error::invalid("submodule configuration changed during clone"));
        }
        let current = Self::cloned(repo)?;
        if previous.layout.worktree.is_none() {
            self.location.root = current.location.root;
        }
        self.location.gitfile = current.location.gitfile;
        self.config = current.config;
        if self != current {
            return Err(Error::invalid("submodule changed during clone"));
        }
        Ok(current)
    }

    pub(super) fn attached(
        self,
        repo: &Repository,
        target: Id<H>,
        branch: Option<&[u8]>,
    ) -> Result<children::Attachment<H>> {
        let name = match branch {
            Some(branch) => [b"refs/heads/".as_slice(), branch].concat(),
            None => self.head.name,
        };
        self.location.check_result(repo, target, &name)
    }

    pub(crate) fn check_result(&self, repo: &Repository, target: Id<H>) -> Result<()> {
        self.location.check_result(repo, target, b"HEAD").map(|_| ())
    }

    pub(crate) fn check(&self, repo: &Repository) -> Result<()> {
        let retained = self.alternates.as_ref().is_some_and(|a| a.stores.is_some());
        if *self != Self::capture(repo, retained)? {
            return Err(Error::invalid("submodule changed before checkout"));
        }
        let cwd = repo.layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing submodule worktree"))?;
        let inspect = |e| Error::io("inspect", cwd, e);
        for entry in std::fs::read_dir(cwd).map_err(inspect)? {
            if entry.map_err(inspect)?.file_name() != ".git" {
                return Err(Error::invalid("submodule destination changed before checkout"));
            }
        }
        Ok(())
    }
}

impl<H: HashKind> Retained<H> {
    pub(super) fn inspect(
        admin: &Path,
        dir: &Path,
        overrides: &[OsString],
        target: Id<H>,
        no_fetch: bool,
        recursive: bool,
        original: (&Path, &[u8]),
    ) -> Result<Self> {
        let identity = identity(admin)?;
        for name in ["worktrees", "config.lock", "index.lock", "HEAD.lock"] {
            let path = admin.join(name);
            match path.symlink_metadata() {
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(Error::io("inspect", &path, e)),
                Ok(_) => return Err(Error::unsupported("busy or shared retained submodule")),
            }
        }
        let alternates = Alternates::capture(admin, true)?;
        let config = admin.join("config");
        let before = Stamp::get(&config)?;
        let mut repo = Repository::discover_absorbed(admin, overrides)?;
        let expected = crate::rev_parse::relative(admin, dir);
        // A moved gitlink can retain the original name-based backpointer.
        // Never follow an arbitrary core.worktree or steal a live checkout.
        let former = if repo.config.get("core.worktree").is_some_and(|path| path != expected) {
            let old = super::mapping::directory(original.0, original.1)?;
            if repo.config.get("core.worktree") != Some(&crate::rev_parse::relative(admin, &old))
                || !old.symlink_metadata().is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
                || !admin.join("modules").symlink_metadata().is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
            {
                return Err(Error::unsupported("occupied or unverified previous submodule worktree"));
            }
            Some(original.1.to_vec())
        } else {
            None
        };
        if repo.layout.format != H::FORMAT
            || children::partial(&repo)
            || repo.config.boolean("core.bare", false)?
            || repo.config.all("core.worktree").count() > 1
            || repo.config.boolean("submodule.recurse", false)?
            || repo.config.boolean("core.sparsecheckout", false)?
            || repo.config.raw("core.hookspath").is_some()
            || admin.join("hooks/post-checkout").exists()
        {
            return Err(Error::unsupported("retained submodule layout or checkout policy"));
        }
        let mut inputs = Parent::configuration(&repo.layout)?;
        inputs.watch(repo.layout.index_file.clone())?;
        if repo.layout.git_dir != admin || repo.layout.common_dir != admin || Stamp::get(&config)? != before {
            return Err(Error::invalid("retained repository changed during discovery"));
        }
        let resolved = revision::head::<H>(&repo.layout)?;
        let head = resolved.id.ok_or_else(|| Error::unsupported("unborn retained submodule"))?;
        let scratch = Claimed::scratch(Some(original.0))?;
        repo.layout.worktree = Some(scratch.path().to_owned());
        let mut sink = io::sink();
        let mut child = children::context(repo, scratch.path().to_owned(), overrides, &mut sink);
        // The missing worktree says nothing about edits staged in the retained index.
        Self::check_index(&child, head)?;
        let fetch = if child.objects::<H>()?.contains(&target)? {
            None
        } else {
            if no_fetch {
                return Err(Error::unsupported("retained submodule requires fetch"));
            }
            // A relative URL must not be resolved against the scratch root.
            let remote = crate::transfer::config::fetch_remote(&child.repo.config, Some(&child.repo.layout), None)?;
            if !remote.url.starts_with(b"/") {
                return Err(Error::unsupported("non-absolute retained submodule remote"));
            }
            let pending = prepare_update(&child, UpdateTarget::Pinned(target))?;
            child.repo.layout.alternates.push(pending.objects().to_owned());
            Some(Box::new(pending))
        };
        let store = child.objects::<H>()?;
        if recursive {
            let tree = revision::tree(&store, target, &mut Vec::new())?;
            fori_diff::staged(
                &crate::stage::Store(&store),
                Some(tree),
                &fori_index::Image::empty(),
                fori_diff::Intent::Show,
                |change| {
                    if change.before.is_some_and(|entry| entry.mode == 0o160000) {
                        return Err(Error::unsupported("retained submodule with nested links"));
                    }
                    Ok(())
                },
            )?;
        }
        switch::check_submodule_update(&child, &store, head, target, true)?;
        inputs.check_files()?;
        let plan = Self { head: resolved, identity, inputs, alternates, fetch, former };
        plan.check_alternates(admin)?;
        Ok(plan)
    }

    fn check_alternates(&self, admin: &Path) -> Result<()> {
        if self.alternates != Alternates::capture(admin, true)? {
            return Err(Error::invalid("retained submodule alternates changed"));
        }
        Ok(())
    }

    fn check_index(child: &Context<'_>, head: Id<H>) -> Result<()> {
        let index = stage::Snapshot::<H>::read(&child.repo.layout.index_file)?;
        if index.metadata.is_none() {
            return Ok(());
        }
        // Recursive checkout leaves a disconnected child with an empty index
        // and a valid empty-tree cache. Do not treat it like staged deletions
        // or accept it if there are other index extensions to preserve.
        if index.index.is_empty()
            && let Some(cache) = index.index.extension(b"TREE")
            && index.index.as_bytes().len() == 12 + 8 + cache.len() + H::LEN
            && index.index.original_bytes() == index.index.as_bytes()
            && index.index.cache_tree()?.and_then(|tree| tree.valid)
                == Some((0, fori_core::hash_object::<H>(fori_core::ObjectKind::Tree, b"")?))
        {
            return index.index.verify_checksum();
        }
        for slot in index.index.slots() {
            let entry = index.index.entry(slot)?;
            if entry.stage != 0 || entry.flags.skip_worktree || entry.flags.assume_valid || entry.flags.intent_to_add {
                return Err(Error::unsupported("special retained submodule index"));
            }
        }
        let objects = child.objects::<H>()?;
        let tree = revision::tree(&objects, head, &mut Vec::new())?;
        fori_diff::staged(&stage::Store(&objects), Some(tree), &index.index, fori_diff::Intent::Show, |_| {
            Err(Error::unsupported("staged changes in retained submodule"))
        })
    }

    pub(super) fn open(
        &self,
        ctx: &Context<'_>,
        path: &[u8],
        admin: &Path,
    ) -> Result<(Repository, std::path::PathBuf)> {
        self.inputs.check_files()?;
        self.check_alternates(admin)?;
        let repo = Repository::discover_absorbed(admin, &ctx.overrides)?;
        if identity(admin)? != self.identity || revision::head::<H>(&repo.layout)? != self.head {
            return Err(Error::invalid("retained repository changed before checkout"));
        }
        let prior = super::mapping::directory(ctx.root()?, self.former.as_deref().unwrap_or(path))?;
        if self.former.is_some() && !prior.symlink_metadata().is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
            || repo.config.get("core.worktree").is_some_and(|p| p != crate::rev_parse::relative(admin, &prior))
        {
            return Err(Error::invalid("submodule worktree changed before reconnect"));
        }
        let dir = super::mapping::directory(ctx.root()?, path)?;
        if let Some(parent) = dir.parent()
            && !parent.exists()
        {
            crate::effects::bootstrap::directory(parent)?;
        }
        self.inputs.check_files()?;
        self.check_alternates(admin)?;
        let cwd = gitlink::reconnect(ctx, path, &repo)?;
        let previous = repo;
        let repo = Repository::discover_child(&cwd, &ctx.overrides)?;
        // During add the new name is not in .gitmodules yet. Compare the pinned admin directly.
        if repo.layout.git_dir != admin
            || repo.layout.common_dir != admin
            || repo.layout.worktree.as_ref() != Some(&cwd)
            || cwd.join(".git").is_symlink()
            || identity(admin)? != self.identity
            || repo.config.get("core.worktree") != Some(&crate::rev_parse::relative(admin, &cwd))
            || !settings(&previous.config).eq(settings(&repo.config))
            || revision::head::<H>(&repo.layout)? != self.head
        {
            return Err(Error::invalid("retained submodule changed during reconnect"));
        }
        self.check_alternates(admin)?;
        Ok((repo, cwd))
    }

    pub(super) fn checkout(&mut self, child: &Context<'_>) -> Result<Checkout<H>> {
        let checkout = Checkout::capture(&child.repo, true)?;
        self.inputs.registered(child)?;
        if checkout.head != self.head
            || checkout.location.admin != self.identity
            || checkout.alternates != self.alternates
        {
            return Err(Error::invalid("retained submodule changed before checkout"));
        }
        Ok(checkout)
    }

    pub(super) fn install(
        mut self,
        ctx: &mut Context<'_>,
        path: &[u8],
        admin: &Path,
        target: Id<H>,
        guard: &super::super::InitGuard<'_>,
    ) -> Result<()> {
        let (repo, cwd) = self.open(ctx, path, admin)?;
        let mut child = children::context(repo, cwd, &ctx.overrides, ctx.out);
        let checkout = self.checkout(&child)?;
        let verify = |repo: &Repository| {
            guard.check(&ctx.repo)?;
            checkout.check(repo)
        };
        verify(&child.repo)?;
        if let Some(fetch) = self.fetch {
            if let PublishedTarget::Mismatch(_) = fetch.publish(&mut child)? {
                return Err(Error::invalid("retained submodule fetch did not publish the prepared checkout"));
            }
            verify(&child.repo)?;
        }
        let hex = target.hex();
        if switch::checkout_reconnected(&mut child, switch::Reconnected::Detached(hex.as_bytes()), &verify)?
            != crate::ExitStatus::Success
        {
            return Err(Error::invalid("unable to checkout retained submodule"));
        }
        guard.check(&ctx.repo)?;
        checkout.check_result(&child.repo, target)
    }
}
