//! Publish a replay command only through its worktree's named todo lock.
use crate::Context;
use fori_core::{Error, Lock, Reason, Result};
use std::io::Write;

pub(crate) enum TodoFile {
    Sequencer,
    Rebase,
}

pub(crate) struct Prepared<'a, T> {
    file: TodoFile,
    remaining: &'a [u8],
    command: T,
}

#[must_use]
pub(crate) enum Publication<T> {
    Running(T),
    Stopped,
}

impl TodoFile {
    pub(crate) fn prepare<T>(self, remaining: &[u8], command: T) -> Prepared<'_, T> {
        Prepared { file: self, remaining, command }
    }
}

impl<T> Prepared<'_, T> {
    /// Consume the private plan. A stopped publication drops it: recovery
    /// must reopen the journal rather than run a stale in-memory command.
    pub(crate) fn publish(self, ctx: &Context<'_>) -> Result<Publication<T>> {
        let name = match self.file {
            TodoFile::Sequencer => "sequencer/todo",
            TodoFile::Rebase => "rebase-merge/git-rebase-todo",
        };
        let path = ctx.repo.layout.git_dir.join(name);
        let mut lock = match Lock::take(&path, 0o666) {
            Ok(lock) => lock,
            Err(err) if matches!(err.reason(), Reason::Locked(_)) => {
                let relative = path.strip_prefix(ctx.root()?).unwrap_or(&path);
                eprintln!("error: could not lock '{}': File exists", relative.display());
                return Ok(Publication::Stopped);
            }
            Err(err) => return Err(err),
        };
        lock.write_all(self.remaining).map_err(|e| Error::io("write", &path, e))?;
        lock.commit()?;
        Ok(Publication::Running(self.command))
    }
}

/// Like sequencer.c:have_finished_the_last_pick, count a second line
/// even when blank. Do not read or allocate the entire remaining range.
pub(super) fn last_pick(ctx: &Context<'_>) -> Result<bool> {
    use std::io::{BufRead, BufReader};
    let dir = ctx.repo.layout.git_dir.join("sequencer");
    let path = dir.join("todo");
    if !dir.symlink_metadata().is_ok_and(|m| m.is_dir())
        || !path.symlink_metadata().is_ok_and(|m| m.is_file())
        || dir.join("todo.lock").symlink_metadata().is_ok()
    {
        return Ok(false);
    }
    let file = std::fs::File::open(&path).map_err(|e| Error::io("open", &path, e))?;
    let mut lines = BufReader::new(file);
    lines.skip_until(b'\n').map_err(|e| Error::io("read", &path, e))?;
    Ok(lines.fill_buf().map_err(|e| Error::io("read", &path, e))?.is_empty())
}

/// Each companion file has its own lock, separate from command publication.
pub(crate) enum ReplayFile {
    Head,
    Options,
    AbortSafety,
}

impl ReplayFile {
    pub(crate) fn write(self, ctx: &Context<'_>, bytes: &[u8]) -> Result<()> {
        let name = match self {
            Self::Head => "sequencer/head",
            Self::Options => "sequencer/opts",
            Self::AbortSafety => "sequencer/abort-safety",
        };
        super::state(ctx, name, bytes)
    }
}
