use super::{Journal, Ready, Replay, message, record, update};
use crate::{
    Context, commit,
    config::editor,
    effects::{
        hooks::{Hook, Outcome},
        sequence as state,
    },
    revision,
    sequence::resolution,
};
use fori_core::{Error, HashKind, Id, Result};
use fori_history::Commit;
use fori_refs::{Change, Expected};
use std::io::Write;

fn command<H: HashKind>(machine: &Replay<'_, H>, line: &[u8], out: &mut Vec<u8>) -> Result<()> {
    let space = |b: &u8| *b == b' ';
    let mut words = line.splitn(3, space);
    let verb = words.next().unwrap_or_default();
    if matches!(
        verb,
        b"exec" | b"x" | b"break" | b"b" | b"noop" | b"update-ref" | b"u" | b"label" | b"l" | b"reset" | b"t"
    ) {
        out.extend_from_slice(b"#    ");
        out.extend_from_slice(line);
        out.push(b'\n');
        return Ok(());
    }
    let mut name = words.next().ok_or_else(|| Error::invalid("invalid rebase command"))?;
    out.extend_from_slice(b"#    ");
    out.extend_from_slice(verb);
    out.push(b' ');
    if matches!(name, b"-c" | b"-C") {
        out.extend_from_slice(name);
        out.push(b' ');
        words = words.next().unwrap_or_default().splitn(2, space);
        name = words.next().ok_or_else(|| Error::invalid("missing todo commit"))?;
    }
    let id = Id::<H>::parse(name)?;
    let hex = id.hex();
    out.extend_from_slice(revision::abbreviated(machine.objects, id, &hex, machine.minimum)?);
    if let Some(rest) = words.next() {
        out.push(b' ');
        out.extend_from_slice(rest);
    }
    out.push(b'\n');
    Ok(())
}

pub(super) fn check_editor(ctx: &Context<'_>) -> Result<()> {
    let config = &ctx.repo.config;
    if config.boolean("commit.gpgsign", false)?
        || config.get("commit.cleanup").is_some()
        || editor::comment(ctx)? != b"#"
    {
        return Err(Error::unsupported("rebase commit settings"));
    }
    config.boolean("commit.status", true)?;
    Ok(())
}

