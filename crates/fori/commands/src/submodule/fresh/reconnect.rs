//! Reuse the retained repository without consulting its old worktree or
//! running a clone. A missing target is fetched into private storage.
use super::{Context, Error, HashKind, Id, Path, Repository, Result, revision, switch};
use crate::{
    effects::{claim::Claimed, gitlink},
    fetch::submodules::{PreparedUpdate, PublishedTarget, UpdateTarget, prepare_update},
    submodule::children,
};
use std::{ffi::OsString, io};

pub(super) struct Retained<H: HashKind> {
    head: Id<H>,
    identity: (u64, u64),
    former: Option<Vec<u8>>,
    fetch: Option<Box<PreparedUpdate<H>>>,
}

fn identity(admin: &Path) -> Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = admin.symlink_metadata().map_err(|e| Error::io("inspect", admin, e))?;
    Ok((meta.dev(), meta.ino()))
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
        for name in ["worktrees", "config.lock", "index.lock", "HEAD.lock", "objects/info/alternates"] {
            let path = admin.join(name);
            match path.symlink_metadata() {
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(Error::io("inspect", &path, e)),
                Ok(_) => return Err(Error::unsupported("busy or shared retained submodule")),
            }
        }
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
        let head =
            revision::head::<H>(&repo.layout)?.id.ok_or_else(|| Error::unsupported("unborn retained submodule"))?;
        let scratch = Claimed::scratch(Some(original.0))?;
        repo.layout.worktree = Some(scratch.path().to_owned());
        let mut sink = io::sink();
        let mut child = children::context(repo, scratch.path().to_owned(), overrides, &mut sink);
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
        Ok(Self { head, identity, fetch, former })
    }

    pub(super) fn open(
        &self,
        ctx: &Context<'_>,
        path: &[u8],
        admin: &Path,
    ) -> Result<(Repository, std::path::PathBuf)> {
        let repo = Repository::discover_absorbed(admin, &ctx.overrides)?;
        if identity(admin)? != self.identity || revision::head::<H>(&repo.layout)?.id != Some(self.head) {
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
        let cwd = gitlink::reconnect(ctx, path, &repo)?;
        let repo = Repository::discover_child(&cwd, &ctx.overrides)?;
        // During add the new name is not in .gitmodules yet. Compare the pinned admin directly.
        if repo.layout.git_dir != admin
            || repo.layout.common_dir != admin
            || repo.layout.worktree.as_ref() != Some(&cwd)
            || cwd.join(".git").is_symlink()
            || identity(admin)? != self.identity
        {
            return Err(Error::invalid("retained submodule changed during reconnect"));
        }
        Ok((repo, cwd))
    }

    pub(super) fn connect<'a>(self, ctx: &'a mut Context<'_>, path: &[u8], admin: &Path) -> Result<Context<'a>> {
        let (repo, cwd) = self.open(ctx, path, admin)?;
        let mut child = children::context(repo, cwd, &ctx.overrides, ctx.out);
        if let Some(fetch) = self.fetch
            && let PublishedTarget::Mismatch(_) = fetch.publish(&mut child)?
        {
            return Err(Error::invalid("retained submodule fetch did not publish the prepared checkout"));
        }
        Ok(child)
    }

    pub(super) fn install(self, ctx: &mut Context<'_>, path: &[u8], admin: &Path, target: Id<H>) -> Result<()> {
        let mut child = self.connect(ctx, path, admin)?;
        let args = ["-q".into(), "--detach".into(), "-f".into(), target.to_string().into()];
        if switch::checkout(&mut child, &args)? != crate::ExitStatus::Success {
            return Err(Error::invalid("unable to checkout retained submodule"));
        }
        Ok(())
    }
}
