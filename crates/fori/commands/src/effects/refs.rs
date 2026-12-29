//! Publication is conditional on both stored objects and the locked destinations.
use super::hooks::{Hook, Outcome};
use crate::Context;
use fori_core::{Error, HashKind, ObjectKind, Result};
use fori_refs::{
    Change, Edit, Expected, Follow, LogPolicy, Phase, PreparedUpdate, RefName, RefStore, Transaction, TransactionHook,
};

pub(crate) fn files<H: HashKind>(ctx: &Context<'_>) -> Result<fori_refs::Files<H>> {
    files_at(ctx, &ctx.repo.layout.git_dir)
}

fn files_at<H: HashKind>(ctx: &Context<'_>, dir: &std::path::Path) -> Result<fori_refs::Files<H>> {
    let policy = ctx.repo.policies()?;
    Ok(fori_refs::Files::new(dir, &ctx.repo.layout.common_dir)
        .with_lock_timeouts(policy.loose_timeout, policy.packed_timeout)
        .with_shared_repository(policy.storage.shared_repository)
        .with_fsync(policy.storage.fsync_reference))
}

pub(crate) fn tables<H: HashKind>(ctx: &Context<'_>) -> Result<fori_refs::Reftable<H>> {
    tables_at(ctx, &ctx.repo.layout.git_dir)
}

fn tables_at<H: HashKind>(ctx: &Context<'_>, dir: &std::path::Path) -> Result<fori_refs::Reftable<H>> {
    let config = &ctx.repo.config;
    if config.integer("reftable.geometricfactor", 2)? > 255 {
        return Err(Error::invalid("reftable geometric factor cannot exceed 255"));
    }
    if config.integer("reftable.locktimeout", 100)? < -1 {
        return Err(Error::invalid("reftable lock timeout does not support negative values other than -1"));
    }
    let policy = ctx.repo.policies()?;
    fori_refs::Reftable::with_common_dir(dir, &ctx.repo.layout.common_dir)
        .with_lock_timeout(policy.table_timeout)
        .with_geometric_factor(policy.geometric_factor)
        .with_fsync(policy.storage.fsync_reference)
        .with_write_options(
            policy.storage.shared_repository,
            config.integer("reftable.blocksize", 0)?,
            config.integer("reftable.restartinterval", 0)?,
            config.boolean("reftable.indexobjects", true)?,
        )
}

pub(crate) fn store<H: HashKind>(ctx: &Context<'_>) -> Result<Box<dyn RefStore<H>>> {
    worktree_store(ctx, &ctx.repo.layout.git_dir)
}

pub(crate) fn worktree_store<H: HashKind>(ctx: &Context<'_>, dir: &std::path::Path) -> Result<Box<dyn RefStore<H>>> {
    Ok(match ctx.repo.layout.ref_storage {
        fori_repo::RefStorage::Files => Box::new(files_at::<H>(ctx, dir)?),
        fori_repo::RefStorage::Reftable => Box::new(tables_at::<H>(ctx, dir)?),
    })
}

/// Bootstrap the unborn HEAD before discovery can construct a Context.
/// No old reference or reflog may be replaced by this operation.
pub(crate) fn initialize<H: HashKind>(
    dir: &std::path::Path,
    storage: fori_repo::RefStorage,
    head: RefName<'_>,
) -> Result<()> {
    let store: Box<dyn RefStore<H>> = match storage {
        fori_repo::RefStorage::Files => Box::new(fori_refs::Files::new(dir, dir)),
        fori_repo::RefStorage::Reftable => Box::new(fori_refs::Reftable::new(dir)),
    };
    let name = RefName::new(b"HEAD")?;
    let mut page = fori_refs::RefPage::default();
    store.read_batch(fori_refs::Query::Prefix { prefix: b"refs/", after: None }, &mut page)?;
    if page.rows().next().is_some() || store.read(name)?.is_some() {
        return Err(Error::invalid("reference store is not empty"));
    }
    let edits = [Edit {
        name,
        change: Change::Symbolic(head),
        expected: Expected::Missing,
        follow: Follow::NoDeref,
        message: b"",
    }];
    let prepared = store.prepare(Transaction {
        edits: &edits,
        committer: b"init <init> 0 +0000",
        logs: LogPolicy::Existing,
        hook: None,
    })?;
    prepared.commit()
}

