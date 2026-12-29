//! The driver orders hooks and decides whether an empty draft stops the operation.
//! Keep the published name, not a file handle: a hook or editor can replace it.
use super::{
    hooks::{Hook, Outcome},
    sequence,
};
use crate::{Context, bounded::Budget, config::editor};
use fori_core::{Error, HashKind, Id, Result};
use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};

pub(crate) struct Message {
    name: &'static str,
    path: PathBuf,
}

impl Message {
    fn new(ctx: &Context<'_>, name: &'static str) -> Self {
        Self { name, path: ctx.repo.layout.git_dir.join(name) }
    }

    pub(crate) fn budget() -> Budget {
        Budget::new(64 << 20)
    }

    pub(crate) fn merge_text(ctx: &Context<'_>) -> Result<Vec<u8>> {
        Self::new(ctx, "MERGE_MSG").read()
    }

    pub(crate) fn commit(ctx: &Context<'_>, text: &[u8]) -> Result<Self> {
        Self::budget().charge(text.len())?;
        let draft = Self::new(ctx, "COMMIT_EDITMSG");
        std::fs::write(&draft.path, text).map_err(|e| Error::io("write", &draft.path, e))?;
        Ok(draft)
    }

    pub(crate) fn replay(ctx: &Context<'_>, text: &[u8]) -> Result<Self> {
        Self::budget().charge(text.len())?;
        let draft = Self::new(ctx, "COMMIT_EDITMSG");
        sequence::state(ctx, draft.name, text)?;
        Ok(draft)
    }

    pub(crate) fn merge<H: HashKind>(ctx: &Context<'_>, next: &[Id<H>], no_ff: bool, text: &[u8]) -> Result<Self> {
        Self::budget().charge(text.len())?;
        sequence::pending_merge(ctx, next, no_ff, text)?;
        Ok(Self::new(ctx, "MERGE_MSG"))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn argument(&self, ctx: &Context<'_>) -> Result<&OsStr> {
        Ok(self.path.strip_prefix(ctx.root()?).unwrap_or(&self.path).as_os_str())
    }

    pub(crate) fn prepare_merge(&self, ctx: &Context<'_>, editing: bool) -> Result<Outcome> {
        ctx.hook(Hook::PrepareMergeMessage(self.argument(ctx)?, editing))
    }

    pub(crate) fn prepare(&self, ctx: &Context<'_>) -> Result<Outcome> {
        ctx.hook(Hook::PrepareMessage(&ctx.repo.layout.index_file, self.argument(ctx)?))
    }

    pub(crate) fn verify_merge(&self, ctx: &Context<'_>, editing: bool) -> Result<Outcome> {
        ctx.hook(Hook::MergeMessage(self.argument(ctx)?, editing))
    }

    pub(crate) fn read(&self) -> Result<Vec<u8>> {
        Self::budget().file(&self.path)
    }

    pub(crate) fn edit(&self, ctx: &Context<'_>, prepared: &[u8]) -> Result<Vec<u8>> {
        editor::edit(ctx, self.name, prepared)
    }
}
