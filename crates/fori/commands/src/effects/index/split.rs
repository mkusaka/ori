//! Publish immutable shared entries before the lock can name them.
use crate::Context;
use fori_core::{Error, FileMode, HashKind, Lock, Result, TempFile};
use fori_index::{Image, Index};
use std::io::Write;

pub(super) fn configured(ctx: &Context<'_>) -> Result<Option<bool>> {
    let config = &ctx.repo.config;
    config.raw("core.splitindex").map(|_| config.boolean("core.splitindex", false)).transpose()
}

fn threshold(ctx: &Context<'_>) -> Result<u8> {
    let percent = ctx.repo.config.integer("splitindex.maxpercentchange", 20)?;
    Ok(u8::try_from(percent).ok().filter(|&p| p <= 100).unwrap_or(20))
}

pub(super) fn preflight(ctx: &Context<'_>) -> Result<()> {
    configured(ctx)?;
    threshold(ctx)?;
    if let Some(expire) = ctx.repo.config.raw("splitindex.sharedindexexpire") {
        crate::prune::expiry(expire.ok_or_else(|| Error::invalid("missing shared index expiry"))?)?;
    }
    Ok(())
}

fn install<H: HashKind>(ctx: &Context<'_>, lock: &Lock, base: &Index<H>) -> Result<()> {
    let dir = &ctx.repo.layout.git_dir;
    let path = dir.join(format!("sharedindex.{}", base.checksum()));
    let mut temp = TempFile::new(dir, FileMode::Normal)?;
    let mode = lock.file().metadata().map_err(|e| Error::io("stat index lock", lock.path(), e))?.permissions();
    temp.file().set_permissions(mode).map_err(|e| Error::io("set permissions", temp.path(), e))?;
    temp.write_all(base.as_bytes()).map_err(|e| Error::io("write shared index", temp.path(), e))?;
    if ctx.storage()?.fsync_index {
        fori_core::fsync(temp.file()).map_err(|e| Error::io("sync shared index", temp.path(), e))?;
    }
    temp.persist(&path)
}

pub(super) fn write<H: HashKind>(
    ctx: &Context<'_>,
    lock: &mut Lock,
    image: &Image<H>,
    requested: Option<bool>,
    bytes: Option<Vec<u8>>,
) -> Result<()> {
    let base = image.shared_base();
    let enabled = requested.or(configured(ctx)?).unwrap_or(base.is_some());
    if !enabled {
        return super::write(ctx, lock, bytes.as_deref().unwrap_or_else(|| image.as_bytes()));
    }
    let parsed = bytes.map(Index::<H>::parse).transpose()?;
    let logical = parsed.as_ref().unwrap_or(image);
    // An explicit --split-index orders a new base even for an already split file.
    let previous = if requested == Some(true) { None } else { base };
    let result = logical.split_write(previous, threshold(ctx)?)?;
    if let Some(shared) = result.base {
        install(ctx, lock, &shared)?;
    } else if let Some(shared) = previous {
        let path = ctx.repo.layout.git_dir.join(format!("sharedindex.{}", shared.checksum()));
        let contents = std::fs::read(&path).map_err(|e| Error::io("read shared index", &path, e))?;
        if contents != shared.as_bytes() {
            return Err(Error::invalid("shared index changed during preflight"));
        }
    }
    super::write(ctx, lock, &result.delta)
}
