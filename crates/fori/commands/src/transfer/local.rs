//! Local clone never follows a link from an object directory. Check identity
//! again after linking: the source entry might have changed under us.
use fori_core::{Error, FileMode, Result, TempFile};
use std::{
    fs::{self, Metadata},
    io,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

fn metadata(path: &Path) -> Result<Metadata> {
    fs::symlink_metadata(path).map_err(|e| Error::io("stat", path, e))
}

fn same(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev()
        && a.ino() == b.ino()
        && a.mode() == b.mode()
        && a.uid() == b.uid()
        && a.gid() == b.gid()
        && a.size() == b.size()
}

fn copy(src: &Path, dst: &Path, expected: &Metadata) -> Result<()> {
    let mut file = fs::File::open(src).map_err(|e| Error::io("open", src, e))?;
    if !same(expected, &file.metadata().map_err(|e| Error::io("stat", src, e))?) {
        return Err(Error::invalid("object changed while cloning"));
    }
    let parent = dst.parent().ok_or_else(|| Error::invalid("missing object parent"))?;
    let mut temp = TempFile::new(parent, FileMode::Normal)?;
    let size = io::copy(&mut file, &mut temp).map_err(|e| Error::io("copy", src, e))?;
    if size != expected.size() {
        return Err(Error::invalid("short local object copy"));
    }
    // Git builtin/clone.c:copy_or_link_directory uses a normal 0666
    // creation subject to umask, preserving times but not source mode.
    let times = fs::FileTimes::new()
        .set_accessed(expected.accessed().map_err(|e| Error::io("read access time", src, e))?)
        .set_modified(expected.modified().map_err(|e| Error::io("read modification time", src, e))?);
    temp.file().set_times(times).map_err(|e| Error::io("set object times", dst, e))?;
    temp.persist_new(dst)
}

/// A shared clone borrows the checked source database rather than copying
/// its contents. Never append to a template-provided link or allow a path
/// to introduce another alternates record.
pub(crate) fn borrow_objects(sources: &[PathBuf], dst: &Path) -> Result<()> {
    use std::io::Write;
    let info = dst.join("info");
    if !metadata(dst)?.is_dir() || !metadata(&info)?.is_dir() {
        return Err(Error::invalid("invalid shared object directory"));
    }
    let temp = TempFile::new(&info, FileMode::Normal)?;
    let mut seen = std::collections::HashSet::new();
    for src in sources {
        if !seen.insert(src.as_os_str()) {
            continue;
        }
        let bytes = src.as_os_str().as_bytes();
        if !src.is_absolute()
            || bytes.iter().any(|b| matches!(b, b'\r' | b'\n'))
            || !metadata(src)?.is_dir()
            || dst.starts_with(src)
            || src.starts_with(dst)
        {
            return Err(Error::invalid("invalid shared object directory"));
        }
        temp.file()
            .write_all(bytes)
            .and_then(|()| temp.file().write_all(b"\n"))
            .map_err(|e| Error::io("write alternate", &info, e))?;
    }
    temp.persist_new(&info.join("alternates"))
}

pub(crate) fn clone_objects(src: &Path, dst: &Path, mut link: bool, require_link: bool) -> Result<()> {
    if !metadata(src)?.is_dir() || !metadata(dst)?.is_dir() || dst.starts_with(src) || src.starts_with(dst) {
        return Err(Error::invalid("invalid local object directory"));
    }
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
                match fs::create_dir(&to) {
                    Ok(()) => (),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists && metadata(&to)?.is_dir() => (),
                    Err(e) => return Err(Error::io("create directory", &to, e)),
                }
                pending.push(rel.join(name));
                continue;
            }
            if !info.is_file() {
                return Err(Error::invalid("unexpected file type in local object database"));
            }
            if rel == Path::new("info") && name == "alternates" {
                return Err(Error::invalid("alternates changed during local clone"));
            }
            if link {
                match fs::hard_link(&from, &to) {
                    Ok(()) if same(&info, &metadata(&to)?) => continue,
                    Ok(()) => {
                        let _ = fs::remove_file(&to);
                        return Err(Error::invalid("object changed during hard link"));
                    }
                    Err(e) if require_link || e.kind() == io::ErrorKind::AlreadyExists => {
                        return Err(Error::io("link", &to, e));
                    }
                    Err(_) => link = false,
                }
            }
            copy(&from, &to, &info)?;
        }
    }
    Ok(())
}
