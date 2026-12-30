//! Commit state belongs to the successful move. Cleanup cannot run after a refused update.
use super::{index::Held, refs, sequence};
use crate::{Context, bounded::Budget, prune_packed::Stamp};
use fori_core::{Error, HashKind, Id, Result};
use fori_refs::{Edit, RefName, RefStore, Target};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy)]
pub(crate) enum Replay<H: HashKind> {
    Pick(Id<H>),
    Revert(Id<H>),
}

struct Marker {
    path: PathBuf,
    image: Option<(Stamp, Vec<u8>)>,
}

impl Marker {
    fn read(path: &Path, stamp: Stamp, budget: &mut Budget) -> Result<Vec<u8>> {
        let (bytes, meta) = budget.regular_file(path)?;
        if stamp != Stamp::from_metadata(&meta) || Stamp::get(path)? != Some(stamp) {
            return Err(changed(path));
        }
        Ok(bytes)
    }

    fn check(&self) -> Result<()> {
        match (Stamp::get(&self.path)?, &self.image) {
            (None, None) => Ok(()),
            (Some(now), Some((old, bytes)))
                if now == *old && Self::read(&self.path, now, &mut Budget::new(bytes.len()))? == *bytes =>
            {
                Ok(())
            }
            _ => Err(changed(&self.path)),
        }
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

pub(crate) struct CommitState<H: HashKind> {
    markers: Vec<Marker>,
    journal: Vec<Marker>,
    replay: Option<Replay<H>>,
    auto: Option<Id<H>>,
}

impl<H: HashKind> CommitState<H> {
    pub(crate) fn capture(
        ctx: &Context<'_>,
        store: &dyn RefStore<H>,
        merge: Option<&[u8]>,
        replay: Option<Replay<H>>,
    ) -> Result<Self> {
        let dir = &ctx.repo.layout.git_dir;
        let mut budget = Budget::new(64 << 20);
        let mut capture = |name: &str| -> Result<Marker> {
            let path = dir.join(name);
            let image = Stamp::get(&path)?
                .map(|stamp| Marker::read(&path, stamp, &mut budget).map(|bytes| (stamp, bytes)))
                .transpose()?;
            Ok(Marker { path, image })
        };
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
        Ok(Self { markers, journal, replay, auto: direct(store, b"AUTO_MERGE")? })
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

    fn finish(&self, ctx: &Context<'_>, store: &dyn RefStore<H>, committer: &[u8]) -> Result<()> {
        self.check(store)?;
        if let Some(action) = self.replay {
            sequence::clear_pick_head(ctx, store, matches!(action, Replay::Pick(_)), || self.check(store))?;
            self.check_operation(store, None, self.auto)?;
        }
        // Do not recreate a repository moved by concurrent absorption.
        if !ctx.repo.layout.git_dir.is_dir() {
            return Err(Error::invalid("repository moved during commit"));
        }
        // As in sequencer_post_commit_cleanup, AUTO_MERGE hooks see both the journal and merge files.
        let removed =
            refs::cleanup_auto_merge_checked(ctx, store, committer, || self.check_operation(store, None, self.auto))?;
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
    edit: Edit<'_, H>,
    committer: &[u8],
    candidate: Option<Held>,
    state: CommitState<H>,
) -> Result<()> {
    state.check(store)?;
    let edits = [edit];
    let proposal = refs::Move::checked(ctx, &edits, committer, refs::log_policy(ctx)?)?;
    proposal.apply(
        store,
        || state.check(store),
        || {
            state.finish(ctx, store, committer)?;
            if let Some(index) = candidate {
                index.publish()?;
            }
            Ok(())
        },
    )
}
