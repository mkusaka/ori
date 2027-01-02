//! Publication is conditional on both stored objects and the locked destinations.
use super::hooks::{Hook, Outcome};
use crate::Context;
use fori_core::{Error, HashKind, ObjectKind, Result};
use fori_refs::{
    Change, Edit, Expected, Follow, LogPolicy, Phase, PreparedUpdate, RefName, RefStore, Transaction, TransactionHook,
};

/// An absent observation means the name must still be missing, never a wildcard.
pub(crate) enum Update<'a, H: HashKind> {
    Observed { target: fori_core::Id<H>, expected: Option<fori_core::Id<H>> },
    Unconditional { reason: Replace<'a, H> },
}

pub(crate) enum Replace<'a, H: HashKind> {
    ForceBranch(fori_core::Id<H>),
    SwitchHead(Change<'a, H>),
}

impl<'a, H: HashKind> Update<'a, H> {
    pub(crate) fn edit(self, name: RefName<'a>, follow: Follow, message: &'a [u8]) -> Edit<'a, H> {
        let (change, expected) = match self {
            Self::Observed { target, expected } => {
                (Change::Set(target), expected.map_or(Expected::Missing, Expected::Id))
            }
            Self::Unconditional { reason } => {
                let change = match reason {
                    Replace::ForceBranch(id) => Change::Set(id),
                    Replace::SwitchHead(change) => change,
                };
                (change, Expected::Any)
            }
        };
        Edit { name, change, expected, follow, message }
    }
}

pub(crate) fn files<H: HashKind>(ctx: &Context<'_>) -> Result<fori_refs::Files<H>> {
    files_at(ctx, ctx.repo.layout.ref_dirs().0)
}

fn files_at<H: HashKind>(ctx: &Context<'_>, dir: &std::path::Path) -> Result<fori_refs::Files<H>> {
    let policy = ctx.repo.policies()?;
    let (_, common) = ctx.repo.layout.ref_dirs();
    let files = fori_refs::Files::new(dir, common)
        .with_lock_timeouts(policy.loose_timeout, policy.packed_timeout)
        .with_shared_repository(policy.storage.shared_repository)
        .with_fsync_method(policy.storage.fsync_reference.then_some(policy.storage.fsync_method));
    Ok(if ctx.repo.config.boolean("core.prefersymlinkrefs", false)? {
        files.prefer_symlinks(symlink_notice)
    } else {
        files
    })
}

fn symlink_notice(linked: bool) {
    static NOTICE: std::sync::Once = std::sync::Once::new();
    if !linked {
        eprintln!("no symlink - falling back to symbolic ref");
    }
    NOTICE.call_once(|| {
        eprintln!(
            "warning: 'core.preferSymlinkRefs=true' is nominated for removal.\n\
hint: The use of symbolic links for symbolic refs is deprecated\n\
hint: and will be removed in Git 3.0. The configuration that\n\
hint: tells Git to use them is thus going away. You can unset\n\
hint: it with:\n\
hint:\n\
hint:\tgit config unset core.preferSymlinkRefs\n\
hint:\n\
hint: Git will then use the textual symref format instead."
        )
    });
}

