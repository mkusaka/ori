//! The implicit ignore list belongs to the project root, not the caller's
//! current directory. In a bare repository its source is HEAD, not the tip
//! selected for blame.
use crate::Context;
use fori_core::{Error, HashKind, Id, ObjectKind, Reason, Result};
use fori_history::{Peel, peel};
use fori_odb::ObjectStore;
use rustix::fs::{Mode, OFlags, open};
use std::collections::HashSet;
use std::fs::File;
use std::io::Read;
use std::path::Path;

const DEFAULT: &str = ".git-blame-ignore-revs";
// Git builtin/blame.c: IGNORE_REVS_MAX_FILE_SIZE, exclusive.
const LIMIT: u64 = 100 * 1024 * 1024;

fn worktree(root: &Path) -> Option<Vec<u8>> {
    let path = root.join(DEFAULT);
    if !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let file = File::from(open(&path, flags, Mode::empty()).ok()?);
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() {
        return None;
    }
    if metadata.len() >= LIMIT {
        eprintln!("warning: ignoring overly large ignore-revs file '{DEFAULT}'");
        return None;
    }
    let mut data = Vec::new();
    let n = file.take(metadata.len()).read_to_end(&mut data).ok()?;
    (u64::try_from(n).ok()? == metadata.len()).then_some(data)
}

fn bare<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    overrides: &fori_history::Overrides<H>,
) -> Result<Option<Vec<u8>>> {
    let head = match crate::ranges::commit(ctx, store, b"HEAD") {
        Ok(id) => id,
        Err(e) if matches!(e.reason(), Reason::Invalid(_) | Reason::Missing(_)) => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut data = Vec::new();
    let tree = crate::revision::tree(store, overrides.resolve(head)?, &mut data)?;
    let Some(file) = super::super::trace::lookup(&mut store.reader(), overrides, tree, DEFAULT.as_bytes(), &mut data)?
    else {
        return Ok(None);
    };
    if file.mode & 0o170000 != 0o100000 {
        return Ok(None);
    }
    let blob = overrides.resolve(file.id)?;
    match store.header(&blob) {
        Ok((ObjectKind::Blob, size)) if size >= LIMIT => {
            eprintln!("warning: ignoring overly large ignore-revs blob 'HEAD:{DEFAULT}'");
        }
        Ok((ObjectKind::Blob, _)) => {
            data.clear();
            store.read(&blob, &mut data)?;
            return Ok(Some(data));
        }
        Err(e) if !matches!(e.reason(), Reason::Missing(_)) => return Err(e),
        _ => (),
    }
    Ok(None)
}

fn invalid(name: &[u8]) -> Error {
    Error::invalid(format!("invalid object name: {}", String::from_utf8_lossy(name)))
}

fn parse<H: HashKind>(store: &ObjectStore<H>, ids: &mut HashSet<Id<H>>, data: &[u8]) -> Result<()> {
    let mut scratch = Vec::new();
    for line in data.split(|&b| b == b'\n') {
        if let Some(at) = memchr::memchr(0, line) {
            return Err(invalid(line.get(..at).unwrap_or_default()));
        }
        let hex = line.split(|&b| b == b'#').next().unwrap_or_default().trim_ascii();
        if hex.is_empty() {
            continue;
        }
        let id = Id::from_hex(hex).ok_or_else(|| invalid(hex))?;
        match peel(store, id, Peel::Tags, &mut scratch) {
            Ok((commit, ObjectKind::Commit)) => {
                ids.insert(commit);
            }
            Err(e) if !matches!(e.reason(), Reason::Missing(_) | Reason::Corrupt(_)) => return Err(e),
            _ => (),
        }
    }
    Ok(())
}

pub(super) fn load<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    overrides: &fori_history::Overrides<H>,
    names: &[std::ffi::OsString],
    ids: &mut HashSet<Id<H>>,
) -> Result<()> {
    // An empty entry discards even malformed or nonexistent earlier files.
    let mut files = ctx.repo.config.paths("blame.ignorerevsfile").collect::<Result<Vec<_>>>()?;
    files.extend(names.iter().map(std::path::PathBuf::from));
    let start = files.iter().rposition(|p| p.as_os_str().is_empty());
    if start.is_none() {
        let data = match &ctx.repo.layout.worktree {
            Some(root) => worktree(root),
            None => bare(ctx, store, overrides)?,
        };
        if let Some(data) = data {
            parse(store, ids, &data)?;
        }
    }
    for name in files.iter().skip(start.map_or(0, |i| i.saturating_add(1))) {
        let data = std::fs::read(ctx.cwd.join(name))
            .map_err(|_| Error::invalid(format!("could not open object name list: {}", name.to_string_lossy())))?;
        parse(store, ids, &data)?;
    }
    Ok(())
}
