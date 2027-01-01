//! Reuse the same transition planner for dry-run and publication. Every
//! descendant must pass the read-only phase before any child is touched.
use super::{
    Context, Error, Extras, Follow, HashKind, Id, Item, ObjectKind, Operation, RefName, Result, install, refs, revision,
};
use crate::effects::{claim::Claimed, gitlink as connect};
use crate::submodule::children::{Absorb, absorb};
use crate::{
    stage::{Snapshot, Store},
    submodule::children::{Children, check_refresh},
};
use fori_repo::Repository;

pub(crate) type Downloads = std::collections::BTreeMap<std::path::PathBuf, std::path::PathBuf>;

#[derive(Clone, Copy)]
pub(crate) enum Phase<'a> {
    Root,
    // Submodule update plans descendants separately against the incoming gitlinks.
    CheckLocal,
    Check(usize, Option<&'a Downloads>, &'a [u8], Option<&'a std::cell::Cell<bool>>),
    Apply(usize, Option<&'a Pull<'a>>, bool),
    Pull(&'a Pull<'a>),
}

pub(crate) struct Pull<'a> {
    action: &'a [u8],
    root: &'a std::path::Path,
    output: std::cell::RefCell<Vec<u8>>,
}
impl<'a> Pull<'a> {
    pub(crate) fn new(root: &'a std::path::Path, action: &'a [u8]) -> Self {
        Self { root, action, output: Default::default() }
    }
    pub(crate) fn output(self) -> Vec<u8> {
        self.output.into_inner()
    }
    pub(crate) fn apply<H: HashKind>(
        &self,
        ctx: &Context<'_>,
        objects: &fori_odb::ObjectStore<H>,
        from: Id<H>,
        to: Id<H>,
    ) -> Result<bool> {
        install(
            ctx,
            objects,
            Some(from),
            to,
            Operation::Integrate,
            true,
            Extras { recursion: Some(Phase::Pull(self)), ..Extras::EMPTY },
        )
    }
}

pub(crate) struct Batch<'a, H: HashKind> {
    active: Children,
    moves: Vec<Move<H>>,
    phase: Phase<'a>,
    force: bool,
}
struct Move<H: HashKind> {
    repo: Repository,
    from: Option<Id<H>>,
    to: Id<H>,
    commit: Option<Id<H>>,
    head: Option<fori_refs::Target<H>>,
    path: Vec<u8>,
    reconnect: bool,
    migrate: Option<Absorb>,
    repair: Option<Vec<u8>>,
    pointer: Option<connect::Pointer>,
    attached: Option<super::Scanned<H>>,
    filtered: bool,
}

impl<'a, H: HashKind> Batch<'a, H> {
    pub(crate) fn new(ctx: &Context<'_>, snapshot: &Snapshot<H>, phase: Phase<'a>, force: bool) -> Result<Self> {
        if matches!(phase, Phase::Check(32.., ..) | Phase::Apply(32.., ..)) {
            return Err(Error::unsupported("recursive checkout depth"));
        }
        Ok(Self { active: Children::active(ctx, snapshot)?, moves: Vec::new(), phase, force })
    }

    pub(crate) fn incoming(
        &mut self,
        ctx: &Context<'_>,
        objects: &fori_odb::ObjectStore<H>,
        tree: Option<Id<H>>,
    ) -> Result<()> {
        if let Some(tree) = tree {
            self.active.incoming(ctx, objects, tree)?;
        }
        Ok(())
    }

    fn reconnects(&self, path: &[u8]) -> bool {
        self.moves.iter().any(|task| task.reconnect && task.path == path)
    }

    pub(crate) fn removes(&self, path: &[u8]) -> bool {
        self.moves.last().is_some_and(|task| task.path == path && task.commit.is_none())
    }