/// Clone seeds a fresh store without creating tracking reflogs. Later HEAD
/// and branch updates use the normal log policy.
pub(crate) fn initialize_refs<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    edits: &[Edit<'_, H>],
    objects: &fori_odb::ObjectStore<H>,
) -> Result<()> {
    if edits.iter().any(|e| !matches!(e.expected, Expected::Missing) || !matches!(e.change, Change::Set(_))) {
        return Err(Error::invalid("initial references must be creations"));
    }
    let committer = ctx.repo.config.committer()?;
    let remotes = ctx.repo.layout.common_dir.join("refs/remotes");
    let existed = remotes.try_exists().map_err(|e| Error::io("inspect", &remotes, e))?;
    Move::checked(ctx, edits, &committer, LogPolicy::Existing)?.apply(refs, || Ok(()), || Ok(()))?.finish()?;
    let mut scratch = Vec::new();
    files::<H>(ctx)?.pack_refs(|id| {
        let (peeled, _) = fori_history::peel(objects, id, fori_history::Peel::Tags, &mut scratch)?;
        Ok((id != peeled).then_some(peeled))
    })?;
    // Packing preserves namespace roots. A fresh clone did not have this
    // one unless supplied by its template; remove only an empty directory.
    if !existed {
        let _ = std::fs::remove_dir(remotes);
    }
    Ok(())
}

struct RefHook<'a, 'b, H: HashKind> {
    ctx: &'a Context<'b>,
    kinds: Vec<Option<ObjectKind>>,
    peeled: Vec<(usize, fori_core::Id<H>)>,
    veto: bool,
}

impl<H: HashKind> TransactionHook for RefHook<'_, '_, H> {
    fn peeled(&self, slot: usize) -> Option<&[u8]> {
        let index = self.peeled.binary_search_by_key(&slot, |(i, _)| *i).ok()?;
        Some(self.peeled.get(index)?.1.as_bytes())
    }

    fn check_target(&self, slot: usize, name: &[u8]) -> Result<()> {
        let kind = self.kinds.get(slot).ok_or_else(|| Error::invalid("unknown reference edit"))?;
        if kind.is_some_and(|k| k != ObjectKind::Commit) && (name == b"HEAD" || name.starts_with(b"refs/heads/")) {
            return Err(Error::invalid("cannot update branch with non-commit object"));
        }
        Ok(())
    }

    fn run(&mut self, phase: Phase, input: &[u8]) -> Result<()> {
        if self.ctx.hook(Hook::Reference(phase, input))? == Outcome::Veto {
            let phase = match phase {
                Phase::Preparing => "preparing",
                Phase::Prepared => "prepared",
                Phase::Committed | Phase::Aborted => return Ok(()),
            };
            self.veto = true;
            // Git refs.c: transaction veto diagnostic.
            return Err(Error::invalid(format!(
                "in '{phase}' phase, update aborted by the reference-transaction hook"
            )));
        }
        Ok(())
    }
}

pub(crate) fn log_policy(ctx: &Context<'_>) -> Result<LogPolicy> {
    let default = ctx.repo.layout.worktree.is_some();
    Ok(match ctx.repo.config.get("core.logallrefupdates") {
        Some(v) if v.eq_ignore_ascii_case(b"always") => LogPolicy::Always,
        _ if ctx.repo.config.boolean("core.logallrefupdates", default)? => LogPolicy::Normal,
        _ => LogPolicy::Existing,
    })
}

pub(crate) struct Move<'a, 'b, H: HashKind> {
    edits: &'a [Edit<'a, H>],
    committer: &'a [u8],
    logs: LogPolicy,
    hook: RefHook<'a, 'b, H>,
}

