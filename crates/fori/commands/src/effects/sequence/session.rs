//! Operation-specific state: cleanup after switching is best effort, reset is not.
use crate::Context;
use fori_core::{Error, HashKind, Id, Result};
use std::{fs, path::PathBuf};

pub(crate) struct RebaseDir(PathBuf);
impl RebaseDir {
    fn at(ctx: &Context<'_>) -> Self {
        Self(ctx.repo.layout.git_dir.join("rebase-merge"))
    }
    pub(crate) fn create(ctx: &Context<'_>) -> Result<()> {
        let Self(dir) = Self::at(ctx);
        fs::create_dir(&dir).map_err(|e| Error::io("mkdir", dir, e))
    }
    pub(crate) fn create_saved(ctx: &Context<'_>, receipt: &[u8]) -> Result<()> {
        // Pin before publishing the journal name. Only rmdir our still-empty inode.
        let parent = crate::effects::claim::Claimed::create(&ctx.repo.layout.git_dir)?;
        let mut dir = parent.checkout()?;
        dir.move_to(&Self::at(ctx).0)?;
        parent.release_container();
        let result = super::state(ctx, "rebase-merge/autostash", receipt);
        if result.is_err() {
            dir.release_container();
        } else {
            dir.retain();
        }
        result
    }
    pub(crate) fn finish_saved<H: HashKind>(ctx: &Context<'_>, id: Id<H>, apply: bool) -> Result<()> {
        let dir = ctx.repo.layout.git_dir.join(if apply { "rebase-apply" } else { "rebase-merge" });
        super::cleanup::inspect(&dir, Some(&["autostash"]))?.with_autostash(Some(id)).retire()
    }
}

pub(crate) fn after_switch(ctx: &Context<'_>, conflict: bool) {
    for file in ["SQUASH_MSG", "MERGE_HEAD", "MERGE_LABELS", "MERGE_RR", "MERGE_MSG", "MERGE_MODE"] {
        if !conflict || file != "MERGE_LABELS" {
            let _ = std::fs::remove_file(ctx.repo.layout.git_dir.join(file));
        }
    }
}
pub(crate) fn bisect_checked(ctx: &Context<'_>, unexpected: bool) -> Result<()> {
    // Git creates the ancestry sentinel privately, unlike the other state files.
    let dir = &ctx.repo.layout.git_dir;
    let sentinel = dir.join("BISECT_ANCESTORS_OK");
    if !sentinel.exists() || unexpected {
        fori_core::TempFile::new(dir, 0o600)?.persist(&sentinel)?;
    }
    Ok(())
}
pub(super) const BISECT_FILES: [&str; 8] = [
    "BISECT_ANCESTORS_OK",
    "BISECT_LOG",
    "BISECT_RUN",
    "BISECT_NAMES",
    "BISECT_TERMS",
    "BISECT_FIRST_PARENT",
    "BISECT_RESET_WHEN_FOUND",
    "BISECT_START",
];

pub(crate) fn reset_bisect(ctx: &Context<'_>) -> Result<()> {
    for name in BISECT_FILES {
        let path = ctx.repo.layout.git_dir.join(name);
        if let Err(error) = std::fs::remove_file(&path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(Error::io("remove", path, error));
        }
    }
    Ok(())
}
