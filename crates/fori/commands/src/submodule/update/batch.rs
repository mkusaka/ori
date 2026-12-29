//! A sibling can still refuse after an earlier fetch has finished. Keep all
//! downloads private until the entire group's checkouts have been inspected.
use super::{Context, Destination, Error, HashKind, Id, Move, PreparedUpdate, Result, prepare_update, switch};
use crate::submodule::children;
use std::io;

pub(super) enum Prepared<H: HashKind> {
    Local(Id<H>),
    Blocked(Id<H>),
    Fetch(Box<PreparedUpdate<H>>),
}

impl<H: HashKind> Move<H> {
    fn prepare(self, ctx: &Context<'_>, force: bool, group: bool) -> Result<Move<H, Prepared<H>>> {
        let Self { repo, dir, head, target, display } = self;
        let mut sink = io::sink();
        let mut child = children::context(repo, dir.clone(), &ctx.overrides, &mut sink);
        child.optional_locks = ctx.optional_locks;
        let (id, fetch) = match target {
            Destination::Local(id) => (id, None),
            Destination::Fetch(request) => {
                if child.repo.config.boolean("submodule.recurse", false)? || head.is_none() {
                    return Err(Error::unsupported("recursive or unborn submodule fetch"));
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
                switch::check_submodule_update(&child, &objects, before, id, force)?;
                child.repo.layout.alternates.pop();
            } else if !switch::probe_submodule_update(&child, &objects, before, id, force)? {
                target = Prepared::Blocked(id);
            }
        }
        if let Some(pending) = fetch {
            target = Prepared::Fetch(Box::new(pending));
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
