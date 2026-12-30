//! Resolve alternate stores in Git's depth-first lookup order.
use fori_core::{Error, Result, unquote_into};
use rustix::fs::{Mode, OFlags, open};
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

// Git numbers the links starting at zero, not the directories.
const LAST_LINK: usize = 5;

pub(super) fn collect(root: &Path, supplied: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut candidates = supplied.iter().filter_map(|dir| normalize(dir)).collect::<Vec<_>>();
    read(root, &mut candidates)?;
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();
    for dir in candidates {
        visit(root, dir, 0, &mut seen, &mut dirs)?;
    }
    Ok(dirs)
}

fn visit(root: &Path, dir: PathBuf, depth: usize, seen: &mut HashSet<PathBuf>, dirs: &mut Vec<PathBuf>) -> Result<()> {
    if dir == root || seen.contains(&dir) {
        return Ok(());
    }
    if !dir.is_dir() {
        let _ = writeln!(
            io::stderr().lock(),
            "error: object directory {} does not exist; check .git/objects/info/alternates",
            dir.display()
        );
        return Ok(());
    }
    let mut children = Vec::new();
    if depth == LAST_LINK {
        // This file only supplies a diagnostic. Its children cannot be used.
        if let Err(err) = read(&dir, &mut children) {
            let _ = writeln!(io::stderr().lock(), "warning: unable to read alternates for {}: {err}", dir.display());
        } else if !children.is_empty() {
            let _ = writeln!(
                io::stderr().lock(),
                "error: {}: ignoring alternate object stores, nesting too deep",
                dir.display()
            );
        }
        children.clear();
    } else {
        read(&dir, &mut children)?;
    }
    seen.insert(dir.clone());
    dirs.push(dir);
    for child in children {
        visit(root, child, depth + 1, seen, dirs)?;
    }
    Ok(())
}

fn normalize(path: &Path) -> Option<PathBuf> {
    match path.canonicalize() {
        Ok(dir) => return Some(dir),
        // Git normalizes a missing final component and diagnoses it when visiting.
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if let (Some(parent), Some(name)) = (path.parent(), path.file_name())
                && let Ok(base) = parent.canonicalize()
            {
                return Some(base.join(name));
            }
        }
        Err(_) => {}
    }
    let _ = writeln!(io::stderr().lock(), "error: unable to normalize alternate object path: {}", path.display());
    None
}

fn read(parent: &Path, candidates: &mut Vec<PathBuf>) -> Result<()> {
    let path = parent.join("info/alternates");
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let mut file = match open(&path, flags, Mode::empty()) {
        Ok(fd) => File::from(fd),
        Err(rustix::io::Errno::NOENT) => return Ok(()),
        Err(e) => return Err(Error::io("open", path, e.into())),
    };
    if !file.metadata().map_err(|e| Error::io("stat", &path, e))?.is_file() {
        return Err(Error::invalid("nonregular alternates file"));
    }
    let mut data = Vec::new();
    file.read_to_end(&mut data).map_err(|e| Error::io("read", path, e))?;
    let mut rest = &data[..memchr::memchr(0, &data).unwrap_or(data.len())];
    let mut decoded = Vec::new();
    while !rest.is_empty() {
        decoded.clear();
        // A quoted path can contain a literal newline. Broken quoting falls back
        // to a single unquoted line, not the partially decoded prefix.
        let name = if let Some(tail) = unquote_into(rest, &mut decoded) {
            rest = tail.get(1..).unwrap_or_default();
            decoded.as_slice()
        } else {
            let (line, tail) = rest.split_at(memchr::memchr(b'\n', rest).unwrap_or(rest.len()));
            rest = tail.get(1..).unwrap_or_default();
            if line.starts_with(b"#") {
                continue;
            }
            line
        };
        if !name.is_empty()
            && let Some(dir) = normalize(&parent.join(OsStr::from_bytes(name)))
        {
            candidates.push(dir);
        }
    }
    Ok(())
}
