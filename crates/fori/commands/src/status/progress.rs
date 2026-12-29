//! Read-only operation summaries, following Git wt-status.c. Resolve state
//! from the worktree git directory, never the shared common directory.
use super::{Context, Options, Record, long, output_error, revision};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use fori_odb::ObjectStore;
use fori_refs::{RefName, Resolved};
use fori_repo::RefStorage;
use std::{
    io::{Read, Write},
    path::Path,
};

#[derive(Default, Clone, Copy, PartialEq)]
enum Operation {
    #[default]
    Idle,
    Merge,
    Am,
    Apply,
    Rebase,
    Cherry,
    Revert,
}
#[derive(Default)]
pub(super) struct Progress {
    op: Operation,
    bisect: bool,
    /// Contents of CHERRY_PICK_HEAD or REVERT_HEAD.
    replayed: Vec<u8>,
}

fn file(path: &Path) -> Result<Option<Vec<u8>>> {
    const LIMIT: u64 = 4 * 1024 * 1024;
    let mut data = Vec::new();
    let input = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {
            return Ok(None);
        }
        Err(e) => return Err(Error::io("open operation state", path, e)),
    };
    input.take(LIMIT + 1).read_to_end(&mut data).map_err(|e| Error::io("read operation state", path, e))?;
    if data.len() as u64 > LIMIT {
        return Err(Error::invalid("operation state exceeds 4 MiB"));
    }
    Ok(Some(data))
}
// These two are references: reftable keeps them outside plain files.
fn marker(ctx: &Context<'_>, name: &str) -> Result<Option<Vec<u8>>> {
    fn table<H: HashKind>(ctx: &Context<'_>, name: &str) -> Result<Option<Vec<u8>>> {
        let head = crate::effects::refs::store::<H>(ctx)?.resolve(RefName::new(name.as_bytes())?)?;
        Ok(head.id.map(|id| id.hex().as_bytes().to_vec()))
    }
    match (ctx.repo.layout.ref_storage, ctx.repo.layout.format) {
        (RefStorage::Files, _) => file(&ctx.repo.layout.git_dir.join(name)),
        (RefStorage::Reftable, Format::Sha1) => table::<Sha1>(ctx, name),
        (RefStorage::Reftable, Format::Sha256) => table::<Sha256>(ctx, name),
    }
}

impl Progress {
    pub(super) fn detect(ctx: &Context<'_>) -> Result<Self> {
        let git = &ctx.repo.layout.git_dir;
        let mut replayed = Vec::new();
        let exists = |name: &str| {
            let p = git.join(name);
            p.try_exists().map_err(|e| Error::io("inspect status state", p, e))
        };
        let op = if exists("MERGE_HEAD")? {
            Operation::Merge
        } else if exists("rebase-apply")? {
            if exists("rebase-apply/applying")? { Operation::Am } else { Operation::Apply }
        } else if exists("rebase-merge")? {
            Operation::Rebase
        } else if let Some(id) = marker(ctx, "CHERRY_PICK_HEAD")? {
            replayed = id;
            Operation::Cherry
        } else if let Some(id) = marker(ctx, "REVERT_HEAD")? {
            replayed = id;
            Operation::Revert
        } else if git.join("sequencer").is_dir() {
            match file(&git.join("sequencer/todo"))?
                .as_deref()
                .unwrap_or_default()
                .split(u8::is_ascii_whitespace)
                .next()
            {
                Some(b"pick") => Operation::Cherry,
                Some(b"revert") => Operation::Revert,
                _ => Operation::Idle,
            }
        } else {
            Operation::Idle
        };
        Ok(Self { op, bisect: exists("BISECT_LOG")?, replayed })
    }
    pub(super) fn merging(&self) -> bool {
        self.op == Operation::Merge
    }
    pub(super) fn suppress_unstage(&self) -> bool {
        matches!(self.op, Operation::Merge | Operation::Cherry)
    }
}

