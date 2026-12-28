//! Publication is conditional on both stored objects and the locked destinations.
use super::hooks::{Hook, Outcome};
use crate::Context;
use fori_core::{Error, HashKind, ObjectKind, Result};
use fori_refs::{
    Change, Edit, Expected, Follow, LogPolicy, Phase, PreparedUpdate, RefName, RefStore, Transaction, TransactionHook,
};

pub(crate) fn files<H: HashKind>(ctx: &Context<'_>) -> Result<fori_refs::Files<H>> {
    let layout = &ctx.repo.layout;
    let policy = ctx.repo.policies()?;
    Ok(fori_refs::Files::new(&layout.git_dir, &layout.common_dir)
        .with_lock_timeouts(policy.loose_timeout, policy.packed_timeout)
        .with_fsync(policy.storage.fsync_reference))
}

pub(crate) fn tables<H: HashKind>(ctx: &Context<'_>) -> Result<fori_refs::Reftable<H>> {
    let layout = &ctx.repo.layout;
    let policy = ctx.repo.policies()?;
    Ok(fori_refs::Reftable::with_common_dir(&layout.git_dir, &layout.common_dir)
        .with_lock_timeout(policy.table_timeout)
        .with_geometric_factor(policy.geometric_factor)
        .with_fsync(policy.storage.fsync_reference))
}

pub(crate) fn store<H: HashKind>(ctx: &Context<'_>) -> Result<Box<dyn RefStore<H>>> {
    Ok(match ctx.repo.layout.ref_storage {
        fori_repo::RefStorage::Files => Box::new(files::<H>(ctx)?),
        fori_repo::RefStorage::Reftable => Box::new(tables::<H>(ctx)?),
    })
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

struct Move<'a, 'b, H: HashKind> {
    edits: &'a [Edit<'a, H>],
    committer: &'a [u8],
    logs: LogPolicy,
    hook: RefHook<'a, 'b, H>,
}

impl<'a, 'b, H: HashKind> Move<'a, 'b, H> {
    fn checked(ctx: &'a Context<'b>, edits: &'a [Edit<'a, H>], committer: &'a [u8], logs: LogPolicy) -> Result<Self> {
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

    fn prepare(&mut self, refs: &dyn RefStore<H>) -> Result<PreparedUpdate<'_>> {
        refs.prepare(Transaction {
            edits: self.edits,
            committer: self.committer,
            logs: self.logs,
            hook: Some(&mut self.hook),
        })
    }

    fn apply<S: FnOnce() -> Result<()>>(mut self, refs: &dyn RefStore<H>, state: S) -> Result<Moved<S>> {
        self.prepare(refs)?.commit()?;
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

pub(crate) fn publish<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    edits: &[Edit<'_, H>],
    create_log: bool,
) -> Result<()> {
    let committer = ctx.repo.config.committer()?;
    if !create_log {
        return publish_as(ctx, refs, edits, &committer);
    }
    Move::checked(ctx, edits, &committer, LogPolicy::Always)?.apply(refs, || Ok(()))?.finish()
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
                name: RefName::new(name)?,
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
    Move::checked(ctx, edits, committer, log_policy(ctx)?)?.apply(refs, finish)?.finish()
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
