//! Publish immutable shared entries before the lock can name them.
use crate::{Context, stage::IndexBase};
use fori_core::{Error, FileMode, HashKind, Lock, Result, TempFile};
use fori_index::{Image, Index};
use std::{io::Write, path::PathBuf};

pub(super) struct Retired {
    index: PathBuf,
    old: PathBuf,
    pin: IndexBase,
    expected: Vec<u8>,
}

impl Retired {
    // A failed publish must leave the old index usable. If another writer
    // intervened, let a later expiry pass decide what can be removed.
    pub(super) fn after_commit(self) {
        let Ok(_guard) = Lock::take_index(&self.index, FileMode::Normal) else { return };
        if matches_file(&self.index, &self.expected).is_ok() && self.pin.check(&self.old).is_ok() {
            let _ = std::fs::remove_file(self.old);
        }
    }
}

#[cfg(test)]
#[test]
fn retirement_preserves_an_index_or_base_replaced_after_commit() -> std::result::Result<(), Box<dyn std::error::Error>>
{
    use std::fs;
    let dir = crate::effects::claim::Claimed::scratch(None)?;
    let index = dir.path().join("index");
    let old = dir.path().join("sharedindex.old");
    let peer = dir.path().join("peer");
    for replaced in [Some(&index), Some(&old), None] {
        fs::write(&index, b"new delta")?;
        fs::write(&old, b"old base")?;
        let pin = IndexBase::verify(&old, &old.metadata()?, b"old base")?;
        if let Some(replaced) = replaced {
            fs::write(&peer, b"peer")?;
            fs::rename(&peer, replaced)?;
        }
        Retired { index: index.clone(), old: old.clone(), pin, expected: b"new delta".to_vec() }.after_commit();
        if let Some(replaced) = replaced {
            assert_eq!(fs::read(&old)?, if replaced == &old { b"peer".as_slice() } else { b"old base" });
        } else {
            assert!(!old.exists());
        }
    }
    Ok(())
}

fn matches_file(path: &std::path::Path, expected: &[u8]) -> Result<()> {
    let stamp = path.metadata().map_err(|e| Error::io("inspect index", path, e))?;
    IndexBase::verify(path, &stamp, expected).map(drop)
}

pub(super) fn configured(ctx: &Context<'_>) -> Result<Option<bool>> {
    use std::os::unix::ffi::OsStrExt;
    if let Some(value) = std::env::var_os("GIT_TEST_SPLIT_INDEX")
        && fori_repo::config_boolean(Some(value.as_bytes()))?
    {
        return Ok(Some(true));
    }
    let config = &ctx.repo.config;
    config.raw("core.splitindex").map(|_| config.boolean("core.splitindex", false)).transpose()
}

fn threshold(ctx: &Context<'_>) -> Result<u8> {
    let percent = ctx.repo.config.integer("splitindex.maxpercentchange", 20)?;
    Ok(u8::try_from(percent).ok().filter(|&p| p <= 100).unwrap_or(20))
}

pub(super) fn preflight(ctx: &Context<'_>) -> Result<()> {
    if configured(ctx)? == Some(true)
        && (ctx.repo.config.boolean("index.sparse", false)? || ctx.repo.config.raw("core.fsmonitor").is_some())
    {
        return Err(Error::unsupported("split index with sparse directories or monitor"));
    }
    threshold(ctx)?;
    if ctx.repo.config.raw("splitindex.sharedindexexpire").is_some() {
        expiry(ctx)?;
    }
    Ok(())
}

fn expiry(ctx: &Context<'_>) -> Result<u64> {
    let value = ctx.repo.config.raw("splitindex.sharedindexexpire").unwrap_or(Some(b"2.weeks.ago"));
    crate::prune::expiry(value.ok_or_else(|| Error::invalid("missing shared index expiry"))?)
}