    /// Before replacing a gitlink, account for each leaf. The child checkout
    /// removes its tracked files and gitfile. Only ignored obstructions may
    /// be added to the parent's explicit displacement list.
    pub(super) fn vacate(
        &self,
        work: &fori_work::checkout::Worktree,
        path: fori_core::RepoPath<'_>,
        preserve_ignored: bool,
        displaced: &mut Vec<Vec<u8>>,
    ) -> Result<()> {
        use fori_core::RepoPath;
        let task = self
            .moves
            .last()
            .filter(|m| m.path == path.as_bytes() && m.commit.is_none())
            .ok_or_else(|| Error::invalid("missing child removal"))?;
        let root = task.repo.layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing submodule worktree"))?;
        let child = fori_work::checkout::Worktree::open(root, &task.repo.config)?;
        let ignore = fori_repo::Ignore::open(&task.repo)?;
        let snapshot = Snapshot::<H>::read(&task.repo.layout.index_file)?;
        let mut cursor = snapshot.index.cursor();
        let empty = work.vacating_child(path, task.migrate.is_some(), |full, dir| {
            let Some(local) = full.strip_prefix(path.as_bytes()).and_then(|s| s.strip_prefix(b"/")) else {
                return false;
            };
            let Ok(name) = RepoPath::new(local) else { return false };
            if !dir {
                match cursor.get(local, 0) {
                    Ok(Some(entry)) => return entry.mode != 0o160000 && !entry.flags.skip_worktree,
                    Ok(None) => (),
                    Err(_) => return false,
                }
                if preserve_ignored || !child.ignored(&ignore, name, false).unwrap_or(false) {
                    return false;
                }
            }
            displaced.push(full.to_vec());
            true
        })?;
        if !empty {
            return Err(Error::unsupported("submodule replacement with untracked files or nested repository"));
        }
        Ok(())
    }

    pub(crate) fn record(
        &mut self,
        ctx: &Context<'_>,
        path: &[u8],
        old: Option<Item<H>>,
        next: Option<Item<H>>,
    ) -> Result<()> {
        if !self.try_record(ctx, path, old, next)? {
            return Err(Error::invalid(format!("Submodule '{}' could not be updated.", String::from_utf8_lossy(path))));
        }
        Ok(())
    }

