//! A sibling can still refuse after an earlier fetch has finished. Keep all
//! downloads private until the entire group's checkouts have been inspected.
use super::{Context, Destination, Error, HashKind, Id, Move, PreparedUpdate, Result, prepare_update, switch};
use crate::{prune_packed::Stamp, revision, submodule::children};
use fori_repo::Repository;
use std::{ffi::OsString, io, os::unix::fs::MetadataExt, path::Path};

// Force applies to the inspected index, not a peer's new staging while
// a fetch or an earlier sibling's checkout was running.
pub(super) struct Checkout<H: HashKind> {
    name: Vec<u8>,
    tracking: Option<(Vec<u8>, fori_refs::Resolved<H>)>,
    index: Option<Stamp>,
    gitfile: Option<Stamp>,
    alternates: Option<Stamp>,
    root: (u64, u64),
    admin: (u64, u64),
}

fn directory(path: &Path) -> Result<(u64, u64)> {
    let meta = path.symlink_metadata().map_err(|e| Error::io("inspect submodule directory", path, e))?;
    if !meta.is_dir() {
        return Err(Error::invalid("expected submodule directory"));
    }
    Ok((meta.dev(), meta.ino()))
}

// Populated children can already have a symlink to an alternates file.
// Watch the file the object reader follows without imposing clone policy here.
fn alternates(objects: &Path) -> Result<Option<Stamp>> {
    let path = objects.join("info/alternates");
    match path.metadata() {
        Ok(meta) => Ok(Some(Stamp::from_metadata(&meta))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io("inspect", path, e)),
    }
}

fn gitfile(root: &Path, admin: &Path) -> Result<Option<Stamp>> {
    let dot = root.join(".git");
    if dot == admin { Ok(None) } else { Stamp::get(&dot) }
}

impl<H: HashKind> Checkout<H> {
    pub(super) fn capture(repo: &Repository, name: Vec<u8>) -> Result<Self> {
        let layout = &repo.layout;
        let root = layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing submodule worktree"))?;
        Ok(Self {
            name,
            tracking: None,
            index: Stamp::get(&layout.index_file)?,
            gitfile: gitfile(root, &layout.git_dir)?,
            alternates: alternates(&layout.objects_dir)?,
            root: directory(root)?,
            admin: directory(&layout.git_dir)?,
        })
    }

    // Keep both the selected tracking ref and its terminal name: remote HEAD
    // can be redirected to a different branch at the same commit.
    pub(super) fn cached_target(
        &mut self,
        repo: &Repository,
        remote: &[u8],
        branch: &[u8],
        path: &[u8],
    ) -> Result<Id<H>> {
        let full = [b"refs/remotes/".as_slice(), remote, b"/", branch].concat();
        let resolved = revision::refs::<H>(&repo.layout)?.resolve(fori_refs::RefName::new(&full)?)?;
        let id = resolved.id.ok_or_else(|| {
            Error::invalid(format!(
                "Unable to find {} revision in submodule path '{}'",
                String::from_utf8_lossy(&full),
                String::from_utf8_lossy(path)
            ))
        })?;
        self.tracking = Some((full, resolved));
        Ok(id)
    }

    // The parent just detached. Accept the new index only if its scheduled
    // gitlinks survived checkout hooks; retain every other preflight identity.
    pub(super) fn detached(mut self, child: &Context<'_>, target: Id<H>, pins: &[(Vec<u8>, Id<H>)]) -> Result<Self> {
        let path = &child.repo.layout.index_file;
        self.name = b"HEAD".to_vec();
        self.index = Stamp::get(path)?;
        self.check(&child.repo, &child.overrides, Some(target))?;
        let image = crate::stage::Snapshot::<H>::read(path)?;
        let mut cursor = image.index.cursor();
        for (path, target) in pins {
            if !cursor.get(path, 0)?.is_some_and(|entry| entry.mode == 0o160000 && entry.id == *target) {
                return Err(Error::invalid("recursive submodule pin changed during checkout"));
            }
        }
        Ok(self)
    }

    pub(super) fn check(&self, repo: &Repository, overrides: &[OsString], head: Option<Id<H>>) -> Result<()> {
        let layout = &repo.layout;
        let root = layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing submodule worktree"))?;
        if directory(root)? != self.root
            || directory(&layout.git_dir)? != self.admin
            || gitfile(root, &layout.git_dir)? != self.gitfile
            || Repository::resolve_child_git_dir(root)?.as_ref() != Some(&layout.git_dir)
        {
            return Err(Error::invalid("submodule directory changed during update"));
        }
        let current = Repository::discover_child(root, overrides)?;
        if current.layout.git_dir != layout.git_dir
            || current.layout.common_dir != layout.common_dir
            || current.layout.worktree != layout.worktree
            || current.layout.index_file != layout.index_file
            || current.layout.objects_dir != layout.objects_dir
            || current.layout.ref_storage != layout.ref_storage
            || current.layout.ref_payload != layout.ref_payload
            || !super::same_config(&current.config, &repo.config)
        {
            return Err(Error::invalid("submodule configuration changed during update"));
        }
        if alternates(&layout.objects_dir)? != self.alternates {
            return Err(Error::invalid("submodule alternates changed during update"));
        }
        if let Some((name, expected)) = &self.tracking
            && revision::refs::<H>(&current.layout)?.resolve(fori_refs::RefName::new(name)?)? != *expected
        {
            return Err(Error::invalid("submodule tracking branch changed during update"));
        }
        let resolved = revision::head::<H>(&current.layout)?;
        if resolved.id != head || resolved.name != self.name || Stamp::get(&layout.index_file)? != self.index {
            return Err(Error::invalid("submodule HEAD or index changed during update"));
        }
        Ok(())
    }
}

