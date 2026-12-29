//! Reuse the same transition planner for dry-run and publication. Every
//! descendant must pass the read-only phase before any child is touched.
use super::{
    Context, Edit, Error, Expected, Extras, Follow, HashKind, Id, Item, ObjectKind, Operation, RefName, Result,
    install, refs, revision,
};
use crate::{
    stage::{Snapshot, Store},
    submodule::children::{Children, check_refresh},
};
use fori_repo::Repository;

#[derive(Clone, Copy)]
pub(crate) enum Phase {
    Root,
    Check(usize),
    Apply(usize),
}

pub(crate) struct Batch<H: HashKind> {
    active: Children,
    moves: Vec<Move<H>>,
    phase: Phase,
    force: bool,
}
struct Move<H: HashKind> {
    repo: Repository,
    from: Id<H>,
    to: Id<H>,
    commit: Id<H>,
}

impl<H: HashKind> Batch<H> {
    pub(crate) fn new(ctx: &Context<'_>, snapshot: &Snapshot<H>, phase: Phase, force: bool) -> Result<Self> {
        if matches!(phase, Phase::Check(32..) | Phase::Apply(32..)) {
            return Err(Error::unsupported("recursive checkout depth"));
        }
        Ok(Self { active: Children::active(ctx, snapshot)?, moves: Vec::new(), phase, force })
    }

    pub(crate) fn record(
        &mut self,
        ctx: &Context<'_>,
        path: &[u8],
        old: Option<Item<H>>,
        next: Option<Item<H>>,
    ) -> Result<()> {
        let old = old.filter(|item| item.mode == 0o160000);
        let next = next.filter(|item| item.mode == 0o160000);
        if (old.is_none() && next.is_none()) || !self.active.contains(path) {
            return Ok(());
        }
        let mut sink = std::io::sink();
        let Some(child) = self.active.open(ctx, path, &mut sink)? else {
            if old.is_none() && next.is_some() {
                return Err(Error::unsupported("reconnect added submodule"));
            }
            return Ok(());
        };
        check_refresh(&ctx.repo, &child.repo, path)?;
        let Some(target) = next else {
            return Err(Error::unsupported("remove populated submodule"));
        };
        let label = String::from_utf8_lossy(path);
        let objects = child.objects::<H>()?;
        if !objects.contains(&target.id)? || objects.header(&target.id)?.0 != ObjectKind::Commit {
            return Err(Error::invalid(format!("Submodule '{label}' could not be updated to {}", target.id)));
        }
        let head = revision::head::<H>(&child.repo.layout)?
            .id
            .ok_or_else(|| Error::invalid(format!("Submodule '{label}' has no HEAD")))?;
        if !self.force && head == target.id && old == next {
            return Ok(());
        }
        let from = revision::tree(&objects, head, &mut Vec::new())?;
        let to = revision::tree(&objects, target.id, &mut Vec::new())?;
        if !self.force {
            let snapshot = Snapshot::<H>::read(&child.repo.layout.index_file)?;
            fori_diff::staged(&Store(&objects), Some(from), &snapshot.index, fori_diff::Intent::Show, |_| {
                Err(Error::invalid(format!("submodule '{label}' has dirty index")))
            })?;
        }
        for file in ["HEAD.lock", "index.lock", "reftable/tables.list.lock"] {
            let lock = child.repo.layout.git_dir.join(file);
            if lock.try_exists().map_err(|e| Error::io("check child lock", &lock, e))? {
                return Err(Error::invalid(format!("submodule '{label}' is locked")));
            }
        }
        refs::log_policy(&child)?;
        child.repo.config.committer()?;
        if !matches!(self.phase, Phase::Apply(_)) {
            let depth = match self.phase {
                Phase::Root => 0,
                Phase::Check(n) | Phase::Apply(n) => n,
            };
            if !transition(&child, &objects, from, to, self.force, Phase::Check(depth + 1))? {
                return Err(Error::invalid(format!("Submodule '{label}' could not be updated.")));
            }
        }
        self.moves.push(Move { repo: child.repo, from, to, commit: target.id });
        Ok(())
    }

    pub(crate) fn apply(self, ctx: &Context<'_>) -> Result<()> {
        let depth = match self.phase {
            Phase::Root => 0,
            Phase::Apply(n) => n,
            Phase::Check(_) => return Err(Error::invalid("unexpected submodule apply")),
        };
        for task in self.moves {
            let cwd = task.repo.layout.worktree.clone().ok_or_else(|| Error::invalid("submodule has no worktree"))?;
            let mut sink = std::io::sink();
            let child = Context {
                repo: task.repo,
                cwd,
                out: &mut sink,
                optional_locks: false,
                overrides: ctx.overrides.clone(),
                git_dir: None,
                storage: Default::default(),
                author_env: None,
                paging: false,
            };
            let objects = child.objects::<H>()?;
            if !transition(&child, &objects, task.from, task.to, self.force, Phase::Apply(depth + 1))? {
                return Err(Error::invalid("submodule changed during checkout"));
            }
            let store = refs::store::<H>(&child)?;
            let edit = Edit {
                name: RefName::new(b"HEAD")?,
                change: fori_refs::Change::Set(task.commit),
                expected: Expected::Any,
                follow: Follow::NoDeref,
                message: b"",
            };
            refs::publish(&child, &*store, &[edit], false)?;
        }
        Ok(())
    }
}

fn transition<H: HashKind>(
    ctx: &Context<'_>,
    objects: &fori_odb::ObjectStore<H>,
    from: Id<H>,
    to: Id<H>,
    force: bool,
    phase: Phase,
) -> Result<bool> {
    let op = if force { Operation::Discard } else { Operation::ReadTree };
    install(
        ctx,
        objects,
        Some(from),
        to,
        op,
        true,
        Extras {
            recursion: Some(phase),
            overlay: None,
            changes: None,
            destination: None,
            retry: None,
            preserve_ignored: false,
            observed: None,
        },
    )
}
