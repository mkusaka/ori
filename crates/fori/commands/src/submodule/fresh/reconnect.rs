//! Reuse the retained repository without consulting its old worktree or
//! running a clone. The target must already be available locally.
use super::{Context, Error, HashKind, Id, Path, Repository, Result, revision, switch};
use crate::{
    effects::{claim::Claimed, gitlink},
    submodule::children,
};
use std::{ffi::OsString, io};

pub(super) struct Retained<H: HashKind> {
    head: Id<H>,
    identity: (u64, u64),
}

fn identity(admin: &Path) -> Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = admin.symlink_metadata().map_err(|e| Error::io("inspect", admin, e))?;
    Ok((meta.dev(), meta.ino()))
}

impl<H: HashKind> Retained<H> {
    pub(super) fn inspect(admin: &Path, dir: &Path, overrides: &[OsString], target: Id<H>) -> Result<Self> {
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
        if repo.layout.format != H::FORMAT
            || children::partial(&repo)
            || repo.config.boolean("core.bare", false)?
            || repo.config.get("core.worktree").is_some_and(|path| path != expected)
            || repo.config.boolean("submodule.recurse", false)?
            || repo.config.boolean("core.sparsecheckout", false)?
            || repo.config.raw("core.hookspath").is_some()
            || admin.join("hooks/post-checkout").exists()
            || !dir.parent().is_some_and(Path::is_dir)
        {
            return Err(Error::unsupported("retained submodule layout or checkout policy"));
        }
        let head =
            revision::head::<H>(&repo.layout)?.id.ok_or_else(|| Error::unsupported("unborn retained submodule"))?;
        let scratch = Claimed::scratch(dir.parent())?;
        repo.layout.worktree = Some(scratch.path().to_owned());
        let mut sink = io::sink();
        let child = children::context(repo, scratch.path().to_owned(), overrides, &mut sink);
        let objects = child.objects::<H>()?;
        if !objects.contains(&target)? {
            return Err(Error::unsupported("retained submodule requires fetch"));
        }
        switch::check_submodule_update(&child, &objects, head, target, true)?;
        Ok(Self { head, identity })
    }

    pub(super) fn install(self, ctx: &mut Context<'_>, path: &[u8], admin: &Path, target: Id<H>) -> Result<()> {
        let repo = Repository::discover_absorbed(admin, &ctx.overrides)?;
        if identity(admin)? != self.identity || revision::head::<H>(&repo.layout)?.id != Some(self.head) {
            return Err(Error::invalid("retained repository changed before checkout"));
        }
        let cwd = gitlink::reconnect(ctx, path, &repo)?;
        let repo = Repository::discover_child(&cwd, &ctx.overrides)?;
        children::check_refresh(&ctx.repo, &repo, path)?;
        let mut child = children::context(repo, cwd, &ctx.overrides, ctx.out);
        let args = ["-q".into(), "--detach".into(), "-f".into(), target.to_string().into()];
        if switch::checkout(&mut child, &args)? != crate::ExitStatus::Success {
            return Err(Error::invalid("unable to checkout retained submodule"));
        }
        Ok(())
    }
}
