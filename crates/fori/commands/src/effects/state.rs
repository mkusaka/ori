//! Commit state belongs to the successful move. Cleanup cannot run after a refused update.
use super::{index::Held, refs};
use crate::Context;
use fori_core::{HashKind, Result};
use fori_refs::{Edit, RefStore};

#[derive(Clone, Copy)]
pub(crate) enum Replay<H: HashKind> {
    Pick(fori_core::Id<H>),
    Revert,
}

pub(crate) fn commit<H: HashKind>(
    ctx: &Context<'_>,
    store: &dyn RefStore<H>,
    edit: Edit<'_, H>,
    committer: &[u8],
    candidate: Option<Held>,
    replay: Option<Replay<H>>,
) -> Result<()> {
    refs::publish_as_then(ctx, store, &[edit], committer, || {
        if let Some(action) = replay {
            super::sequence::finish_pick(ctx, store, matches!(action, Replay::Pick(_)))?;
        }
        // A concurrent absorption can move the entire repository after the
        // ref rename. Do not recreate its old directory to delete AUTO_MERGE.
        if ctx.repo.layout.git_dir.is_dir() {
            refs::cleanup_auto_merge(ctx, store, committer)?;
        }
        // sequencer.c: state file removal is best effort. A late rename error
        // leaves the new HEAD in place, and prevents post-commit notification.
        for name in ["MERGE_HEAD", "MERGE_LABELS", "MERGE_MSG", "MERGE_MODE", "SQUASH_MSG"] {
            let _ = std::fs::remove_file(ctx.repo.layout.git_dir.join(name));
        }
        if let Some(index) = candidate {
            index.publish()?;
        }
        Ok(())
    })
}
