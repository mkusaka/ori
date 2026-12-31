//! Keep a failed first checkout out of both public names. Mirror the final
//! layout so neither relative pointer needs a write after publication starts.
use super::{Context, Error, Path, PathBuf, Repository, Result, bootstrap, claim, destination, fs, gitlink};
use std::os::unix::fs::MetadataExt;

pub(super) struct Add {
    stage: claim::Claimed,
    pub(super) dir: PathBuf,
    pub(super) admin: PathBuf,
}

fn parent(path: &Path) -> Result<&Path> {
    path.parent().ok_or_else(|| Error::invalid("missing submodule parent"))
}

fn absent(dir: &Path) -> Result<()> {
    if dir.try_exists().map_err(|e| Error::io("inspect", dir, e))? {
        return Err(Error::invalid("submodule destination appeared during add"));
    }
    Ok(())
}

fn device(path: &Path) -> Result<u64> {
    for ancestor in path.ancestors().skip(1) {
        match ancestor.symlink_metadata() {
            Ok(meta) if meta.is_dir() => return Ok(meta.dev()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(Error::io("inspect", ancestor, e)),
            _ => break,
        }
    }
    Err(Error::invalid("invalid submodule parent"))
}

impl Add {
    pub(super) fn prepare(ctx: &Context<'_>, dir: &Path, admin: &Path) -> Result<Option<Self>> {
        absent(dir)?;
        // Cross-device clones need the in-place path: rename cannot copy files.
        let git = &ctx.repo.layout.git_dir;
        let dev = git.metadata().map_err(|e| Error::io("inspect", git, e))?.dev();
        if device(dir)? != dev || device(admin)? != dev {
            return Ok(None);
        }
        let common = dir
            .ancestors()
            .find(|p| admin.starts_with(p))
            .ok_or_else(|| Error::invalid("unrelated submodule paths"))?;
        let stage = claim::Claimed::create(git)?;
        let mirror = |p: &Path| {
            p.strip_prefix(common)
                .ok()
                .filter(|tail| {
                    !tail.as_os_str().is_empty()
                        && tail.components().all(|part| matches!(part, std::path::Component::Normal(_)))
                })
                .map(|tail| stage.path().join(tail))
                .ok_or_else(|| Error::invalid("invalid submodule path"))
        };
        Ok(Some(Self { dir: mirror(dir)?, admin: mirror(admin)?, stage }))
    }

    pub(super) fn publish(self, ctx: &Context<'_>, path: &[u8], storage: &[u8], child: &Repository) -> Result<PathBuf> {
        let root = ctx.root()?;
        let git = &ctx.repo.layout.git_dir;
        let (dir, admin) = destination(root, git, path, storage)?;
        absent(&dir)?;
        let pointer = gitlink::Backlink::capture(child)?;
        let tree = Parent::open(&dir)?;
        let modules = Parent::open(&admin)?;
        let check = || {
            tree.check(&dir)?;
            modules.check(&admin)?;
            self.stage.directory_handle()
        };
        destination(root, git, path, storage)?;
        absent(&dir)?;
        pointer.verify(child)?;
        let pin = Parent::pin(&self.admin)?;
        modules.install(check()?, self.stage.path(), &self.admin, &admin)?;
        // A reader can now hold the admin or write refs. Never roll it back
        // into a disposable stage if a peer wins the checkout name.
        let finish = || {
            pin.check_dir(&admin)?;
            tree.install(check()?, self.stage.path(), &self.dir, &dir)?;
            pin.check_dir(&admin)?;
            if Repository::resolve_child_git_dir(&dir)?.as_ref() != Some(&admin) {
                return Err(Error::invalid("submodule gitfile changed during publication"));
            }
            Ok(())
        };
        finish()
            .map_err(|e| Error::invalid(format!("submodule repository published at '{}': {e}", admin.display())))?;
        Ok(dir)
    }
}

struct Parent(fs::File);

impl Parent {
    fn open(path: &Path) -> Result<Self> {
        let dir = parent(path)?;
        bootstrap::directory(dir)?;
        Self::pin(dir)
    }

    fn pin(dir: &Path) -> Result<Self> {
        use rustix::fs::{Mode, OFlags, open};
        let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::RDONLY | OFlags::CLOEXEC;
        open(dir, flags, Mode::empty()).map(|fd| Self(fd.into())).map_err(|e| Error::io("open", dir, e.into()))
    }

    fn check(&self, path: &Path) -> Result<()> {
        self.check_dir(parent(path)?)
    }

    fn check_dir(&self, dir: &Path) -> Result<()> {
        let pin = self.0.metadata().map_err(|e| Error::io("inspect", dir, e))?;
        if !dir.symlink_metadata().is_ok_and(|m| m.is_dir() && (m.dev(), m.ino()) == (pin.dev(), pin.ino())) {
            return Err(Error::invalid("submodule directory changed during publication"));
        }
        Ok(())
    }

    fn install(&self, stage: &fs::File, base: &Path, from: &Path, to: &Path) -> Result<()> {
        let source = from.strip_prefix(base).map_err(|_| Error::invalid("invalid staged submodule"))?;
        let leaf = to.file_name().ok_or_else(|| Error::invalid("missing submodule name"))?;
        claim::move_new_at(stage, source, &self.0, Path::new(leaf))
            .map_err(|e| Error::io("publish submodule", to, e.into()))
    }
}
