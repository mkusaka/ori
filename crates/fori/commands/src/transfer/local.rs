//! Local clone never follows a link from an object directory. Check identity
//! again after linking: the source entry might have changed under us.
use crate::effects::local::LocalObjects;
pub(crate) use crate::effects::local::borrow_objects;
use fori_core::{Error, Result};
use std::{
    fs::{self, Metadata},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

pub(crate) fn metadata(path: &Path) -> Result<Metadata> {
    fs::symlink_metadata(path).map_err(|e| Error::io("stat", path, e))
}

pub(crate) fn template_alternates(path: &Path) -> Result<Vec<u8>> {
    use rustix::fs::{Mode, OFlags, open};
    use std::io::Read;
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let file = match open(path, flags, Mode::empty()) {
        Ok(fd) => fs::File::from(fd),
        Err(rustix::io::Errno::NOENT) => return Ok(Vec::new()),
        Err(e) => return Err(Error::io("open alternates", path, e.into())),
    };
    if !file.metadata().map_err(|e| Error::io("stat", path, e))?.is_file() {
        return Err(Error::invalid("not a regular alternates file"));
    }
    const LIMIT: u64 = 16 * 1024 * 1024;
    let mut bytes = Vec::new();
    if file.take(LIMIT + 1).read_to_end(&mut bytes).map_err(|e| Error::io("read alternates", path, e))? > LIMIT as usize
    {
        return Err(Error::invalid("oversized template alternates file"));
    }
    Ok(bytes)
}

/// False when the source may have changed while it was copied, or borrows
/// from elsewhere: the copy then has to be checked for completeness. Git makes
/// no such check; a repack or prune beside the clone must still not break it.
pub(crate) fn clone_objects(src: &Path, dst: &Path, link: bool, require_link: bool) -> Result<bool> {
    if !metadata(src)?.is_dir() || !metadata(dst)?.is_dir() || dst.starts_with(src) || src.starts_with(dst) {
        return Err(Error::invalid("invalid local object directory"));
    }
    let mut destination = LocalObjects::new(link, require_link);
    let mut pending = vec![PathBuf::new()];
    // Every directory as it was before it was listed.
    let mut listed = Vec::new();
    let mut alone = true;
    // A second change within one tick of the clock leaves the same time behind.
    let settled = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(i64::MIN, |now| now.as_secs() as i64 - 2);
    let stamp = |m: &Metadata| (m.ino(), m.mtime(), m.mtime_nsec());
    while let Some(rel) = pending.pop() {
        let dir = src.join(&rel);
        let target = dst.join(&rel);
        let before = metadata(&dir)?;
        if !before.is_dir() || !metadata(&target)?.is_dir() {
            return Err(Error::invalid("invalid object subdirectory"));
        }
        alone &= before.mtime() < settled;
        listed.push((dir.clone(), stamp(&before)));
        for item in fs::read_dir(&dir).map_err(|e| Error::io("read directory", &dir, e))? {
            let item = item.map_err(|e| Error::io("read directory", &dir, e))?;
            let name = item.file_name();
            let from = item.path();
            let to = target.join(&name);
            let info = metadata(&from)?;
            if info.is_symlink() {
                return Err(Error::invalid(format!(
                    "symlink '{}' exists, refusing to clone with --local",
                    from.display()
                )));
            }
            // The clone planner resolved relative alternates against the
            // source database before initialization. Never link its file.
            if rel == Path::new("info") && name == "alternates" {
                alone = false;
                continue;
            }
            if info.is_dir() {
                destination.directory(&to)?;
                pending.push(rel.join(name));
                continue;
            }
            if !info.is_file() {
                return Err(Error::invalid("unexpected file type in local object database"));
            }
            if rel == Path::new("info") && name == "alternates" {
                return Err(Error::invalid("alternates changed during local clone"));
            }
            destination.install(&from, &to, &info)?;
        }
    }
    Ok(alone && listed.iter().all(|(dir, then)| metadata(dir).is_ok_and(|now| stamp(&now) == *then)))
}
