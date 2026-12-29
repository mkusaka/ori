//! Local clone object publication. A failed hard link changes the strategy for all later files.
use crate::transfer::local::{metadata, template_alternates};
use fori_core::{Error, FileMode, Lock, Result, TempFile};
use std::{
    fs::{self, Metadata},
    io,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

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

pub(crate) struct LocalObjects {
    link: bool,
    require_link: bool,
}
impl LocalObjects {
    pub(crate) fn new(link: bool, require_link: bool) -> Self {
        Self { link, require_link }
    }
    pub(crate) fn directory(&self, to: &Path) -> Result<()> {
        match fs::create_dir(to) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && metadata(to)?.is_dir() => (),
            Err(e) => return Err(Error::io("create directory", to, e)),
        }
        Ok(())
    }
    pub(crate) fn install(&mut self, from: &Path, to: &Path, info: &Metadata) -> Result<()> {
        if self.link {
            match fs::hard_link(from, to) {
                Ok(()) if same(info, &metadata(to)?) => return Ok(()),
                Ok(()) => {
                    let _ = fs::remove_file(to);
                    return Err(Error::invalid("object changed during hard link"));
                }
                Err(e)
                    if self.require_link
                        || matches!(e.kind(), io::ErrorKind::AlreadyExists | io::ErrorKind::StorageFull)
                        || e.raw_os_error() == Some(rustix::io::Errno::IO.raw_os_error()) =>
                {
                    return Err(Error::io("link", to, e));
                }
                Err(_) => self.link = false,
            }
        }
        copy(from, to, info)
    }
}
