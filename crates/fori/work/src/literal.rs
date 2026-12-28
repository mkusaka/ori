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
    if index.extension(b"sdir").is_some() {
        let mut cursor = index.cursor();
        while let Some(e) = cursor.advance()? {
            if e.mode == 0o040000 && (name.starts_with(e.path) || e.path.strip_suffix(b"/") == Some(name)) {
                return Err(Error::unsupported("literal inside sparse directory"));
            }
        }
    }
    let mut cursor = index.cursor();
    if !cursor.directory(name)?.is_empty() {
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
    let root = repo.layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing worktree"))?;
    let mut fd = open(root, flags() | rustix::fs::OFlags::DIRECTORY, Mode::empty())
        .map_err(|e| Error::io("open worktree", root, e.into()))?;
    let mut rules = if range.is_none() { Some(Ignore::open(repo)?) } else { None };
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
            return Ok(range.map_or(Literal::Unmatched, |range| Literal::Tracked { range, stat: None }));
        };
        if rules.is_some() && nested_repo(&next)? {
            return Ok(Literal::Walk);
        }
        fd = next;
        tail = &tail[i + 1..];
    }
    let stat = measure(&fd, tail)?;
    if stat.is_some_and(|s| s.mode & 0o170000 == 0o040000) {
        return Ok(Literal::Walk);
    }
    if let Some(range) = range {
        return Ok(Literal::Tracked { range, stat });
    }
    let Some(file) = stat else { return Ok(Literal::Unmatched) };
    if !matches!(file.mode & 0o170000, 0o100000 | 0o120000)
        || rules.as_ref().and_then(|r| r.check(name, false)).is_some_and(|m| m.ignored)
    {
        return Ok(Literal::Unmatched);
    }
    Ok(Literal::Untracked(file))
}
