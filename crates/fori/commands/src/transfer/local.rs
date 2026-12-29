//! Local clone never follows a link from an object directory. Check identity
//! again after linking: the source entry might have changed under us.
use fori_core::{Error, FileMode, Lock, Result, TempFile};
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
    let path = info.join("alternates");
    let mut lock = Lock::take(&path, FileMode::Normal)?;
    let original = template_alternates(&path)?;
    let mut seen = std::collections::HashSet::new();
    // Preserve even repeated template entries. Only newly added sources
    // are deduplicated (Git odb/source-files.c).
    for line in original.split_inclusive(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        seen.insert(line);
        lock.write_all(line)
            .and_then(|()| lock.write_all(b"\n"))
            .map_err(|e| Error::io("write alternate", &path, e))?;
    }
    for src in sources {
        let bytes = src.as_os_str().as_bytes();
        if !seen.insert(bytes) {
            continue;
        }
        if !src.is_absolute()
            || bytes.iter().any(|b| matches!(b, b'\r' | b'\n'))
            || !metadata(src)?.is_dir()
            || dst.starts_with(src)
            || src.starts_with(dst)
        {
            return Err(Error::invalid("invalid shared object directory"));
        }
        lock.write_all(bytes)
            .and_then(|()| lock.write_all(b"\n"))
            .map_err(|e| Error::io("write alternate", &path, e))?;
    }
    lock.commit()
}

fn template_alternates(path: &Path) -> Result<Vec<u8>> {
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
