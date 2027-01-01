//! Operation-specific state: cleanup after switching is best effort, reset is not.
use crate::Context;
use fori_core::{Error, HashKind, Id, Result};
use fori_refs::{RefName, RefStore, Target};
use std::{
    fs,
    path::{Path, PathBuf},
};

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

type SavedMarker = (Vec<u8>, fs::Metadata);

/// A squash deliberately has no MERGE_HEAD. Only retire the files we saw
/// for that squash, not markers a different operation installed meanwhile.
pub(crate) struct SquashSwitch<H: HashKind> {
    files: Vec<(PathBuf, Option<SavedMarker>)>,
    auto: Option<Id<H>>,
}

impl<H: HashKind> SquashSwitch<H> {
    fn exists(path: &Path) -> Result<bool> {
        match path.symlink_metadata() {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(Error::io("inspect operation", path, e)),
        }
    }

    fn other(ctx: &Context<'_>, refs: &dyn RefStore<H>) -> Result<bool> {
        let dir = &ctx.repo.layout.git_dir;
        for file in ["MERGE_HEAD", "sequencer", "rebase-merge", "rebase-apply", "BISECT_START"] {
            if Self::exists(&dir.join(file))? {
                return Ok(true);
            }
        }
        for name in [b"CHERRY_PICK_HEAD".as_slice(), b"REVERT_HEAD", b"REBASE_HEAD", b"MERGE_AUTOSTASH"] {
            if refs.read(RefName::new(name)?)?.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn auto(refs: &dyn RefStore<H>) -> Result<Option<Id<H>>> {
        match refs.read(RefName::new(b"AUTO_MERGE")?)? {
            None => Ok(None),
            Some(Target::Direct(id, _)) => Ok(Some(id)),
            Some(_) => Err(Error::invalid("invalid squash AUTO_MERGE")),
        }
    }

    pub(crate) fn observe(ctx: &Context<'_>, refs: &dyn RefStore<H>) -> Result<Option<Self>> {
        let dir = &ctx.repo.layout.git_dir;
        if !Self::exists(&dir.join("SQUASH_MSG"))? || Self::other(ctx, refs)? {
            return Ok(None);
        }
        let mut budget = crate::bounded::Budget::new(64 * 1024 * 1024);
        let mut files = Vec::new();
        for name in ["SQUASH_MSG", "MERGE_MSG", "MERGE_LABELS", "MERGE_RR", "MERGE_MODE"] {
            let path = dir.join(name);
            let content = if Self::exists(&path)? { Some(budget.regular_file(&path)?) } else { None };
            if name == "SQUASH_MSG"
                && !content.as_ref().is_some_and(|(bytes, _)| bytes.starts_with(b"Squashed commit of the following:\n"))
            {
                return Ok(None);
            }
            files.push((path, content));
        }
        Ok(Some(Self { files, auto: Self::auto(refs)? }))
    }

    fn check_files(&self, ctx: &Context<'_>, refs: &dyn RefStore<H>) -> Result<()> {
        if Self::other(ctx, refs)? {
            return Err(Error::invalid("another operation started during squash checkout"));
        }
        for (path, content) in &self.files {
            if let Some((bytes, meta)) = content {
                fori_core::verify_file(path, meta, bytes)?;
            } else if Self::exists(path)? {
                return Err(Error::invalid("squash markers changed during checkout"));
            }
        }
        Ok(())
    }

    pub(crate) fn check(&self, ctx: &Context<'_>, refs: &dyn RefStore<H>) -> Result<()> {
        self.check_files(ctx, refs)?;
        if Self::auto(refs)? != self.auto {
            return Err(Error::invalid("squash AUTO_MERGE changed during checkout"));
        }
        Ok(())
    }

    pub(crate) fn finish(&self, ctx: &Context<'_>, refs: &dyn RefStore<H>, committer: &[u8]) -> Result<()> {
        if !crate::effects::refs::cleanup_auto_merge_checked(ctx, refs, committer, false, || self.check(ctx, refs))? {
            return Err(Error::invalid("could not retire squash AUTO_MERGE"));
        }
        let present = self.files.iter().filter(|(_, saved)| saved.is_some()).map(|(path, _)| path.clone());
        super::cleanup::remove_checked(present, || {
            self.check_files(ctx, refs)?;
            if Self::auto(refs)?.is_some() {
                return Err(Error::invalid("new AUTO_MERGE during squash cleanup"));
            }
            Ok(())
        })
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
