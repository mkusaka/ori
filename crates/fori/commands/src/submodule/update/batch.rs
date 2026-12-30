//! A sibling can still refuse after an earlier fetch has finished. Keep all
//! downloads private until the entire group's checkouts have been inspected.
use super::{Context, Destination, Error, HashKind, Id, Move, PreparedUpdate, Result, prepare_update, switch};
use crate::{prune_packed::Stamp, revision, submodule::children};
use fori_repo::Repository;
use std::{io, os::unix::fs::MetadataExt, path::Path};

// Capture every sibling before starting the first transfer. An explicit force
// applies to the inspected index, not one staged by a peer during the fetch.
pub(super) struct Checkout {
    name: Vec<u8>,
    index: Option<Stamp>,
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

impl Checkout {
    pub(super) fn capture(repo: &Repository, name: Vec<u8>) -> Result<Box<Self>> {
        let layout = &repo.layout;
        let root = layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing submodule worktree"))?;
        Ok(Box::new(Self {
            name,
            index: Stamp::get(&layout.index_file)?,
            root: directory(root)?,
            admin: directory(&layout.git_dir)?,
        }))
    }

    pub(super) fn check<H: HashKind>(&self, child: &Context<'_>, head: Option<Id<H>>) -> Result<()> {
        let root = child.root()?;
        let layout = &child.repo.layout;
        if directory(root)? != self.root
            || directory(&layout.git_dir)? != self.admin
            || Repository::resolve_child_git_dir(root)?.as_ref() != Some(&layout.git_dir)
        {
            return Err(Error::invalid("submodule directory changed during fetch"));
        }
        let current = Repository::discover_child(root, &child.overrides)?;
        if current.layout.git_dir != layout.git_dir
            || current.layout.common_dir != layout.common_dir
            || current.layout.worktree != layout.worktree
            || current.layout.index_file != layout.index_file
            || !super::same_config(&current.config, &child.repo.config)
        {
            return Err(Error::invalid("submodule configuration changed during fetch"));
        }
        let resolved = revision::head::<H>(&current.layout)?;
        if resolved.id != head || resolved.name != self.name || Stamp::get(&layout.index_file)? != self.index {
            return Err(Error::invalid("submodule HEAD or index changed during fetch"));
        }
        Ok(())
    }
}

pub(super) enum Prepared<H: HashKind> {
    Local(Id<H>),
    Blocked(Id<H>),
    Fetch(Box<PreparedUpdate<H>>, Box<Checkout>),
}

impl<H: HashKind> Move<H> {
    fn prepare(self, ctx: &Context<'_>, force: bool, group: bool) -> Result<Move<H, Prepared<H>>> {
        let Self { repo, dir, head, target, display } = self;
        let mut sink = io::sink();
        let mut child = children::context(repo, dir.clone(), &ctx.overrides, &mut sink);
        child.optional_locks = ctx.optional_locks;
        let (id, fetch) = match target {
            Destination::Local(id) => (id, None),
            Destination::Fetch(request, checkout) => {
                if child.repo.config.boolean("submodule.recurse", false)? || head.is_none() {
                    return Err(Error::unsupported("recursive or unborn submodule fetch"));
                }
                checkout.check(&child, head)?;
                let pending = prepare_update(&child, request)?;
                (pending.target(), Some((pending, checkout)))
            }
        };
        let mut target = Prepared::Local(id);
        if (group || fetch.is_some()) && (force || head != Some(id)) {
            let before = head.ok_or_else(|| Error::unsupported("submodule update on unborn branch"))?;
            if let Some((pending, _)) = &fetch {
                child.repo.layout.alternates.push(pending.objects().to_owned());
            }
            let objects = child.objects::<H>()?;
            if fetch.is_some() {
                switch::check_submodule_update(&child, &objects, before, id, force)?;
                child.repo.layout.alternates.pop();
            } else if !switch::probe_submodule_update(&child, &objects, before, id, force)? {
                target = Prepared::Blocked(id);
            }
        }
        if let Some((pending, checkout)) = fetch {
            target = Prepared::Fetch(Box::new(pending), checkout);
        }
        Ok(Move { repo: child.repo, dir, head, target, display })
    }
}

pub(super) fn prepare<H: HashKind>(
    ctx: &Context<'_>,
    changes: Vec<Move<H>>,
    populated: Vec<Move<H>>,
    force: bool,
) -> Result<Vec<Move<H, Prepared<H>>>> {
    if changes.len().saturating_add(populated.len()) > 32 {
        return Err(Error::unsupported("large submodule update group"));
    }
    // Recursive planning has already checked the parent and its incoming
    // gitlinks. Only siblings must be disjoint, not a leaf and its parent.
    for siblings in [&changes, &populated] {
        for (i, change) in siblings.iter().enumerate() {
            let admin = &change.repo.layout.git_dir;
            if siblings.iter().take(i).any(|other| {
                let prior = &other.repo.layout.git_dir;
                prior.starts_with(admin)
                    || admin.starts_with(prior)
                    || other.dir.starts_with(&change.dir)
                    || change.dir.starts_with(&other.dir)
            }) {
                return Err(Error::invalid("overlapping submodule destinations"));
            }
        }
    }
    if populated.is_empty() {
        let group = changes.len() > 1;
        return changes.into_iter().map(|m| m.prepare(ctx, force, group)).collect();
    }
    // The first parent was preflighted by recursive::plan. Visit its leaves
    // before moving to the remaining independent top-level checkouts.
    let mut changes = changes.into_iter();
    let parent = changes.next().ok_or_else(|| Error::invalid("missing submodule parent"))?;
    let mut ready = vec![parent.prepare(ctx, force, false)?];
    for change in populated.into_iter().chain(changes) {
        ready.push(change.prepare(ctx, force, true)?);
    }
    Ok(ready)
}
