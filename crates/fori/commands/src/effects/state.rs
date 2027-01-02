//! Commit state belongs to the successful move. Cleanup cannot run after a refused update.
use super::{index::Held, refs, sequence};
use crate::{Context, bounded::Budget, prune_packed::Stamp};
use fori_core::{Error, HashKind, Id, Result};
use fori_refs::{Edit, LogPolicy, RefName, RefStore, Resolved, Target};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy)]
pub(crate) enum Replay<H: HashKind> {
    Pick(Id<H>),
    Revert(Id<H>),
}

pub(super) struct Marker {
    path: PathBuf,
    image: Option<(Stamp, Vec<u8>)>,
}

impl Marker {
    pub(super) fn capture(path: PathBuf, budget: &mut Budget) -> Result<Self> {
        let image =
            Stamp::get(&path)?.map(|stamp| Self::read(&path, stamp, budget).map(|bytes| (stamp, bytes))).transpose()?;
        Ok(Self { path, image })
    }

    pub(super) fn absent(&self) -> bool {
        self.image.is_none()
    }

    pub(super) fn unchanged(&self) -> Result<bool> {
        match (Stamp::get(&self.path)?, &self.image) {
            (None, None) => Ok(true),
            (Some(now), Some((old, bytes))) if now == *old => {
                Ok(Self::read(&self.path, now, &mut Budget::new(bytes.len()))? == *bytes)
            }
            _ => Ok(false),
        }
    }

    fn read(path: &Path, stamp: Stamp, budget: &mut Budget) -> Result<Vec<u8>> {
        let (bytes, meta) = budget.regular_file(path)?;
        if stamp != Stamp::from_metadata(&meta) || Stamp::get(path)? != Some(stamp) {
            return Err(changed(path));
        }
        Ok(bytes)
    }

    fn check(&self) -> Result<()> {
        if self.unchanged()? { Ok(()) } else { Err(changed(&self.path)) }
    }
}

fn changed(path: &Path) -> Error {
    Error::invalid(format!("'{}' changed during commit", path.display()))
}

fn direct<H: HashKind>(store: &dyn RefStore<H>, name: &[u8]) -> Result<Option<Id<H>>> {
    match store.read(RefName::new(name)?)? {
        Some(Target::Direct(id, _)) => Ok(Some(id)),
        Some(Target::Symbolic(_)) => Err(Error::invalid("symbolic operation head during commit")),
        None => Ok(None),
    }
}

pub(crate) struct CommitState<'a, H: HashKind> {
    head: &'a Resolved<H>,
    markers: Vec<Marker>,
    journal: Vec<Marker>,
    replay: Option<Replay<H>>,
    auto: Option<Id<H>>,
    logs: LogPolicy,
}

impl<'a, H: HashKind> CommitState<'a, H> {
    pub(crate) fn capture(
        ctx: &Context<'_>,
        store: &dyn RefStore<H>,
        head: &'a Resolved<H>,
        merge: Option<&[u8]>,
        replay: Option<Replay<H>>,
    ) -> Result<Self> {
        let dir = &ctx.repo.layout.git_dir;
        let mut budget = Budget::new(64 << 20);
        let mut capture = |name: &str| Marker::capture(dir.join(name), &mut budget);
        let markers = ["MERGE_HEAD", "MERGE_LABELS", "MERGE_MSG", "MERGE_MODE", "SQUASH_MSG"]
            .into_iter()
            .map(&mut capture)
            .collect::<Result<Vec<_>>>()?;
        if markers[0].image.as_ref().map(|(_, bytes)| bytes.as_slice()) != merge {
            return Err(Error::invalid("MERGE_HEAD changed during commit"));
        }
        let journal = if replay.is_some() {
            sequence::check_journal(&dir.join("sequencer"), None)?;
            ["sequencer/todo", "sequencer/head", "sequencer/opts", "sequencer/abort-safety"]
                .into_iter()
                .map(capture)
                .collect::<Result<_>>()?
        } else {
            Vec::new()
        };
        Ok(Self { head, markers, journal, replay, auto: direct(store, b"AUTO_MERGE")?, logs: refs::log_policy(ctx)? })
    }

    fn before_move(&self, store: &dyn RefStore<H>) -> Result<()> {
        self.check(store)?;
        // Equal tips (including two unborn branches) do not identify the intended checkout.
        let now = store.resolve(RefName::new(b"HEAD")?)?;
        if now.name != self.head.name || now.id != self.head.id {
            return Err(Error::invalid("HEAD changed during commit"));
        }
        Ok(())
    }

