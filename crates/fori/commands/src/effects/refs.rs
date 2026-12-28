//! Publication is conditional on both stored objects and the locked destinations.
use super::hooks::{Hook, Outcome};
use crate::Context;
use fori_core::{Error, HashKind, ObjectKind, Result};
use fori_refs::{
    Change, Edit, Expected, Follow, LogPolicy, Phase, PreparedUpdate, RefName, RefStore, Transaction, TransactionHook,
};

pub(crate) fn store<H: HashKind>(ctx: &Context<'_>) -> Result<Box<dyn RefStore<H>>> {
    let layout = &ctx.repo.layout;
    let policy = ctx.repo.policies()?;
    let sync = policy.storage.fsync_reference;
    Ok(match layout.ref_storage {
        fori_repo::RefStorage::Files => Box::new(
            fori_refs::Files::new(&layout.git_dir, &layout.common_dir)
                .with_lock_timeouts(policy.loose_timeout, policy.packed_timeout)
                .with_fsync(sync),
        ),
        fori_repo::RefStorage::Reftable => Box::new(
            fori_refs::Reftable::with_common_dir(&layout.git_dir, &layout.common_dir)
                .with_lock_timeout(policy.table_timeout)
                .with_geometric_factor(policy.geometric_factor)
                .with_fsync(sync),
        ),
    })
}

struct RefHook<'a, 'b> {
    ctx: &'a Context<'b>,
    kinds: Vec<Option<ObjectKind>>,
    veto: bool,
}

impl TransactionHook for RefHook<'_, '_> {
    fn check_target(&self, slot: usize, name: &[u8]) -> Result<()> {
        let kind = self.kinds.get(slot).ok_or_else(|| Error::invalid("unknown reference edit"))?;
        if kind.is_some_and(|k| k != ObjectKind::Commit) && (name == b"HEAD" || name.starts_with(b"refs/heads/")) {
            return Err(Error::invalid("cannot update branch with non-commit object"));
        }
        Ok(())
    }

    fn run(&mut self, phase: Phase, input: &[u8]) -> Result<()> {
        if self.ctx.hook(Hook::Reference(phase, input))? == Outcome::Veto {
            self.veto = true;
            return Err(Error::invalid("ref updates aborted by hook"));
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
    hook: RefHook<'a, 'b>,
}

impl<'a, 'b, H: HashKind> Move<'a, 'b, H> {
    fn checked(ctx: &'a Context<'b>, edits: &'a [Edit<'a, H>], committer: &'a [u8], logs: LogPolicy) -> Result<Self> {
        let mut objects = None;
        let mut hook = RefHook { ctx, kinds: Vec::with_capacity(edits.len()), veto: false };
        for (slot, edit) in edits.iter().enumerate() {
            let kind = if let Change::Set(id) = edit.change {
                let store = match &objects {
                    Some(store) => store,
                    None => objects.insert(ctx.objects::<H>()?),
                };
                Some(store.header(&id)?.0)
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

    fn apply(mut self, refs: &dyn RefStore<H>) -> Result<Moved> {
        self.prepare(refs)?.commit()?;
        Ok(Moved(()))
    }
}

#[must_use]
struct Moved(());

impl Moved {
    fn finish(self, state: impl FnOnce() -> Result<()>) -> Result<()> {
        state()
    }
}

pub(crate) fn publish<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    edits: &[Edit<'_, H>],
    create_log: bool,
) -> Result<()> {
    let logs = if create_log { LogPolicy::Always } else { log_policy(ctx)? };
    Move::checked(ctx, edits, &ctx.repo.config.committer()?, logs)?.apply(refs)?.finish(|| Ok(()))
}

pub(crate) fn publish_as<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    edits: &[Edit<'_, H>],
    committer: &[u8],
) -> Result<()> {
    Move::checked(ctx, edits, committer, log_policy(ctx)?)?.apply(refs)?.finish(|| Ok(()))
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
    let mut removal = Move::checked(ctx, &edits, committer, log_policy(ctx)?)?;
    let result = removal.prepare(refs).and_then(PreparedUpdate::commit);
    if removal.hook.veto { result } else { Ok(()) }
}