impl<'a, 'b, H: HashKind> Move<'a, 'b, H> {
    pub(crate) fn checked(
        ctx: &'a Context<'b>,
        edits: &'a [Edit<'a, H>],
        committer: &'a [u8],
        logs: LogPolicy,
    ) -> Result<Self> {
        let mut objects = None;
        let mut hook = RefHook { ctx, kinds: Vec::with_capacity(edits.len()), peeled: Vec::new(), veto: false };
        let mut scratch = Vec::new();
        for (slot, edit) in edits.iter().enumerate() {
            let kind = if let Change::Set(id) = edit.change {
                let store = match &objects {
                    Some(store) => store,
                    None => objects.insert(ctx.objects::<H>()?),
                };
                let kind = store.header(&id)?.0;
                if kind == ObjectKind::Tag && ctx.repo.layout.ref_storage == fori_repo::RefStorage::Reftable {
                    let (peeled, _) = fori_history::peel(store, id, fori_history::Peel::Tags, &mut scratch)?;
                    hook.peeled.push((slot, peeled));
                }
                Some(kind)
            } else {
                None
            };
            hook.kinds.push(kind);
            hook.check_target(slot, edit.name.as_bytes())?;
        }
        Ok(Self { edits, committer, logs, hook })
    }

    fn transaction(&mut self) -> Transaction<'_, H> {
        Transaction { edits: self.edits, committer: self.committer, logs: self.logs, hook: Some(&mut self.hook) }
    }

    pub(crate) fn prepare(&mut self, refs: &dyn RefStore<H>) -> Result<PreparedUpdate<'_>> {
        refs.prepare(self.transaction())
    }

    fn apply<S: FnOnce() -> Result<()>>(
        mut self,
        refs: &dyn RefStore<H>,
        between: impl FnOnce() -> Result<()>,
        state: S,
    ) -> Result<Moved<S>> {
        let prepared = self.prepare(refs)?;
        if let Err(error) = between() {
            prepared.abort();
            return Err(error);
        }
        prepared.commit()?;
        Ok(Moved(state))
    }
}

#[must_use]
struct Moved<S>(S);

impl<S: FnOnce() -> Result<()>> Moved<S> {
    fn finish(self) -> Result<()> {
        (self.0)()
    }
}

/// Copy or transfer a direct branch together with its historical log records.
pub(crate) fn relocate<H: HashKind>(ctx: &Context<'_>, edits: &[Edit<'_, H>]) -> Result<()> {
    transfer(ctx, edits, fori_refs::Relocation::Branch, || Ok(()))
}