    fn check_heads(&self, store: &dyn RefStore<H>, replay: Option<Replay<H>>, auto: Option<Id<H>>) -> Result<()> {
        let (pick, revert) = match replay {
            Some(Replay::Pick(id)) => (Some(id), None),
            Some(Replay::Revert(id)) => (None, Some(id)),
            None => (None, None),
        };
        if direct(store, b"CHERRY_PICK_HEAD")? != pick
            || direct(store, b"REVERT_HEAD")? != revert
            || direct(store, b"AUTO_MERGE")? != auto
        {
            return Err(Error::invalid("operation head changed during commit"));
        }
        self.markers.iter().try_for_each(Marker::check)
    }

    fn check_journal(&self) -> Result<()> {
        if let Some(todo) = self.journal.first() {
            let dir = todo.path.parent().ok_or_else(|| Error::invalid("invalid sequencer path"))?;
            sequence::check_journal(dir, None)?;
            self.journal.iter().try_for_each(Marker::check)?;
        }
        Ok(())
    }

    fn check(&self, store: &dyn RefStore<H>) -> Result<()> {
        self.check_operation(store, self.replay, self.auto)
    }

    fn check_operation(&self, store: &dyn RefStore<H>, replay: Option<Replay<H>>, auto: Option<Id<H>>) -> Result<()> {
        for marker in &self.markers {
            let lock = marker.path.with_extension("lock");
            if Stamp::get(&lock)?.is_some() {
                return Err(fori_core::Reason::Locked(lock).into());
            }
        }
        self.check_heads(store, replay, auto)?;
        self.check_journal()
    }

    fn finish(&self, ctx: &Context<'_>, store: &dyn RefStore<H>, committer: &[u8], pending_index: bool) -> Result<()> {
        self.check(store)?;
        if let Some(action) = self.replay {
            sequence::clear_pick_head(ctx, store, matches!(action, Replay::Pick(_)), || self.check(store))?;
            self.check_operation(store, None, self.auto)?;
        }
        // A concurrent absorption can move the published branch and logs. Never recreate its old admin.
        let dir = &ctx.repo.layout.git_dir;
        match dir.symlink_metadata() {
            Ok(meta) if meta.is_dir() => {}
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    && !pending_index
                    && self.replay.is_none()
                    && self.auto.is_none()
                    && self.markers.iter().all(|m| m.image.is_none()) =>
            {
                return Ok(());
            }
            Err(e) => return Err(Error::io("inspect", dir, e)),
            Ok(_) => return Err(Error::invalid("repository moved during commit")),
        }
        // As in sequencer_post_commit_cleanup, AUTO_MERGE hooks see both the journal and merge files.
        let removed = refs::cleanup_auto_merge_checked(
            ctx,
            store,
            committer,
            self.auto.is_none() && self.replay.is_none(),
            || self.check_operation(store, None, self.auto),
        )?;
        let auto = if removed { None } else { self.auto };
        if self.replay.is_some() {
            self.check_operation(store, None, auto)?;
            sequence::finish_pick_journal(ctx, || self.check_operation(store, None, auto))?;
        }
        let paths = self.markers.iter().filter(|m| m.image.is_some()).map(|m| m.path.clone());
        sequence::remove_checked(paths, || self.check_heads(store, None, auto))
    }
}

pub(crate) fn commit<H: HashKind>(
    ctx: &Context<'_>,
    store: &dyn RefStore<H>,
    objects: &fori_odb::ObjectStore<H>,
    edit: Edit<'_, H>,
    committer: &[u8],
    candidate: Option<Held>,
    state: CommitState<'_, H>,
) -> Result<()> {
    let _phase = fori_core::trace::region("commit", "refs");
    state.before_move(store)?;
    // The prepared hook can still veto. Only the post-commit callback consumes the index.
    let candidate = std::cell::RefCell::new(candidate);
    let check_index = || {
        if let Some(index) = candidate.borrow().as_ref() {
            index.check(ctx)?;
        }
        Ok(())
    };
    check_index()?;
    let edits = [edit];
    let proposal = refs::Move::checked_in(ctx, &edits, committer, state.logs, Some(objects))?;
    proposal.apply(
        store,
        || {
            state.before_move(store)?;
            check_index()
        },
        || {
            check_index()?;
            let candidate = candidate.take();
            state.finish(ctx, store, committer, candidate.is_some())?;
            if let Some(index) = candidate {
                let _phase = fori_core::trace::region("commit", "index-write");
                index.publish(ctx)?;
            }
            Ok(())
        },
    )
}
