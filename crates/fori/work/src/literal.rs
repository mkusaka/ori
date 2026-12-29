use crate::{
    FileStat, Untracked,
    scan::{child, flags, nested_repo, path, read_ignore},
    tracked::measure,
};
use fori_core::{Error, HashKind, RepoPath, Result};
use fori_index::Index;
use fori_repo::{Ignore, Repository};
use rustix::{
    fd::AsFd,
    fs::{Mode, open},
};
use std::ops::Range;

#[derive(Debug)]
pub enum Literal {
    Tracked {
        range: Range<usize>,
        stat: Option<FileStat>,
    },
    Untracked(FileStat),
    Unmatched,
    /// A directory or a file/directory conflict requires a subtree walk.
    Walk,
}
/// Look up a normalized literal. A tracked file needs neither directory listings
/// nor ignore rules; one observation covers every stage of the same name.
pub fn literal<H: HashKind>(repo: &Repository, index: &Index<H>, name: &[u8], mode: Untracked) -> Result<Literal> {
    if name.is_empty() {
        return Ok(Literal::Walk);
    }
    RepoPath::new(name)?;
    let mut cursor = index.cursor();
    let sparse = index.extension(b"sdir").is_some();
    if sparse {
        // Only slash-terminated ancestors can hide the requested leaf.
        // Do not scan every physical row for a one-file add.
        for (slash, _) in name.iter().enumerate().filter(|(_, b)| **b == b'/') {
            let dir = name.get(..=slash).ok_or_else(|| Error::invalid("literal prefix"))?;
            if cursor.get(dir, 0)?.is_some_and(|e| e.mode == 0o040000) {
                return Err(Error::unsupported("literal inside sparse directory"));
            }
        }
    }
    let directory = cursor.directory(name)?;
    if !directory.is_empty() {
        if sparse {
            cursor.seek(directory.start)?;
            if cursor.advance()?.is_some_and(|e| e.mode == 0o040000 && e.path.strip_suffix(b"/") == Some(name)) {
                return Err(Error::unsupported("literal inside sparse directory"));
            }
        }
        return Ok(Literal::Walk);
    }
    let mut range = None;
    for stage in 0..=3 {
        if cursor.get(name, stage)?.is_some() {
            let start = cursor.position() - 1;
            let mut end = cursor.position();
            while cursor.advance()?.is_some_and(|e| e.path == name) {
                end += 1
            }
            range = Some(start..end);
            break;
        }
    }
    if range.is_none() && mode == Untracked::No {
        return Ok(Literal::Unmatched);
    }
    let (stat, ignored) = match probe(repo, name, range.is_none(), mode != Untracked::Unfiltered)? {
        Probe::Nested => return Ok(Literal::Walk),
        Probe::Found(file, ignored) => (Some(file), ignored),
        Probe::Missing => (None, false),
    };
    if stat.is_some_and(|s| s.mode & 0o170000 == 0o040000) {
        return Ok(Literal::Walk);
    }
    if let Some(range) = range {
        return Ok(Literal::Tracked { range, stat });
    }
    match stat {
        Some(file) if !ignored && matches!(file.mode & 0o170000, 0o100000 | 0o120000) => Ok(Literal::Untracked(file)),
        _ => Ok(Literal::Unmatched),
    }
}
/// Check an explicit directory argument, not the tracked paths beneath it.
pub fn ignored_directory(repo: &Repository, name: &[u8]) -> Result<bool> {
    if name.is_empty() {
        return Ok(false);
    }
    RepoPath::new(name)?;
    Ok(matches!(probe(repo,name,true,true)?,Probe::Found(file,true) if file.mode&0o170000==0o040000))
}
enum Probe {
    Nested,
    Missing,
    Found(FileStat, bool),
}
fn probe(repo: &Repository, name: &[u8], untracked: bool, filtered: bool) -> Result<Probe> {
    let root = repo.layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing worktree"))?;
    let mut fd = open(root, flags() | rustix::fs::OFlags::DIRECTORY, Mode::empty())
        .map_err(|e| Error::io("open worktree", root, e.into()))?;
    let mut rules = if untracked && filtered { Some(Ignore::open(repo)?) } else { None };
    let mut tail = name;
    loop {
        if let Some(ignore) = &mut rules
            && let Some(data) = read_ignore(fd.as_fd())?
        {
            let base = &name[..(name.len() - tail.len()).saturating_sub(1)];
            ignore.push(base, path(base).join(".gitignore"), &data);
        }
        let Some(i) = memchr::memchr(b'/', tail) else { break };
        let Some(next) = child(&fd, &tail[..i])? else {
            return Ok(Probe::Missing);
        };
        if untracked && nested_repo(&next, &repo.layout.git_dir)? {
            return Ok(Probe::Nested);
        }
        fd = next;
        tail = &tail[i + 1..];
    }
    let Some(file) = measure(&fd, tail)? else { return Ok(Probe::Missing) };
    let directory = file.mode & 0o170000 == 0o040000;
    let ignored = rules.as_ref().and_then(|r| r.check(name, directory)).is_some_and(|m| m.ignored);
    Ok(Probe::Found(file, ignored))
}
