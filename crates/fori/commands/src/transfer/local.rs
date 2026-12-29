//! Local clone never follows a link from an object directory. Check identity
//! again after linking: the source entry might have changed under us.
use crate::effects::local::LocalObjects;
pub(crate) use crate::effects::local::borrow_objects;
use fori_core::{Error, Result};
use std::{
    fs::{self, Metadata},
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

pub(crate) fn clone_objects(src: &Path, dst: &Path, link: bool, require_link: bool) -> Result<()> {
    if !metadata(src)?.is_dir() || !metadata(dst)?.is_dir() || dst.starts_with(src) || src.starts_with(dst) {
        return Err(Error::invalid("invalid local object directory"));
    }
    let mut destination = LocalObjects::new(link, require_link);
    let mut pending = vec![PathBuf::new()];
    while let Some(rel) = pending.pop() {
        let dir = src.join(&rel);
        let target = dst.join(&rel);
        if !metadata(&dir)?.is_dir() || !metadata(&target)?.is_dir() {
            return Err(Error::invalid("invalid object subdirectory"));
        }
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
    Ok(())
}