pub(crate) fn tables<H: HashKind>(ctx: &Context<'_>) -> Result<fori_refs::Reftable<H>> {
    tables_at(ctx, ctx.repo.layout.ref_dirs().0)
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
    let (_, common) = ctx.repo.layout.ref_dirs();
    fori_refs::Reftable::with_common_dir(dir, common)
        .with_lock_timeout(policy.table_timeout)
        .with_geometric_factor(policy.geometric_factor)
        .with_auto_compaction(
            std::env::var_os("GIT_TEST_REFTABLE_AUTOCOMPACTION")
                .map(|value| fori_repo::config_boolean(Some(value.as_encoded_bytes())))
                .transpose()?
                .unwrap_or(true),
        )
        .with_fsync_method(policy.storage.fsync_reference.then_some(policy.storage.fsync_method))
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
    let layout = &ctx.repo.layout;
    let alternate;
    let dir = if layout.ref_payload.is_some() {
        let relative =
            dir.strip_prefix(&layout.common_dir).map_err(|_| Error::invalid("invalid worktree registration"))?;
        alternate = layout.ref_dirs().1.join(relative);
        alternate.as_path()
    } else {
        dir
    };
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

/// Clone publishes the initial advertised names before the ordinary HEAD transactions.
/// Initial transactions have prepare hooks but no committed notification.
pub(crate) fn initialize_refs<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    edits: &[Edit<'_, H>],
    objects: &fori_odb::ObjectStore<H>,
) -> Result<()> {
    if edits.iter().any(|e| !matches!(e.expected, Expected::Missing) || !matches!(e.change, Change::Set(_))) {
        return Err(Error::invalid("initial references must be creations"));
    }
    let committer = ctx.repo.config.reflog_ident()?;
    let mut proposal = Move::checked(ctx, edits, &committer, log_policy(ctx)?)?;
    proposal.hook.initial = true;
    if ctx.repo.layout.ref_storage == fori_repo::RefStorage::Reftable {
        return proposal.apply(refs, || Ok(()), || Ok(()));
    }
    let mut scratch = Vec::new();
    files::<H>(ctx)?.initialize_packed(proposal.transaction(), |id| cached_peel(objects, id, &mut scratch))
}

pub(crate) struct Rejected {
    pub slot: usize,
    pub name: Vec<u8>,
    pub reason: &'static str,
    pub error: Error,
}

struct RefHook<'a, 'b, H: HashKind> {
    ctx: &'a Context<'b>,
    kinds: Vec<Option<ObjectKind>>,
    peeled: Vec<(usize, fori_core::Id<H>)>,
    veto: bool,
    committed: bool,
    initial: bool,
    rejected: Option<Vec<Rejected>>,
}

impl<H: HashKind> TransactionHook for RefHook<'_, '_, H> {
    fn allows_rejections(&self) -> bool {
        self.rejected.is_some()
    }

    fn reject(&mut self, slot: usize, name: &[u8], reason: &'static str, error: Error) -> Result<()> {
        let Some(rows) = &mut self.rejected else { return Err(error) };
        rows.push(Rejected { slot, name: name.to_vec(), reason, error });
        Ok(())
    }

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
        if matches!(phase, Phase::Committed) {
            self.committed = true;
            if self.initial {
                return Ok(());
            }
        }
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

pub(crate) use fori_history::peel_for_cache as cached_peel;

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
        Self::checked_in(ctx, edits, committer, logs, None)
    }

    pub(super) fn checked_in(
        ctx: &'a Context<'b>,
        edits: &'a [Edit<'a, H>],
        committer: &'a [u8],
        logs: LogPolicy,
        existing: Option<&fori_odb::ObjectStore<H>>,
    ) -> Result<Self> {
        let mut objects = None;
        let mut hook = RefHook {
            ctx,
            kinds: Vec::with_capacity(edits.len()),
            peeled: Vec::new(),
            veto: false,
            committed: false,
            initial: false,
            rejected: None,
        };
        let mut scratch = Vec::new();
        for (slot, edit) in edits.iter().enumerate() {
            let kind = if let Change::Set(id) = edit.change {
                let store = match existing.or(objects.as_ref()) {
                    Some(store) => store,
                    None => objects.insert(ctx.objects::<H>()?),
                };
                let kind = store.header(&id)?.0;
                if kind == ObjectKind::Tag {
                    let tables = ctx.repo.layout.ref_storage == fori_repo::RefStorage::Reftable;
                    match cached_peel(store, id, &mut scratch) {
                        Ok(Some(peeled)) if tables => hook.peeled.push((slot, peeled)),
                        Ok(Some(_)) => (),
                        Ok(None) => {
                            // The last tag read declared a different type for its target.
                            let tag = fori_history::Tag::<H>::parse(&scratch)?;
                            let actual = store.header(&tag.target)?.0;
                            eprintln!("error: object {} is a {}, not a {}", tag.target, tag.kind.name(), actual.name());
                        }
                        // The tag itself must exist, but a missing referent only precludes caching its peel.
                        Err(e) if matches!(e.reason(), fori_core::Reason::Missing(target) if *target != id.to_string()) =>
                            {}
                        Err(e) => return Err(e),
                    }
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

    pub(crate) fn allow_rejections(&mut self) {
        self.hook.rejected = Some(Vec::new());
    }

    pub(crate) fn rejections(self) -> Vec<Rejected> {
        self.hook.rejected.unwrap_or_default()
    }

    pub(crate) fn pack_hook(&mut self) -> &mut dyn TransactionHook {
        &mut self.hook
    }

    fn transaction(&mut self) -> Transaction<'_, H> {
        Transaction { edits: self.edits, committer: self.committer, logs: self.logs, hook: Some(&mut self.hook) }
    }

    pub(crate) fn prepare(&mut self, refs: &dyn RefStore<H>) -> Result<PreparedUpdate<'_>> {
        refs.prepare(self.transaction())
    }

    pub(super) fn apply<S: FnOnce() -> Result<()>>(
        mut self,
        refs: &dyn RefStore<H>,
        between: impl FnOnce() -> Result<()>,
        state: S,
    ) -> Result<()> {
        let prepared = self.prepare(refs)?;
        if let Err(error) = between() {
            prepared.abort();
            return Err(error);
        }
        // A failed state cleanup or index rename cannot undo the committed move.
        let result = prepared.commit().and_then(|()| Moved(state).finish());
        if result.as_ref().is_err_and(|error| self.hook.committed || error.is_ref_published()) {
            self.warn_committed_head();
        }
        result
    }

    // A committed hook can move HEAD again. Report the transaction, not a fresh read.
    fn warn_committed_head(&self) {
        let [edit] = self.edits else { return };
        warn_head(edit);
    }
}

pub(crate) fn warn_head<H: HashKind>(edit: &Edit<'_, H>) {
    if edit.name.as_bytes() != b"HEAD" {
        return;
    }
    match (edit.change, edit.expected, edit.follow) {
        (Change::Set(id), Expected::Id(old) | Expected::Direct(old), _) => {
            eprintln!("warning: HEAD was updated to {id} (previously {old}); do not retry");
        }
        (Change::Symbolic(name), Expected::Any, Follow::NoDeref) => {
            let target = String::from_utf8_lossy(name.as_bytes());
            eprintln!("warning: HEAD was updated to {target}; do not retry");
        }
        (Change::Set(id), Expected::Any, Follow::NoDeref) | (Change::Set(id), Expected::Missing, _) => {
            eprintln!("warning: HEAD was updated to {id}; do not retry");
        }
        _ => (),
    }
}

#[must_use]
struct Moved<S>(S);

impl<S: FnOnce() -> Result<()>> Moved<S> {
    fn finish(self) -> Result<()> {
        (self.0)()
    }
}

/// A log-only transaction must neither dereference a symbolic name nor move its tip.
pub(crate) fn write_log<H: HashKind>(
    ctx: &Context<'_>,
    name: RefName<'_>,
    old: fori_core::Id<H>,
    new: fori_core::Id<H>,
    message: &[u8],
) -> Result<()> {
    let committer = ctx.repo.config.reflog_ident()?;
    let mut proposal = Move::<H>::checked(ctx, &[], &committer, log_policy(ctx)?)?;
    let tx = proposal.transaction();
    let prepared = match ctx.repo.layout.ref_storage {
        fori_repo::RefStorage::Files => {
            PreparedUpdate::Files(files::<H>(ctx)?.prepare_log(tx, name, old, new, message)?)
        }
        fori_repo::RefStorage::Reftable => {
            PreparedUpdate::Table(tables::<H>(ctx)?.prepare_log(tx, name, old, new, message)?)
        }
    };
    prepared.commit()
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

pub(crate) fn transfer<H: HashKind>(
    ctx: &Context<'_>,
    edits: &[Edit<'_, H>],
    mode: fori_refs::Relocation,
    between: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let committer = ctx.repo.config.reflog_ident()?;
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
    publish_named_with(ctx, refs, edit, log, || Ok(()))
}

pub(crate) fn publish_named_with<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    edit: Edit<'_, H>,
    log: bool,
    check: impl FnOnce() -> Result<()>,
) -> Result<()> {
    publish_with(ctx,refs,&[edit],log,check).map_err(|error| {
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
) -> Result<Vec<fori_refs::Rejection>> {
    let committer = ctx.repo.config.reflog_ident()?;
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
    let committer = ctx.repo.config.reflog_ident()?;
    let logs = if create_log { LogPolicy::Always } else { log_policy(ctx)? };
    Move::checked(ctx, edits, &committer, logs)?.apply(refs, between, || Ok(()))
}

/// Git refs.c:refs_delete_refs takes names, not the IDs observed for display or ancestry.
pub(crate) struct UnconditionalDelete(pub(crate) Vec<u8>);

pub(crate) fn delete_names<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    names: &[UnconditionalDelete],
    check: impl FnOnce() -> Result<()>,
) -> Result<bool> {
    if names.is_empty() {
        return Ok(true);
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
    if let Err(error) = publish_with(ctx, refs, &edits, false, check) {
        let fori_core::Reason::Locked(path) = error.reason() else { return Err(error) };
        let target = match names {
            [UnconditionalDelete(name)] => format!("reference {}", String::from_utf8_lossy(name)),
            _ => "references".to_owned(),
        };
        if ctx.repo.layout.ref_storage == fori_repo::RefStorage::Reftable {
            eprintln!("error: could not delete {target}: cannot lock references");
        } else {
            let root = ctx.repo.layout.ref_dirs().1;
            let prefix = if *path == root.join("packed-refs.lock") {
                String::new()
            } else {
                let name = path.strip_prefix(root).unwrap_or(path).with_extension("");
                format!("cannot lock ref '{}': ", name.display())
            };
            eprintln!(
                "error: could not delete {target}: {prefix}Unable to create '{}': File exists.\n\n{}",
                path.display(),
                crate::lock_holder(path).as_deref().unwrap_or(
                    "Another git process seems to be running in this repository, or the lock file may be stale"
                )
            );
        }
        return Ok(false);
    }
    Ok(true)
}

// Preserve the porcelain hook's null old ID, but compare the raw target while its lock is held.
pub(crate) fn publish_observed<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    edit: Edit<'_, H>,
    committer: &[u8],
    before: Option<&fori_refs::Target<H>>,
) -> Result<()> {
    try_publish_observed(ctx, refs, edit, committer, before)?
}

/// Branch relocation can collect ordinary HEAD write errors, but a veto must stop it immediately.
pub(crate) fn try_publish_observed<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    edit: Edit<'_, H>,
    committer: &[u8],
    before: Option<&fori_refs::Target<H>>,
) -> Result<Result<()>> {
    let check = || {
        if refs.read(edit.name)?.as_ref() != before {
            return Err(Error::invalid("reference changed during operation"));
        }
        Ok(())
    };
    let edits = [edit];
    let mut proposal = Move::checked(ctx, &edits, committer, log_policy(ctx)?)?;
    try_publish_checked(&mut proposal, refs, check)
}

pub(crate) fn rewrite_with_backup<H: HashKind>(
    ctx: &Context<'_>,
    branch: Edit<'_, H>,
    backup: Edit<'_, H>,
    committer: &[u8],
) -> Result<()> {
    let layout = &ctx.repo.layout;
    let (dir, common) = layout.ref_dirs();
    if layout.ref_storage != fori_repo::RefStorage::Reftable || dir != common {
        return Err(Error::invalid("branch rewrite requires a single reftable stack"));
    }
    let edits = [branch, backup];
    let logs = log_policy(ctx)?;
    let proposal = Move::checked(ctx, &edits, committer, logs)?;
    // The backup stores the original branch tip, even when the rewrite deletes the branch.
    proposal.hook.check_target(1, branch.name.as_bytes())?;
    let hooks = fori_repo::Hooks::new(&ctx.repo)?;
    if hooks.find("reference-transaction").is_some() || hooks.configured("reference-transaction")?.next().is_some() {
        return Err(Error::invalid("reference transaction hook appeared during branch rewrite"));
    }
    tables(ctx)?.rewrite_with_backup(branch, backup, committer, logs)
}

pub(crate) fn publish_as<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    edits: &[Edit<'_, H>],
    committer: &[u8],
) -> Result<()> {
    publish_as_then(ctx, refs, edits, committer, || Ok(()))
}

/// A replay has the repository open already. Reuse its reader, but check
/// each target again at the same boundary as an individual update.
pub(crate) fn publish_as_in<H: HashKind>(
    ctx: &Context<'_>,
    objects: &fori_odb::ObjectStore<H>,
    refs: &dyn RefStore<H>,
    edits: &[Edit<'_, H>],
    committer: &[u8],
    between: impl FnOnce() -> Result<()>,
) -> Result<()> {
    Move::checked_in(ctx, edits, committer, log_policy(ctx)?, Some(objects))?.apply(refs, between, || Ok(()))
}

pub(crate) fn publish_as_then<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    edits: &[Edit<'_, H>],
    committer: &[u8],
    finish: impl FnOnce() -> Result<()>,
) -> Result<()> {
    Move::checked(ctx, edits, committer, log_policy(ctx)?)?.apply(refs, || Ok(()), finish)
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
    try_publish_checked(&mut proposal, refs, || Ok(()))
}

fn try_publish_checked<H: HashKind>(
    proposal: &mut Move<'_, '_, H>,
    refs: &dyn RefStore<H>,
    check: impl FnOnce() -> Result<()>,
) -> Result<Result<()>> {
    let result = match proposal.prepare(refs) {
        Ok(prepared) => {
            if let Err(error) = check() {
                prepared.abort();
                return Err(error);
            }
            prepared.commit()
        }
        Err(error) => Err(error),
    };
    if proposal.hook.veto {
        result?;
        return Err(Error::invalid("ref update vetoed"));
    }
    if result.as_ref().is_err_and(|error| proposal.hook.committed || error.is_ref_published()) {
        proposal.warn_committed_head();
    }
    Ok(result)
}

pub(crate) fn cleanup_auto_merge<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    committer: &[u8],
) -> Result<()> {
    cleanup_auto_merge_checked(ctx, refs, committer, false, || Ok(())).map(|_| ())
}

pub(super) fn cleanup_auto_merge_checked<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    committer: &[u8],
    after_commit_or_ff: bool,
    check: impl FnOnce() -> Result<()>,
) -> Result<bool> {
    let edits = [Edit {
        name: RefName::new(b"AUTO_MERGE")?,
        expected: Expected::Any,
        change: Change::Delete,
        follow: Follow::NoDeref,
        message: b"",
    }];
    let mut proposal = Move::checked(ctx, &edits, committer, log_policy(ctx)?)?;
    match try_publish_checked(&mut proposal, refs, check)? {
        Ok(()) => Ok(true),
        // Git ignores release of the unused list guard for an absent AUTO_MERGE.
        // Never downgrade a failed write, veto or post-publication compaction.
        Err(error)
            if after_commit_or_ff
                && proposal.hook.committed
                && !error.is_ref_published()
                && ctx.repo.layout.ref_storage == fori_repo::RefStorage::Reftable
                && matches!(error.reason(), fori_core::Reason::Io { action: "close", .. })
                && refs.read(edits[0].name)?.is_none() =>
        {
            eprintln!("warning: AUTO_MERGE was already absent: {error}");
            Ok(true)
        }
        Err(error) if matches!(error.reason(), fori_core::Reason::Io { .. }) => Err(error),
        Err(_) => Ok(false),
    }
}