    pub(super) fn try_record(
        &mut self,
        ctx: &Context<'_>,
        path: &[u8],
        old: Option<Item<H>>,
        next: Option<Item<H>>,
    ) -> Result<bool> {
        let replaces_link = old.is_some_and(|item| item.mode == 0o120000);
        let old = old.filter(|item| item.mode == 0o160000);
        let next = next.filter(|item| item.mode == 0o160000);
        if (old.is_none() && next.is_none()) || !self.active.contains(path) {
            return Ok(true);
        }
        let mut sink = std::io::sink();
        let repair = if self.force && old.is_some() && next.is_some() { connect::stale(ctx, path)? } else { None };
        let attached = if old.is_none() && self.force && !replaces_link && matches!(self.phase, Phase::Root) {
            let destination = connect::destination(ctx, path, false)?;
            destination.symlink_metadata().is_ok_and(|m| m.is_dir())
                && destination.join(".git").symlink_metadata().is_ok_and(|m| m.is_file())
        } else {
            false
        };
        let mut opened = std::io::sink();
        let current = if (old.is_some() || attached) && repair.is_none() {
            self.active.open(ctx, path, &mut opened)?
        } else {
            None
        };
        let reconnect = repair.is_none() && current.is_none() && (old.is_none() || self.force && next.is_some());
        let empty;
        let mut occupied = false;
        let mut child = if reconnect || repair.is_some() {
            let mut repo = self.active.reconnect(ctx, path)?;
            let cwd = if reconnect
                && replaces_link
                && fori_work::checkout::Worktree::open(ctx.root()?, &ctx.repo.config)?
                    .stat(fori_core::RepoPath::new(path)?)?
                    .is_some_and(|file| file.mode & 0o170000 == 0o120000)
            {
                // The parent checks and removes the tracked symlink. Never probe its target.
                empty = Claimed::scratch(Some(ctx.root()?))?;
                empty.path().to_owned()
            } else if reconnect {
                let destination = connect::destination(ctx, path, false)?;
                let exists = destination.is_dir();
                if exists
                    && std::fs::read_dir(&destination)
                        .map_err(|e| Error::io("inspect", &destination, e))?
                        .next()
                        .is_none()
                {
                    destination
                } else {
                    if exists {
                        let parent = fori_work::checkout::Worktree::open(ctx.root()?, &ctx.repo.config)?;
                        let image = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
                        let mut cursor = image.index.cursor();
                        // The parent plan checks modifications before removing
                        // tracked leaves. Never assume it removes untracked files.
                        if !parent.vacant_after(fori_core::RepoPath::new(path)?, |leaf| {
                            cursor
                                .get(leaf, 0)
                                .is_ok_and(|entry| entry.is_some_and(|e| e.mode != 0o160000 && !e.flags.skip_worktree))
                        })? {
                            check_empty_index::<H>(&repo)?;
                            if !destination
                                .join(".git")
                                .symlink_metadata()
                                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                            {
                                return Err(Error::unsupported("reconnect over existing submodule metadata"));
                            }
                            occupied = true;
                        }
                    }
                    if occupied {
                        destination
                    } else {
                        // The displaced path cannot stand in for an empty checkout root.
                        empty = Claimed::scratch(Some(ctx.root()?))?;
                        empty.path().to_owned()
                    }
                }
            } else {
                use std::os::unix::ffi::OsStrExt;
                ctx.root()?.join(std::ffi::OsStr::from_bytes(path))
            };
            repo.layout.worktree = Some(cwd.clone());
            Context {
                repo,
                cwd,
                out: &mut sink,
                optional_locks: false,
                overrides: ctx.overrides.clone(),
                git_dir: None,
                storage: Default::default(),
                author_env: None,
                paging: false,
            }
        } else {
            let Some(child) = current else { return Ok(true) };
            check_refresh(&ctx.repo, &child.repo, path)?;
            child
        };
        let migrate = if !reconnect && child.repo.layout.git_dir == child.cwd.join(".git") {
            Some(absorb(ctx, path)?)
        } else {
            None
        };
        if let Phase::Check(_, Some(downloads), ..) = self.phase
            && let Some(staged) = downloads.get(&child.repo.layout.git_dir)
        {
            child.repo.layout.alternates.insert(0, staged.clone());
        }
        let label = String::from_utf8_lossy(path);
        let objects = child.objects::<H>()?;
        if let Some(target) = next
            && (!objects.contains(&target.id)? || objects.header(&target.id)?.0 != ObjectKind::Commit)
        {
            return Err(Error::invalid(format!("Submodule '{label}' could not be updated to {}", target.id)));
        }
        let store = refs::store::<H>(&child)?;
        let head_name = RefName::new(b"HEAD")?;
        let head_target = store.read(head_name)?;
        let head =
            store.resolve(head_name)?.id.ok_or_else(|| Error::invalid(format!("Submodule '{label}' has no HEAD")))?;
        drop(store);
        if !self.force && next.is_some_and(|target| head == target.id) && old == next {
            return Ok(true);
        }
        if crate::submodule::children::partial(&child.repo)
            && (reconnect
                || migrate.is_some()
                || repair.is_some()
                || next.is_none()
                || !matches!(self.phase, Phase::Root | Phase::Check(_, None, ..) | Phase::Apply(_, None, _)))
        {
            return Err(Error::unsupported("recursive partial checkout"));
        }
        let from = revision::tree(&objects, head, &mut Vec::new())?;
        let to = match next {
            Some(target) => revision::tree(&objects, target.id, &mut Vec::new())?,
            None => fori_core::hash_object::<H>(ObjectKind::Tree, b"")?,
        };
        let attached = if attached && !reconnect {
            let snapshot = Snapshot::<H>::read(&child.repo.layout.index_file)?;
            fori_diff::staged(&Store(&objects), Some(from), &snapshot.index, fori_diff::Intent::Show, |_| {
                Err(Error::unsupported("reattach with child staged changes"))
            })?;
            fori_diff::staged(&Store(&objects), Some(to), &snapshot.index, fori_diff::Intent::Show, |change| {
                if change.after.is_none() || change.before.is_some_and(|item| !matches!(item.mode, 0o100644 | 0o100755))
                {
                    return Err(Error::unsupported("reattach with new or special child paths"));
                }
                Ok(())
            })?;
            let tracked = fori_work::scan(&child.repo, &snapshot.index, fori_work::Untracked::No)?.tracked;
            Some(super::Scanned { snapshot, tracked })
        } else {
            None
        };
        if !self.force && !reconnect {
            let snapshot = Snapshot::<H>::read(&child.repo.layout.index_file)?;
            fori_diff::staged(&Store(&objects), Some(from), &snapshot.index, fori_diff::Intent::Show, |_| {
                Err(Error::invalid(format!("submodule '{label}' has dirty index")))
            })?;
        }
        for file in ["HEAD.lock", "index.lock", "config.lock", "reftable/tables.list.lock"] {
            let lock = child.repo.layout.git_dir.join(file);
            match lock.symlink_metadata() {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(Error::io("check child lock", &lock, e)),
                Ok(_) => return Err(Error::invalid(format!("submodule '{label}' is locked"))),
            }
        }
        if !reconnect && (repair.is_some() || next.is_none()) && child.cwd.join(".git.lock").symlink_metadata().is_ok()
        {
            return Err(Error::invalid(format!("submodule '{label}' gitfile is locked")));
        }
        refs::log_policy(&child)?;
        child.repo.config.reflog_ident()?;
        let filtered = std::cell::Cell::new(false);
        if !matches!(self.phase, Phase::Apply(..)) {
            // Only an attached, non-forced child can run its filter before any worktree is changed.
            let filter = (matches!(self.phase, Phase::Root)
                && !self.force
                && !reconnect
                && migrate.is_none()
                && repair.is_none()
                && !crate::submodule::children::partial(&child.repo)
                && self.moves.is_empty())
            .then_some(&filtered);
            let (depth, downloads) = match self.phase {
                Phase::Check(n, downloads, ..) => (n, downloads),
                _ => (0, None),
            };
            if !transition(
                &child,
                &objects,
                (!occupied).then_some(from),
                to,
                self.force || reconnect,
                Phase::Check(depth + 1, downloads, path, filter),
                attached.as_ref(),
            )? {
                return Ok(false);
            }
        }
        if self.moves.first().is_some_and(|task| task.filtered) {
            return Err(Error::unsupported("filtered child with sibling checkout"));
        }
        if reconnect {
            child.repo.layout.worktree = None;
        }
        let pointer =
            if next.is_none() && migrate.is_none() { Some(connect::Pointer::pin(&child.repo)?) } else { None };
        self.moves.push(Move {
            pointer,
            repo: child.repo,
            from: (!occupied).then_some(from),
            to,
            commit: next.map(|t| t.id),
            head: head_target,
            path: path.to_vec(),
            reconnect,
            migrate,
            repair,
            attached,
            filtered: filtered.get(),
        });
        Ok(true)
    }