pub(crate) fn relocate_with<H: HashKind>(
    ctx: &Context<'_>,
    edits: &[Edit<'_, H>],
    between: impl FnOnce() -> Result<()>,
) -> Result<()> {
    transfer(ctx, edits, fori_refs::Relocation::Transaction, between)
}

fn transfer<H: HashKind>(
    ctx: &Context<'_>,
    edits: &[Edit<'_, H>],
    mode: fori_refs::Relocation,
    between: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let committer = ctx.repo.config.committer()?;
    let mut proposal = Move::checked(ctx, edits, &committer, log_policy(ctx)?)?;
    let tx = Transaction {
        edits: proposal.edits,
        committer: proposal.committer,
        logs: proposal.logs,
        hook: Some(&mut proposal.hook),
    };
    let prepared = match ctx.repo.layout.ref_storage {
        fori_repo::RefStorage::Files => PreparedUpdate::Files(files::<H>(ctx)?.prepare_relocation(tx, mode)?),
        fori_repo::RefStorage::Reftable => PreparedUpdate::Table(tables::<H>(ctx)?.prepare_relocation(tx, mode)?),
    };
    if let Err(e) = between() {
        prepared.abort();
        return Err(e);
    }
    prepared.commit()
}

/// Porcelain names the ref whose lock failed. Batch callers need the
/// structured lock error instead, to report individual rejected updates.
pub(crate) fn publish_named<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    edit: Edit<'_, H>,
    log: bool,
) -> Result<()> {
    publish(ctx,refs,&[edit],log).map_err(|error| {
        let fori_core::Reason::Locked(path)=error.reason() else {return error};
        if ctx.repo.layout.ref_storage == fori_repo::RefStorage::Reftable {return Error::invalid("cannot lock references");}
        // Git lockfile.c:unable_to_lock_message, with files-backend.c's context.
        Error::invalid(format!("cannot lock ref '{}': Unable to create '{}': File exists.\n\nAnother git process seems to be running in this repository, or the lock file may be stale",String::from_utf8_lossy(edit.name.as_bytes()),path.display()))
    })
}

/// Non-atomic fetch reports rejected loose lock paths only after committing
/// the other updates. A hook veto or commit error must never trigger a retry.
pub(crate) fn publish_partial<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    edits: &[Edit<'_, H>],
) -> Result<Vec<std::path::PathBuf>> {
    let committer = ctx.repo.config.committer()?;
    let mut proposal = Move::checked(ctx, edits, &committer, log_policy(ctx)?)?;
    let (prepared, locked) = refs.prepare_partial(proposal.transaction())?;
    prepared.commit()?;
    Ok(locked)
}

pub(crate) fn publish<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    edits: &[Edit<'_, H>],
    create_log: bool,
) -> Result<()> {
    publish_with(ctx, refs, edits, create_log, || Ok(()))
}

/// Remote rename installs the new tracking configuration while refs are locked:
/// the prepared hook must see the old mapping and the committed hook the new one.
pub(crate) fn publish_with<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    edits: &[Edit<'_, H>],
    create_log: bool,
    between: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let committer = ctx.repo.config.committer()?;
    let logs = if create_log { LogPolicy::Always } else { log_policy(ctx)? };
    Move::checked(ctx, edits, &committer, logs)?.apply(refs, between, || Ok(()))?.finish()
}

/// Git refs.c:refs_delete_refs takes names, not the IDs observed for display or ancestry.
pub(crate) struct UnconditionalDelete(pub(crate) Vec<u8>);

pub(crate) fn delete_names<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    names: &[UnconditionalDelete],
) -> Result<()> {
    if names.is_empty() {
        return Ok(());
    }
    let edits = names
        .iter()
        .map(|UnconditionalDelete(name)| {
            Ok(Edit {
                name: RefName::for_deletion(name)?,
                expected: Expected::Any,
                change: Change::Delete,
                follow: Follow::NoDeref,
                message: b"",
            })
        })
        .collect::<Result<Vec<_>>>()?;
    publish(ctx, refs, &edits, false)
}

pub(crate) fn publish_as<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    edits: &[Edit<'_, H>],
    committer: &[u8],
) -> Result<()> {
    publish_as_then(ctx, refs, edits, committer, || Ok(()))
}

pub(crate) fn publish_as_then<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    edits: &[Edit<'_, H>],
    committer: &[u8],
    finish: impl FnOnce() -> Result<()>,
) -> Result<()> {
    Move::checked(ctx, edits, committer, log_policy(ctx)?)?.apply(refs, || Ok(()), finish)?.finish()
}

/// Only a backend write error may be treated as best effort. Validation and
/// the transaction hook's refusal always stop the enclosing operation.
pub(crate) fn try_publish_as<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    edits: &[Edit<'_, H>],
    committer: &[u8],
) -> Result<Result<()>> {
    let mut proposal = Move::checked(ctx, edits, committer, log_policy(ctx)?)?;
    let result = proposal.prepare(refs).and_then(PreparedUpdate::commit);
    if proposal.hook.veto {
        result?;
        return Err(Error::invalid("ref update vetoed"));
    }
    Ok(result)
}

pub(crate) fn cleanup_auto_merge<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    committer: &[u8],
) -> Result<()> {
    let edits = [Edit {
        name: RefName::new(b"AUTO_MERGE")?,
        expected: Expected::Any,
        change: Change::Delete,
        follow: Follow::NoDeref,
        message: b"",
    }];
    // sequencer.c: cleanup is best effort except for a transaction hook veto.
    let _ = try_publish_as(ctx, refs, &edits, committer)?;
    Ok(())
}