struct State<'a, 'out, H: HashKind> {
    ctx: &'a Context<'out>,
    store: &'a ObjectStore<H>,
    opts: &'a Options,
    head: &'a Resolved<H>,
    conflicts: bool,
    dirty: bool,
}
impl<H: HashKind> State<'_, '_, H> {
    fn short(&self, value: &[u8]) -> Result<Vec<u8>> {
        let value = value.trim_ascii();
        let Some(id) = Id::<H>::from_hex(value) else {
            return Ok(value.strip_prefix(b"refs/heads/").unwrap_or(value).to_vec());
        };
        Ok(revision::abbreviated(self.store, id, &id.hex(), revision::minimum(&self.ctx.repo.config, self.store)?)?
            .to_vec())
    }
    fn todo_line(&self, line: &[u8], out: &mut Vec<u8>) -> Result<()> {
        out.extend_from_slice(b"   ");
        let mut words = line.split_inclusive(|c| matches!(c, b' ' | b'\t'));
        let command = words.next().unwrap_or_default();
        out.extend_from_slice(command);
        let cmd = command.trim_ascii();
        let mut shorten = !matches!(cmd, b"exec" | b"x" | b"label" | b"l" | b"update-ref" | b"u" | b"break" | b"b");
        for word in words {
            let token = word.trim_ascii_end();
            if token.starts_with(b"#") {
                shorten = false;
            }
            if shorten && !token.is_empty() && !token.starts_with(b"-") {
                let abbreviated = self.short(token)?;
                out.extend_from_slice(&abbreviated);
                out.extend_from_slice(word.strip_prefix(token).unwrap_or_default());
                shorten = matches!(cmd, b"merge" | b"m");
            } else {
                out.extend_from_slice(word);
            }
        }
        out.push(b'\n');
        Ok(())
    }
    fn todo(&self, dir: &Path, out: &mut Vec<u8>) -> Result<()> {
        let todo = file(&dir.join("git-rebase-todo"))?;
        if todo.is_none() {
            out.extend_from_slice(b"git-rebase-todo is missing.\n");
        }
        for (done, data) in [(true, file(&dir.join("done"))?), (false, todo)] {
            let data = data.as_deref().unwrap_or_default();
            let lines =
                data.split(|&c| c == b'\n').map(<[u8]>::trim_ascii).filter(|l| !l.is_empty() && !l.starts_with(b"#"));
            let n = lines.clone().count();
            if n == 0 {
                out.extend_from_slice(if done { b"No commands done.\n" } else { b"No commands remaining.\n" });
                continue;
            }
            let s = if n == 1 { "" } else { "s" };
            if done {
                writeln!(out, "Last command{s} done ({n} command{s} done):")
            } else {
                writeln!(out, "Next command{s} to do ({n} remaining command{s}):")
            }
            .map_err(output_error)?;
            for line in lines.skip(if done { n.saturating_sub(2) } else { 0 }).take(2) {
                self.todo_line(line, out)?;
            }
            if self.opts.hints {
                if !done {
                    out.extend_from_slice(b"  (use \"git rebase --edit-todo\" to view and edit)\n");
                } else if n > 2 {
                    let path = dir.join("done");
                    let name = path.strip_prefix(&self.ctx.cwd).unwrap_or(&path);
                    writeln!(out, "  (see more in file {})", name.display()).map_err(output_error)?;
                }
            }
        }
        Ok(())
    }
    fn splitting(&self, dir: &Path) -> Result<bool> {
        if !self.dirty || self.head.name != b"HEAD" {
            return Ok(false);
        }
        let (Some(amend), Some(orig), Some(id)) =
            (file(&dir.join("amend"))?, file(&dir.join("orig-head"))?, self.head.id)
        else {
            return Ok(false);
        };
        // ORIG_HEAD is a worktree ref, not necessarily a file. Do not follow a symref.
        let Some(fori_refs::Target::Direct(before, _)) =
            crate::effects::refs::store::<H>(self.ctx)?.read(RefName::new(b"ORIG_HEAD")?)?
        else {
            return Ok(false);
        };
        Ok(if amend.trim_ascii() == orig.trim_ascii() {
            amend.trim_ascii() != id.hex().as_bytes()
        } else {
            before.hex().as_bytes() != orig.trim_ascii()
        })
    }
    fn rebase(&self, out: &mut Vec<u8>) -> Result<()> {
        let git = &self.ctx.repo.layout.git_dir;
        let dir = git.join(if self.opts.progress.op == Operation::Apply { "rebase-apply" } else { "rebase-merge" });
        let interactive = dir.join("interactive").exists();
        let onto = self.short(&file(&dir.join("onto"))?.unwrap_or_default())?;
        let branch = self.short(&file(&dir.join("head-name"))?.unwrap_or_default())?;
        if self.head.name == b"HEAD" {
            if interactive {
                out.extend_from_slice(b"interactive ");
            }
            out.extend_from_slice(b"rebase in progress; onto ");
            out.extend_from_slice(&onto);
            out.push(b'\n');
        } else {
            long::heading(self.ctx, self.store, self.opts, self.head, out)?;
        }
        if interactive {
            self.todo(&dir, out)?;
        }
        if self.opts.progress.op == Operation::Merge {
            out.push(b'\n');
            return Ok(());
        }
        let (action, hints) = if self.conflicts {
            (
                "",
                "  (fix conflicts and then run \"git rebase --continue\")\n  (use \"git rebase --skip\" to skip this patch)\n  (use \"git rebase --abort\" to check out the original branch)\n",
            )
        } else if !interactive || git.join("MERGE_MSG").exists() {
            ("", "  (all conflicts fixed: run \"git rebase --continue\")\n")
        } else if self.splitting(&dir)? {
            ("splitting", "  (Once your working directory is clean, run \"git rebase --continue\")\n")
        } else {
            (
                "editing",
                "  (use \"git commit --amend\" to amend the current commit)\n  (use \"git rebase --continue\" once you are satisfied with your changes)\n",
            )
        };
        out.extend_from_slice(b"You are currently ");
        let named = !branch.is_empty() && branch != b"detached HEAD";
        if !action.is_empty() {
            write!(out, "{action} a commit ").map_err(output_error)?;
            out.extend_from_slice(if named { b"while " } else { b"during a rebase" });
        }
        if named || action.is_empty() {
            out.extend_from_slice(b"rebasing");
        }
        if named {
            for s in [b" branch '".as_slice(), &branch, b"' on '", &onto, b"'"] {
                out.extend_from_slice(s);
            }
        }
        out.extend_from_slice(b".\n");
        if self.opts.hints {
            out.extend_from_slice(hints.as_bytes());
        }
        out.push(b'\n');
        Ok(())
    }
    fn replay(&self, out: &mut Vec<u8>) -> Result<()> {
        let (name, verb, title) = if self.opts.progress.op == Operation::Cherry {
            ("cherry-pick", "cherry-picking", "Cherry-pick")
        } else {
            ("revert", "reverting", "Revert")
        };
        let bytes = &self.opts.progress.replayed;
        let oid = Id::<H>::from_hex(bytes.trim_ascii());
        if oid.is_some() {
            writeln!(out, "You are currently {verb} commit {}.", String::from_utf8_lossy(&self.short(bytes)?))
        } else {
            writeln!(out, "{title} currently in progress.")
        }
        .map_err(output_error)?;
        if self.opts.hints {
            if self.conflicts {
                writeln!(out, "  (fix conflicts and run \"git {name} --continue\")")
            } else if oid.is_none() {
                writeln!(out, "  (run \"git {name} --continue\" to continue)")
            } else {
                writeln!(out, "  (all conflicts fixed: run \"git {name} --continue\")")
            }
            .map_err(output_error)?;
            writeln!(out,"  (use \"git {name} --skip\" to skip this patch)\n  (use \"git {name} --abort\" to cancel the {name} operation)").map_err(output_error)?;
        }
        out.push(b'\n');
        Ok(())
    }
}