    pub(crate) fn apply(&mut self, ctx: &Context<'_>, after: bool) -> Result<()> {
        let (depth, pull) = match self.phase {
            Phase::Root => (0, None),
            Phase::Pull(report) => (0, Some(report)),
            Phase::Apply(n, report, _) => (n, report),
            Phase::CheckLocal | Phase::Check(..) => return Err(Error::invalid("unexpected submodule apply")),
        };
        for task in &self.moves {
            if let Some(pointer) = &task.pointer {
                pointer.verify(&task.repo)?;
            }
        }
        for mut task in self.moves.extract_if(.., |task| task.reconnect == after) {
            if let Some(plan) = task.migrate {
                plan.apply()?;
                task.repo = Repository::discover_child(
                    task.repo.layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing worktree"))?,
                    &ctx.overrides,
                )?;
                check_refresh(&ctx.repo, &task.repo, &task.path)?;
                if task.commit.is_none() {
                    task.pointer = Some(connect::Pointer::pin(&task.repo)?);
                }
            }
            if let Some(expected) = &task.repair {
                connect::repair(ctx, &task.path, expected, &task.repo)?;
            }
            if task.reconnect {
                task.repo.layout.worktree = Some(if task.from.is_some() {
                    connect::link(ctx, &task.path, &task.repo)?
                } else {
                    check_empty_index::<H>(&task.repo)?;
                    connect::link_preserving(ctx, &task.path, &task.repo)?
                });
            }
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
            if !transition(
                &child,
                &objects,
                task.from,
                task.to,
                self.force || task.reconnect,
                Phase::Apply(depth + 1, pull, task.filtered),
                task.attached.as_ref(),
            )? {
                return Err(Error::invalid("submodule changed during checkout"));
            }
            let Some(commit) = task.commit else {
                connect::disconnect(&child, task.pointer.ok_or_else(|| Error::invalid("missing gitfile pin"))?)?;
                continue;
            };
            let store = refs::store::<H>(&child)?;
            let reason = refs::Replace::SwitchHead(fori_refs::Change::Set(commit));
            let message = pull.map_or(b"".as_slice(), |p| p.action);
            let edit = refs::Update::Unconditional { reason }.edit(RefName::new(b"HEAD")?, Follow::NoDeref, message);
            refs::publish_observed(&child, &*store, edit, &child.repo.config.reflog_ident()?, task.head.as_ref())?;
            if let Some(report) = pull {
                use std::os::unix::ffi::OsStrExt;
                let path =
                    child.cwd.strip_prefix(report.root).map_err(|_| Error::invalid("child checkout outside pull"))?;
                let mut out = report.output.borrow_mut();
                out.extend_from_slice(b"Submodule path '");
                out.extend_from_slice(path.as_os_str().as_bytes());
                out.extend_from_slice(b"': checked out '");
                out.extend_from_slice(commit.hex().as_bytes());
                out.extend_from_slice(b"'\n");
            }
        }
        Ok(())
    }
}