pub(super) struct Position<'a, H: HashKind> {
    pub branch: &'a [u8],
    pub onto: Id<H>,
    pub journal: &'a Journal,
    pub completed: usize,
}
impl<H: HashKind> Position<'_, H> {
    pub(super) fn empty(self, machine: &Replay<'_, H>, source: Id<H>, title: &[u8]) -> Result<()> {
        let hex = self.onto.hex();
        let onto = String::from_utf8_lossy(revision::abbreviated(machine.objects, self.onto, &hex, machine.minimum)?);
        // Empty replay advice and todo progress from Git builtin/commit.c and wt-status.c.
        eprintln!(
            "The previous cherry-pick is now empty, possibly due to conflict resolution.\nIf you wish to commit it anyway, use:\n\n    git commit --allow-empty\n\nOtherwise, please use 'git rebase --skip'\ninteractive rebase in progress; onto {onto}"
        );
        let show = |i| -> Result<()> {
            let mut line = Vec::new();
            command(machine, self.journal.line(i)?, &mut line)?;
            eprint!("{}", String::from_utf8_lossy(line.strip_prefix(b"# ").unwrap_or(&line)));
            Ok(())
        };
        let n = self.completed;
        if n == 1 {
            eprintln!("Last command done (1 command done):");
        } else {
            eprintln!("Last commands done ({n} commands done):");
        }
        for i in n.saturating_sub(2)..n {
            show(i)?;
        }
        if n > 2 {
            eprintln!("  (see more in file .git/rebase-merge/done)");
        }
        let remaining = self.journal.count().saturating_sub(n);
        match remaining {
            0 => eprintln!("No commands remaining."),
            1 => eprintln!("Next command to do (1 remaining command):"),
            _ => eprintln!("Next commands to do ({remaining} remaining commands):"),
        }
        for i in (n..self.journal.count()).take(2) {
            show(i)?;
        }
        if remaining > 0 {
            eprintln!("  (use \"git rebase --edit-todo\" to view and edit)");
        }
        if let Some(branch) = self.branch.strip_prefix(b"refs/heads/") {
            eprintln!("You are currently rebasing branch '{}' on '{onto}'.", String::from_utf8_lossy(branch));
        } else {
            eprintln!("You are currently rebasing.");
        }
        let hex = source.hex();
        let short = revision::abbreviated(machine.objects, source, &hex, machine.minimum)?;
        eprintln!(
            "  (all conflicts fixed: run \"git rebase --continue\")\n\nnothing to commit, working tree clean\nCould not apply {}... # {}",
            String::from_utf8_lossy(short),
            String::from_utf8_lossy(title)
        );
        Ok(())
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Continue,
    ContinueEdit,
    ContinueFold,
    Reword,
    Fixup,
    Squash,
}
pub(super) struct Resolution<H: HashKind> {
    purpose: Purpose,
    parent: Id<H>,
    second: Option<Id<H>>,
    pub tree: Id<H>,
    author: Vec<u8>,
    template: Vec<u8>,
}
impl<H: HashKind> Resolution<H> {
    pub(super) fn prepare(
        ctx: &Context<'_>,
        machine: &Replay<'_, H>,
        ready: Ready<H>,
        position: Position<'_, H>,
        amend: Option<Id<H>>,
    ) -> Result<Self> {
        let dir = ctx.repo.layout.git_dir.join("rebase-merge");
        let required =
            |name| crate::sequence::resume::read(&dir, name)?.ok_or_else(|| Error::invalid("missing replay metadata"));
        let source = match amend {
            Some(id) => id,
            None => Id::<H>::parse(required("stopped-sha")?.trim_ascii_end())?,
        };
        let mut raw = Vec::new();
        machine.objects.read(&source, &mut raw)?;
        let commit = Commit::<H>::parse(&raw)?;
        let author =
            commit.headers().find_map(|h| h.value(b"author")).ok_or_else(|| Error::corrupt("missing author"))?.to_vec();
        let (parent, purpose) = if amend.is_some() {
            let mut parents = commit.parents();
            let parent = parents.next().ok_or_else(|| Error::unsupported("root amendment"))?;
            if parents.next().is_some() {
                return Err(Error::unsupported("merge amendment"));
            }
            let purpose = if crate::sequence::resume::read(&dir, "current-fixups")?.is_some() {
                Purpose::ContinueFold
            } else {
                Purpose::ContinueEdit
            };
            (parent, purpose)
        } else {
            (ready.tip, Purpose::Continue)
        };
        let mut template = required("message")?;
        if amend.is_some() {
            let raw = std::mem::take(&mut template);
            editor::strip(&raw, None, &mut template);
        }
        Self { tree: ready.tree, author, template, purpose, parent, second: None }.describe(ctx, machine, position)
    }
    pub(super) fn amend(
        ctx: &mut Context<'_>,
        machine: &Replay<'_, H>,
        position: Position<'_, H>,
        head: Id<H>,
        tree: Id<H>,
        squash: Option<(super::fold::Mode, &[u8])>,
    ) -> Result<Option<Id<H>>> {
        let mut raw = Vec::new();
        machine.objects.read(&head, &mut raw)?;
        let base = Commit::<H>::parse(&raw)?;
        let author =
            base.headers().find_map(|h| h.value(b"author")).ok_or_else(|| Error::corrupt("missing author"))?.to_vec();
        let parent = base.parents().next().ok_or_else(|| Error::invalid("cannot amend root in rebase"))?;
        use super::fold::Mode;
        let (template, purpose) = if let Some((Mode::CombinedSquash, text)) = squash {
            (text.to_vec(), Purpose::Squash)
        } else if let Some((Mode::CombinedFixup, text)) = squash {
            (text.to_vec(), Purpose::Fixup)
        } else if let Some((Mode::EditFixup, text)) = squash {
            // Git sequencer.c: fixup -c comments out the previous message.
            let mut template =
                b"# This is a combination of 2 commits.\n# The 1st commit message will be skipped:\n\n".to_vec();
            for line in base.message().trim_ascii_end().split(|b| *b == b'\n') {
                template.extend_from_slice(if line.is_empty() { b"#" } else { b"# " });
                template.extend_from_slice(line);
                template.push(b'\n');
            }
            template.extend_from_slice(b"\n# This is the commit message #2:\n\n");
            template.extend_from_slice(text.trim_ascii_end());
            template.push(b'\n');
            (template, Purpose::Fixup)
        } else if let Some((_, text)) = squash {
            // Git sequencer.c: combined message for a squash pair.
            (
                [
                    b"# This is a combination of 2 commits.\n# This is the 1st commit message:\n\n".as_slice(),
                    base.message().trim_ascii_end(),
                    b"\n\n# This is the commit message #2:\n\n",
                    text.trim_ascii_end(),
                    b"\n",
                ]
                .concat(),
                Purpose::Squash,
            )
        } else {
            (base.message().to_vec(), Purpose::Reword)
        };
        let second = base.parents().nth(1);
        let edit = Self { tree, author, template, purpose, parent, second }.describe(ctx, machine, position)?;
        let old = revision::tree(machine.objects, parent, &mut Vec::new())?;
        edit.commit(ctx, machine, Ready { tip: head, tree: old })
    }
    fn describe(self, ctx: &Context<'_>, machine: &Replay<'_, H>, position: Position<'_, H>) -> Result<Self> {
        let Position { branch, onto, journal, completed } = position;
        let Self { tree, author, mut template, purpose, parent, second } = self;
        let config = &ctx.repo.config;
        check_editor(ctx)?;
        if config.boolean("commit.status", true)? {
            let hex = onto.hex();
            let short = revision::abbreviated(machine.objects, onto, &hex, machine.minimum)?;
            // Commit editor instructions and progress from Git builtin/commit.c and wt-status.c.
            template.extend_from_slice(b"\n# Please enter the commit message for your changes. Lines starting\n# with '#' will be ignored, and an empty message aborts the commit.\n#\n");
            if purpose != Purpose::Continue {
                template.extend_from_slice(b"# Date:      ");
                crate::for_each_ref::object::date_value(
                    super::identity(&author)?.1.trim_ascii(),
                    b"default",
                    &mut template,
                )?;
                template.extend_from_slice(b"\n#\n");
            }
            template.extend_from_slice(b"# interactive rebase in progress; onto ");
            template.extend_from_slice(short);
            template.push(b'\n');
            if completed == 1 {
                template.extend_from_slice(b"# Last command done (1 command done):\n");
            } else {
                writeln!(template, "# Last commands done ({completed} commands done):").map_err(crate::output_error)?;
            }
            for i in completed.saturating_sub(2)..completed {
                command(machine, journal.line(i)?, &mut template)?;
            }
            let remaining = journal.count().saturating_sub(completed);
            match remaining {
                0 => template.extend_from_slice(b"# No commands remaining.\n"),
                1 => template.extend_from_slice(b"# Next command to do (1 remaining command):\n"),
                _ => writeln!(template, "# Next commands to do ({remaining} remaining commands):")
                    .map_err(crate::output_error)?,
            }
            for i in (completed..journal.count()).take(2) {
                command(machine, journal.line(i)?, &mut template)?;
            }
            if branch == b"detached HEAD" {
                template.extend_from_slice(b"# You are currently rebasing.\n#\n");
            } else {
                if matches!(purpose, Purpose::Reword | Purpose::ContinueEdit) {
                    template.extend_from_slice(b"# You are currently editing a commit while rebasing branch '");
                } else {
                    template.extend_from_slice(b"# You are currently rebasing branch '");
                }
                template.extend_from_slice(branch.strip_prefix(b"refs/heads/").unwrap_or(branch));
                template.extend_from_slice(b"' on '");
                template.extend_from_slice(short);
                template.extend_from_slice(b"'.\n#\n");
            }
            resolution::changes(ctx, machine.objects, parent, &mut template)?;
        }
        Ok(Self { tree, author, template, purpose, parent, second })
    }
    pub(super) fn commit(
        self,
        ctx: &mut Context<'_>,
        machine: &Replay<'_, H>,
        before: Ready<H>,
    ) -> Result<Option<Id<H>>> {
        let old = if self.second.is_some() {
            self.tree
        } else if matches!(self.purpose, Purpose::ContinueEdit | Purpose::ContinueFold) {
            revision::tree(machine.objects, self.parent, &mut Vec::new())?
        } else {
            before.tree
        };
        let candidate = commit::prepare(ctx, machine.objects, false)?;
        if candidate.tree != self.tree {
            return Err(Error::invalid("index changed during rebase"));
        }
        ctx.author_env = Some(commit::author_environment(&self.author)?);
        state::state(ctx, "COMMIT_EDITMSG", &self.template)?;
        let file = ctx.repo.layout.git_dir.join("COMMIT_EDITMSG");
        let arg = file.strip_prefix(ctx.root()?).unwrap_or(&file).as_os_str();
        if ctx.hook(Hook::PrepareMessage(&ctx.repo.layout.index_file, arg))? == Outcome::Veto {
            return Ok(None);
        }
        let raw = std::fs::read(&file).map_err(|e| Error::io("read", &file, e))?;
        let edited = editor::edit(ctx, "COMMIT_EDITMSG", &raw)?;
        let mut text = Vec::new();
        editor::strip(&edited, Some(b"#"), &mut text);
        if text.is_empty() {
            return Ok(None);
        }
        let title = message::subject(&text);
        let parents: &[Id<H>] = match self.second {
            Some(other) => &[self.parent, other],
            None => &[self.parent],
        };
        let id = record::write(ctx, machine.objects, self.tree, parents, &self.author, &text)?;
        let action: &[u8] = match self.purpose {
            Purpose::Continue | Purpose::ContinueEdit | Purpose::ContinueFold => b"rebase (continue): ",
            Purpose::Reword if self.second.is_some() => b"rebase (merge): ",
            Purpose::Reword => b"rebase (reword): ",
            Purpose::Squash => b"rebase (squash): ",
            Purpose::Fixup => b"rebase (fixup): ",
        };
        let log = [action, title].concat();
        update(ctx, machine.refs, b"HEAD", Expected::Id(before.tip), Change::Set(id), &log)?;
        state::finish_resolution(ctx, machine.refs)?;
        if self.purpose == Purpose::ContinueFold {
            let path = ctx.repo.layout.git_dir.join("SQUASH_MSG");
            if let Err(err) = std::fs::remove_file(&path)
                && err.kind() != std::io::ErrorKind::NotFound
            {
                return Err(Error::io("remove", path, err));
            }
        }
        if machine.rerere {
            crate::rerere::record::<H>(ctx)?;
        }
        ctx.hook(Hook::PostCommit)?;
        ctx.author_env = None;
        let author = if self.purpose == Purpose::Continue { b"".as_slice() } else { &self.author };
        record::summary(ctx, machine.objects, old, self.tree, id, author, title)?;
        Ok(Some(id))
    }
}