pub(super) fn heading<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    opts: &Options,
    head: &Resolved<H>,
    records: &[Record<H>],
    out: &mut Vec<u8>,
) -> Result<()> {
    let git = &ctx.repo.layout.git_dir;
    let state = State {
        ctx,
        store,
        opts,
        head,
        conflicts: records.iter().any(|r| r.stages.is_some()),
        dirty: records.iter().any(|r| r.y != b'.'),
    };
    let progress = &opts.progress;
    if matches!(progress.op, Operation::Apply | Operation::Rebase)
        || progress.op == Operation::Merge && git.join("rebase-merge/interactive").is_file()
    {
        state.rebase(out)?;
    } else if progress.bisect
        && head.name == b"HEAD"
        && let Some(id) = head.id
    {
        out.extend_from_slice(b"HEAD detached at ");
        out.extend_from_slice(&state.short(id.hex().as_bytes())?);
        out.push(b'\n');
    } else {
        long::heading(ctx, store, opts, head, out)?;
    }
    match progress.op {
        Operation::Merge => {
            let (label, hint) = if state.conflicts {
                (
                    "You have unmerged paths.",
                    "  (fix conflicts and run \"git merge --continue\")\n  (use \"git merge --abort\" to abort the merge)\n",
                )
            } else {
                (
                    "All conflicts fixed but you are still merging.",
                    "  (use \"git merge --continue\" to conclude the merge)\n",
                )
            };
            writeln!(out, "{label}\n{}", if opts.hints { hint } else { "" }).map_err(output_error)?;
        }
        Operation::Cherry | Operation::Revert => state.replay(out)?,
        Operation::Am => {
            let empty = git.join("rebase-apply/patch").metadata().is_ok_and(|m| m.len() == 0);
            out.extend_from_slice(b"You are in the middle of an am session.\n");
            if empty {
                out.extend_from_slice(b"The current patch is empty.\n");
            }
            if opts.hints {
                if !empty {
                    out.extend_from_slice(b"  (fix conflicts and then run \"git am --continue\")\n");
                }
                out.extend_from_slice(b"  (use \"git am --skip\" to skip this patch)\n");
                if empty {
                    out.extend_from_slice(
                        b"  (use \"git am --allow-empty\" to record this patch as an empty commit)\n",
                    );
                }
                out.extend_from_slice(b"  (use \"git am --abort\" to restore the original branch)\n");
            }
            out.push(b'\n');
        }
        _ => (),
    }
    if progress.bisect {
        out.extend_from_slice(b"You are currently bisecting");
        if let Some(from) = file(&git.join("BISECT_START"))? {
            out.extend_from_slice(b", started from branch '");
            out.extend_from_slice(&state.short(&from)?);
            out.push(b'\'');
        }
        out.extend_from_slice(b".\n");
        if opts.hints {
            out.extend_from_slice(b"  (use \"git bisect reset\" to get back to the original branch)\n");
        }
        out.push(b'\n');
    }
    Ok(())
}