pub(super) enum Prepared<H: HashKind> {
    Local(Id<H>),
    Blocked,
    Fetch(Box<PreparedUpdate<H>>),
}

impl<H: HashKind> Move<H> {
    fn prepare(self, ctx: &Context<'_>, opts: &super::Options, group: bool) -> Result<Move<H, Prepared<H>>> {
        let force = opts.force;
        let Self { repo, dir, head, checkout, target, display } = self;
        let mut sink = io::sink();
        let mut child = children::context(repo, dir.clone(), &ctx.overrides, &mut sink);
        child.optional_locks = ctx.optional_locks;
        let (id, fetch) = match target {
            Destination::Blocked => {
                return Ok(Move { repo: child.repo, dir, head, checkout, target: Prepared::Blocked, display });
            }
            Destination::Local(id) => (id, None),
            Destination::Fetch(request) => {
                let (Some(before), false) = (head, child.repo.config.boolean("submodule.recurse", false)?) else {
                    return Err(Error::unsupported("recursive or unborn submodule fetch"));
                };
                checkout.check(&child.repo, &child.overrides, head)?;
                if opts.recursive {
                    super::recursive::check_fetch_source(&child, before)?;
                }
                let pending = prepare_update(&child, request)?;
                (pending.target(), Some(pending))
            }
        };
        let mut target = Prepared::Local(id);
        if (group || fetch.is_some()) && (force || head != Some(id)) {
            let before = head.ok_or_else(|| Error::unsupported("submodule update on unborn branch"))?;
            if let Some(pending) = &fetch {
                child.repo.layout.alternates.push(pending.objects().to_owned());
            }
            let objects = child.objects::<H>()?;
            if fetch.is_some() {
                if opts.recursive && super::recursive::has_links(&objects, id, &mut Vec::new())? {
                    return Err(Error::unsupported("recursive fetch would introduce nested gitlinks"));
                }
                switch::check_submodule_update(&child, &objects, before, id, force)?;
                child.repo.layout.alternates.pop();
            } else if !switch::probe_submodule_update(&child, &objects, before, id, force)? {
                super::checkout_failure(id, &display)?;
                target = Prepared::Blocked;
            }
        }
        if let Some(pending) = fetch {
            target = Prepared::Fetch(Box::new(pending));
        }
        Ok(Move { repo: child.repo, dir, head, checkout, target, display })
    }
}

type PreparedGroup<H> = Vec<Move<H, Prepared<H>>>;

pub(super) fn prepare<H: HashKind>(
    ctx: &Context<'_>,
    changes: Vec<Move<H>>,
    descendants: &mut super::recursive::Groups<H>,
    opts: &super::Options,
) -> Result<Vec<PreparedGroup<H>>> {
    let count = changes.len() + descendants.values().map(|group| group.populated.len()).sum::<usize>();
    if count > 32 {
        return Err(Error::unsupported("large submodule update group"));
    }
    // Only a descendant may nest under its own planned ancestors. Check
    // across groups before preparing any fetch, including custom gitdirs.
    let mut seen: Vec<&Move<H>> = Vec::with_capacity(count);
    for (i, change) in changes.iter().enumerate() {
        let first = seen.len();
        let tree = descendants.get(&i);
        let leaves = tree.into_iter().flat_map(|group| &group.populated);
        for (position, item) in std::iter::once(change).chain(leaves).enumerate() {
            let admin = &item.repo.layout.git_dir;
            for (j, prior) in seen.iter().enumerate() {
                let ancestor =
                    j >= first && tree.and_then(|t| t.branches.get(&(j - first))).is_some_and(|b| position < b.end);
                let path = &prior.repo.layout.git_dir;
                if path.starts_with(admin)
                    || prior.dir.starts_with(&item.dir)
                    || !ancestor && (admin.starts_with(path) || item.dir.starts_with(&prior.dir))
                {
                    return Err(Error::invalid("overlapping submodule destinations"));
                }
            }
            seen.push(item);
        }
    }
    let mut ready = Vec::with_capacity(changes.len());
    for (i, change) in changes.into_iter().enumerate() {
        // recursive::plan already probed each recursive parent and its leaves.
        let tree = descendants.get_mut(&i);
        let mut group = vec![change.prepare(ctx, opts, count > 1 && tree.is_none())?];
        if let Some(tree) = tree {
            for leaf in tree.populated.drain(..) {
                group.push(leaf.prepare(ctx, opts, false)?);
            }
        }
        ready.push(group);
    }
    Ok(ready)
}