pub(super) fn materialize<H: HashKind>(
    ctx: &Context<'_>,
    batch: &mut Option<Batch<'_, H>>,
    plan: &fori_work::checkout::Plan<'_, H>,
    write: impl FnOnce() -> Result<Vec<fori_index::StatData>>,
) -> Result<Vec<fori_index::StatData>> {
    if let Some(batch) = batch {
        batch.apply(ctx, false)?;
    }
    let mut stats = write()?;
    if let Some(batch) = batch {
        // Reconnecting populates the directory after the parent measured it.
        for ((path, item), stat) in plan.files.iter().zip(&mut stats) {
            if item.mode == 0o160000 && batch.reconnects(path.as_bytes()) {
                *stat = Default::default();
            }
        }
        batch.apply(ctx, true)?;
    }
    Ok(stats)
}

fn transition<H: HashKind>(
    ctx: &Context<'_>,
    objects: &fori_odb::ObjectStore<H>,
    from: Option<Id<H>>,
    to: Id<H>,
    force: bool,
    phase: Phase<'_>,
    attached: Option<&super::Scanned<H>>,
) -> Result<bool> {
    let occupied = from.is_none();
    let op = if force && !occupied { Operation::Discard } else { Operation::ReadTree };
    let verify = || {
        if let Some(scanned) = attached {
            if Repository::resolve_child_git_dir(ctx.root()?)?.as_ref() != Some(&ctx.repo.layout.git_dir)
                || !scanned.snapshot.unchanged(&ctx.repo.layout.index_file)
            {
                return Err(Error::invalid("attached submodule changed during checkout"));
            }
            let work = fori_work::checkout::Worktree::open(ctx.root()?, &ctx.repo.config)?;
            for (slot, &stat) in scanned.snapshot.index.slots().zip(&scanned.tracked) {
                let entry = scanned.snapshot.index.entry(slot)?;
                let path = fori_core::RepoPath::new(entry.path)?;
                if entry.flags != Default::default()
                    || !matches!(entry.mode, 0o100644 | 0o100755)
                    || stat.is_some_and(|s| s.mode & 0o170000 != 0o100000)
                    || work.blocker(path)?.is_some()
                    || work.stat(path)? != stat
                {
                    return Err(Error::invalid("attached submodule preimage changed or is not a regular file"));
                }
            }
            Ok(())
        } else {
            check_empty_index::<H>(&ctx.repo)
        }
    };
    if attached.is_some() {
        verify()?;
    }
    install(
        ctx,
        objects,
        from,
        to,
        op,
        true,
        Extras {
            recursion: Some(phase),
            preserve_ignored: occupied,
            verify: (occupied || attached.is_some()).then_some(&verify),
            ..Extras::EMPTY
        },
    )
}

fn check_empty_index<H: HashKind>(repo: &Repository) -> Result<()> {
    if !Snapshot::<H>::read(&repo.layout.index_file)?.index.is_empty() {
        return Err(Error::unsupported("reconnect occupied destination with retained submodule index"));
    }
    Ok(())
}