// Only while holding the ordinary index lock. The previous base remains
// live until commit, even if the caller subsequently abandons the lock.
fn expire<H: HashKind>(
    ctx: &Context<'_>,
    old: Option<&Index<H>>,
    new: &Index<H>,
    cutoff: u64,
) -> Option<(PathBuf, IndexBase)> {
    use std::os::unix::ffi::OsStrExt;
    let dir = &ctx.repo.layout.git_dir;
    if cutoff == 0 || ctx.repo.layout.index_file != dir.join("index") {
        return None;
    }
    let mut retired = None;
    let files = std::fs::read_dir(dir).ok()?;
    for file in files.flatten() {
        let name = file.file_name();
        let Some(hex) = name.as_bytes().strip_prefix(b"sharedindex.") else { continue };
        let Some(id) = fori_core::Id::<H>::from_hex(hex) else { continue };
        if id == new.checksum() || hex != id.hex().as_bytes() {
            continue;
        }
        let Ok(meta) = file.metadata() else { continue };
        if meta.is_file()
            && meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .is_some_and(|time| time.as_secs() <= cutoff)
        {
            if let Some(base) = old.filter(|base| base.checksum() == id) {
                let path = file.path();
                retired = IndexBase::verify(&path, &meta, base.as_bytes()).ok().map(|pin| (path, pin));
            } else {
                let _ = std::fs::remove_file(file.path());
            }
        }
    }
    retired
}

fn install<H: HashKind>(ctx: &Context<'_>, lock: &Lock, base: &Index<H>) -> Result<()> {
    let dir = &ctx.repo.layout.git_dir;
    let path = dir.join(format!("sharedindex.{}", base.checksum()));
    let mut temp = TempFile::new(dir, FileMode::Normal)?;
    let mode = lock.file().metadata().map_err(|e| Error::io("stat index lock", lock.path(), e))?.permissions();
    temp.file().set_permissions(mode).map_err(|e| Error::io("set permissions", temp.path(), e))?;
    temp.write_all(base.as_bytes()).map_err(|e| Error::io("write shared index", temp.path(), e))?;
    let storage = ctx.storage()?;
    if storage.fsync_index {
        fori_core::fsync_with(temp.file(), storage.fsync_method)
            .map_err(|e| Error::io("sync shared index", temp.path(), e))?;
    }
    temp.persist(&path)
}

pub(super) fn write<H: HashKind>(
    ctx: &Context<'_>,
    lock: &mut Lock,
    image: &Image<H>,
    requested: Option<bool>,
    bytes: Option<Vec<u8>>,
) -> Result<Option<Retired>> {
    let base = image.shared_base();
    let enabled = requested.or(configured(ctx)?).unwrap_or(base.is_some());
    if !enabled {
        super::write(ctx, lock, bytes.as_deref().unwrap_or_else(|| image.as_bytes()))?;
        if let Some(bytes) = bytes {
            fori_index::buffers::give_bytes(bytes);
        }
        return Ok(None);
    }
    let parsed = bytes.map(Index::<H>::parse).transpose()?;
    let logical = parsed.as_ref().unwrap_or(image);
    // An explicit --split-index orders a new base even for an already split file.
    let previous = if requested == Some(true) { None } else { base };
    let result =
        if previous.is_some() { logical.split_again(image, threshold(ctx)?)? } else { logical.split_write(None, 0)? };
    // A reader has just used this base. Refresh it under the index lock,
    // not during preflight where a later refusal must leave no changes.
    if let Some(shared) = base {
        use rustix::fs::{Mode, OFlags, open};
        let path = ctx.repo.layout.git_dir.join(format!("sharedindex.{}", shared.checksum()));
        if let Ok(fd) =
            open(&path, OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK, Mode::empty())
        {
            let file = std::fs::File::from(fd);
            if file.metadata().is_ok_and(|m| m.is_file()) {
                let _ = file.set_modified(std::time::SystemTime::now());
            }
        }
    }
    let mut retired = None;
    if let Some(shared) = result.base {
        let cutoff = expiry(ctx)?;
        if let Err(error) = install(ctx, lock, &shared) {
            if matches!(error.reason(), fori_core::Reason::Io { action: "create", source, .. } if source.kind() == std::io::ErrorKind::PermissionDenied)
            {
                super::write(ctx, lock, logical.as_bytes())?;
                return Ok(None);
            }
            return Err(error);
        }
        retired = expire(ctx, base, &shared, cutoff);
    } else if let Some(shared) = previous {
        let path = ctx.repo.layout.git_dir.join(format!("sharedindex.{}", shared.checksum()));
        matches_file(&path, shared.as_bytes())?;
    }
    super::write(ctx, lock, &result.delta)?;
    Ok(retired.map(|(old, pin)| Retired {
        index: ctx.repo.layout.index_file.clone(),
        old,
        pin,
        expected: result.delta,
    }))
}
