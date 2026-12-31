use super::{Journal, Ready, Replay, advance_commit, message, record};
use crate::{
    Context,
    commit::{self, Cleanup},
    config::editor,
    effects::{
        hooks::{Hook, Outcome},
        message::Message,
        sequence as state,
    },
    prune_packed::Stamp,
    revision,
    sequence::resolution,
};
use fori_core::{Error, HashKind, Id, Result};
use fori_history::Commit;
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
    if let Ok(id) = Id::<H>::parse(name) {
        let hex = id.hex();
        out.extend_from_slice(revision::abbreviated(machine.objects, id, &hex, machine.minimum)?);
    } else {
        out.extend_from_slice(name);
    }
    if let Some(rest) = words.next() {
        out.push(b' ');
        out.extend_from_slice(rest);
    }
    out.push(b'\n');
    Ok(())
}

pub(super) fn check_todo(ctx: &Context<'_>) -> Result<()> {
    editor::comment(ctx)?;
    super::super::edited_cleanup(ctx)?;
    ctx.repo.config.boolean("commit.status", true)?;
    Ok(())
}

pub(super) struct Position<'a, H: HashKind> {
    pub branch: &'a [u8],
    pub onto: Id<H>,
    pub journal: &'a Journal,
    pub completed: usize,
}
impl<H: HashKind> Position<'_, H> {
    fn progress(&self, machine: &Replay<'_, H>, mut template: Option<&mut Vec<u8>>) -> Result<()> {
        let done = self.completed;
        let remaining = self.journal.count().saturating_sub(done);
        let advice = template.is_none();
        let mut line = Vec::new();
        let mut section = |heading: std::fmt::Arguments<'_>, range: std::ops::Range<usize>| -> Result<()> {
            if let Some(out) = &mut template {
                writeln!(out, "# {heading}").map_err(crate::output_error)?;
            } else {
                eprintln!("{heading}");
            }
            for i in range.take(2) {
                line.clear();
                command(machine, self.journal.line(i)?, template.as_deref_mut().unwrap_or(&mut line))?;
                if advice {
                    eprint!("{}", String::from_utf8_lossy(line.strip_prefix(b"# ").unwrap_or(&line)));
                }
            }
            Ok(())
        };
        let past = done.saturating_sub(2)..done;
        if done == 1 {
            section(format_args!("Last command done (1 command done):"), past)?;
        } else {
            section(format_args!("Last commands done ({done} commands done):"), past)?;
        }
        if advice && done > 2 {
            eprintln!("  (see more in file .git/rebase-merge/done)");
        }
        let next = done..self.journal.count();
        match remaining {
            0 => section(format_args!("No commands remaining."), next)?,
            1 => section(format_args!("Next command to do (1 remaining command):"), next)?,
            _ => section(format_args!("Next commands to do ({remaining} remaining commands):"), next)?,
        }
        if advice && remaining > 0 {
            eprintln!("  (use \"git rebase --edit-todo\" to view and edit)");
        }
        Ok(())
    }

    pub(super) fn empty(self, machine: &Replay<'_, H>, source: Id<H>, title: &[u8]) -> Result<()> {
        let hex = self.onto.hex();
        let onto = String::from_utf8_lossy(revision::abbreviated(machine.objects, self.onto, &hex, machine.minimum)?);
        // Empty replay advice and todo progress from Git builtin/commit.c and wt-status.c.
        eprintln!(
            "The previous cherry-pick is now empty, possibly due to conflict resolution.\nIf you wish to commit it anyway, use:\n\n    git commit --allow-empty\n\nOtherwise, please use 'git rebase --skip'\ninteractive rebase in progress; onto {onto}"
        );
        self.progress(machine, None)?;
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
    CleanFold,
    EditFold,
    Reword,
    Fixup,
    Squash,
}
// Git quote.c:sq_dequote accepts only an escaped quote or bang between quoted parts.
fn dequote(mut input: &[u8]) -> Option<Vec<u8>> {
    let mut value = Vec::new();
    loop {
        let part = input.strip_prefix(b"'")?;
        let (text, tail) = part.split_at(part.iter().position(|&b| b == b'\'')?);
        value.extend_from_slice(text);
        match tail {
            b"'" => return Some(value),
            [b'\'', b'\\', c @ (b'\'' | b'!'), rest @ ..] => {
                value.push(*c);
                input = rest;
            }
            _ => return None,
        }
    }
}

pub(super) fn script_author(script: &[u8]) -> Option<Vec<u8>> {
    let (mut name, mut email, mut date) = (None, None, None);
    if script.contains(&0) {
        return None;
    }
    for line in script.split_inclusive(|&b| b == b'\n') {
        let mut fields = line.strip_suffix(b"\n").unwrap_or(line).splitn(2, |&b| b == b'=');
        let slot = match fields.next()? {
            b"GIT_AUTHOR_NAME" => &mut name,
            b"GIT_AUTHOR_EMAIL" => &mut email,
            b"GIT_AUTHOR_DATE" => &mut date,
            _ => return None,
        };
        if slot.replace(dequote(fields.next()?)?).is_some() {
            return None;
        }
    }
    let date = fori_repo::parse_date(std::str::from_utf8(&date?).ok()?).ok()?;
    let clean = |mut value: Vec<u8>| {
        value.retain(|b| !matches!(b, b'<' | b'>'));
        value
    };
    let name = clean(name?);
    let email = clean(email?);
    Some([name.trim_ascii(), b" <", email.trim_ascii(), b"> ", date.as_bytes()].concat())
}

fn merge_head<H: HashKind>(ctx: &Context<'_>) -> Result<Option<Id<H>>> {
    let Some(raw) = crate::sequence::resume::read(&ctx.repo.layout.git_dir, "MERGE_HEAD")? else { return Ok(None) };
    let raw = raw.trim_ascii_end();
    if raw.contains(&b'\n') {
        return Err(Error::unsupported("octopus rebase"));
    }
    Id::parse(raw).map(Some)
}

pub(super) struct Resolution<H: HashKind> {
    purpose: Purpose,
    parent: Option<Id<H>>,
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
        amend: Option<Id<H>>,
    ) -> Result<Option<Self>> {
        check_todo(ctx)?;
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
        let author = if amend.is_some() {
            commit.headers().find_map(|h| h.value(b"author")).ok_or_else(|| Error::corrupt("missing author"))?.to_vec()
        } else if let Some(author) =
            crate::sequence::resume::read(&dir, "author-script")?.as_deref().and_then(script_author)
        {
            author
        } else {
            eprintln!("error: missing or invalid rebase author-script");
            return Ok(None);
        };
        let (parent, purpose) = if amend.is_some() {
            let mut parents = commit.parents();
            let parent = parents.next();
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
            (Some(ready.tip), Purpose::Continue)
        };
        let mut template = required("message")?;
        let mut purpose = purpose;
        if purpose == Purpose::ContinueFold && commit.tree == ready.tree {
            // Dropping the failed command leaves HEAD's intermediate message.
            template = commit.message().to_vec();
            let current = required("current-fixups")?;
            let mut previous = current.rsplit(|&b| b == b'\n');
            previous.next();
            if !previous.any(|row| row.starts_with(b"squash ") || row.starts_with(b"fixup -c ")) {
                purpose = Purpose::CleanFold;
            } else {
                purpose = Purpose::EditFold;
            }
        }
        // A merge that stopped after its checkout still needs its other parent.
        let second = if amend.is_none() { merge_head(ctx)? } else { None };
        Ok(Some(Self { tree: ready.tree, author, template, purpose, parent, second }))
    }
    pub(super) fn amend(
        ctx: &mut Context<'_>,
        machine: &Replay<'_, H>,
        position: Position<'_, H>,
        head: Id<H>,
        tree: Id<H>,
        squash: Option<(super::fold::Mode, &[u8], Id<H>)>,
    ) -> Result<Option<Id<H>>> {
        let mut raw = Vec::new();
        check_todo(ctx)?;
        machine.objects.read(&head, &mut raw)?;
        let base = Commit::<H>::parse(&raw)?;
        let author =
            base.headers().find_map(|h| h.value(b"author")).ok_or_else(|| Error::corrupt("missing author"))?.to_vec();
        let parent = base.parents().next();
        use super::fold::Mode;
        let source = squash.map(|(_, _, id)| id);
        let squash = squash.map(|(mode, text, _)| (mode, text));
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
        let edit = Self { tree, author, template, purpose, parent, second };
        edit.commit(ctx, machine, Ready { tip: head, tree: base.tree }, position, source)
    }
    fn describe(
        self,
        ctx: &Context<'_>,
        machine: &Replay<'_, H>,
        position: Position<'_, H>,
        before_hook: Option<crate::stage::Snapshot<H>>,
        prefix: &[u8],
    ) -> Result<Self> {
        let Position { branch, onto, .. } = position;
        let Self { tree, author, mut template, purpose, parent, second } = self;
        let config = &ctx.repo.config;
        if purpose != Purpose::CleanFold && config.boolean("commit.status", true)? {
            let cleanup = machine.opts.cleanup.unwrap_or(Cleanup::Strip);
            let start = template.len();
            let merging = purpose == Purpose::Continue && second.is_some();
            let picking = machine.refs.resolve(fori_refs::RefName::new(b"CHERRY_PICK_HEAD")?)?.id.is_some();
            if picking {
                if cleanup == Cleanup::Scissors {
                    commit::append_cut(&mut template, b"#");
                }
                template.extend_from_slice(record::PICK_ADVICE);
            } else if merging {
                template.extend_from_slice(resolution::MERGE_ADVICE);
            }
            let hex = onto.hex();
            let short = revision::abbreviated(machine.objects, onto, &hex, machine.minimum)?;
            // Commit editor instructions and progress from Git builtin/commit.c and wt-status.c.
            message::instructions(&mut template, cleanup);
            if !picking && cleanup == Cleanup::Scissors {
                commit::append_cut(&mut template, b"#");
            }
            template.extend_from_slice(b"#\n");
            let (who, date) = super::identity(&author)?;
            let show_author = !config.committer()?.starts_with(who);
            if show_author {
                template.extend_from_slice(b"# Author:    ");
                template.extend_from_slice(who);
                template.push(b'\n');
            }
            if picking || purpose != Purpose::Continue {
                template.extend_from_slice(b"# Date:      ");
                crate::for_each_ref::object::date_value(date.trim_ascii(), b"default", &mut template)?;
                template.push(b'\n');
            }
            if show_author || picking || purpose != Purpose::Continue {
                template.extend_from_slice(b"#\n");
            }
            template.extend_from_slice(b"# interactive rebase in progress; onto ");
            template.extend_from_slice(short);
            template.push(b'\n');
            position.progress(machine, Some(&mut template))?;
            if merging {
                template.extend_from_slice(b"\n# All conflicts fixed but you are still merging.\n#\n");
            } else if branch == b"detached HEAD" {
                template.extend_from_slice(b"# You are currently rebasing.\n#\n");
            } else {
                if matches!(purpose, Purpose::Reword | Purpose::ContinueEdit | Purpose::EditFold) {
                    template.extend_from_slice(b"# You are currently editing a commit while rebasing branch '");
                } else {
                    template.extend_from_slice(b"# You are currently rebasing branch '");
                }
                template.extend_from_slice(branch.strip_prefix(b"refs/heads/").unwrap_or(branch));
                template.extend_from_slice(b"' on '");
                template.extend_from_slice(short);
                template.extend_from_slice(b"'.\n#\n");
            }
            resolution::append_changes(ctx, machine.objects, parent, &mut template, false, before_hook)?;
            message::comment_instructions(&mut template, start, prefix);
        }
        Ok(Self { tree, author, template, purpose, parent, second })
    }
    pub(super) fn commit(
        mut self,
        ctx: &mut Context<'_>,
        machine: &Replay<'_, H>,
        before: Ready<H>,
        position: Position<'_, H>,
        fold_source: Option<Id<H>>,
    ) -> Result<Option<Id<H>>> {
        let old = if self.second.is_some() {
            Some(self.tree)
        } else if self.purpose == Purpose::Continue {
            Some(before.tree)
        } else {
            self.parent.map(|id| revision::tree(machine.objects, id, &mut Vec::new())).transpose()?
        };
        let picking = machine.refs.resolve(fori_refs::RefName::new(b"CHERRY_PICK_HEAD")?)?.id.is_some();
        let draft_path = ctx.repo.layout.git_dir.join("COMMIT_EDITMSG");
        let prior = Stamp::get(&draft_path)?;
        let candidate = commit::prepare(ctx, machine.objects, false)?;
        if candidate.tree != self.tree {
            return Err(Error::invalid("index changed during rebase"));
        }
        ctx.author_env = Some(commit::author_environment(&self.author)?);
        let verify = self.purpose == Purpose::Reword;
        // The editor sees the post-hook worktree against the original index.
        let before_hook = (verify && super::has_hook(ctx, "pre-commit")?)
            .then(|| crate::stage::Snapshot::read(&ctx.repo.layout.index_file))
            .transpose()?;
        if verify {
            match ctx.commit_hook(Hook::PreCommit(&ctx.repo.layout.index_file), true)? {
                Outcome::Veto => return Ok(None),
                Outcome::Passed => self.tree = commit::prepare(ctx, machine.objects, false)?.tree,
                Outcome::Absent => (),
            }
        }
        // Select before adding editor advice, and keep the choice across hooks and edits.
        let editing = self.purpose != Purpose::CleanFold;
        let cleanup = if editing { machine.opts.cleanup.unwrap_or(Cleanup::Strip) } else { Cleanup::Strip };
        if cleanup != Cleanup::Verbatim {
            self.template = message::draft(&self.template);
        }
        let prefix = commit::draft_prefix(ctx, &self.template);
        if let Ok(prefix) = &prefix {
            self = self.describe(ctx, machine, position, before_hook, prefix)?;
        }
        if verify && Stamp::get(&draft_path)? != prior {
            return Err(Error::invalid("commit message changed during rebase pre-commit hook"));
        }
        let draft = Message::replay_checked(ctx, &self.template, prior)?;
        let prefix = match prefix {
            Ok(prefix) => prefix,
            Err(error) => {
                eprintln!("fatal: {error}");
                return Ok(None);
            }
        };
        let hook = if verify {
            Hook::ReuseMessage(&ctx.repo.layout.index_file, draft.argument(ctx)?, std::ffi::OsStr::new("HEAD"))
        } else {
            Hook::PrepareMessage(&ctx.repo.layout.index_file, draft.argument(ctx)?)
        };
        if ctx.commit_hook(hook, editing)? == Outcome::Veto {
            return Ok(None);
        }
        let mut edited = draft.read()?;
        if editing {
            edited = match draft.edit(ctx, &edited) {
                Err(err) if matches!(err.reason(), fori_core::Reason::Invalid(_)) => {
                    eprintln!("error: {err}");
                    return Ok(None);
                }
                result => result?,
            };
        }
        if verify && super::has_hook(ctx, "commit-msg")? {
            if ctx.commit_hook(Hook::CommitMessage(&ctx.repo.layout.index_file, draft.argument(ctx)?), true)?
                == Outcome::Veto
            {
                return Ok(None);
            }
            edited = draft.read()?;
        }
        let mut text = edited;
        message::clean(&mut text, cleanup, &prefix, editing);
        if text.is_empty() || (editing && message::empty(&text, cleanup)) {
            eprintln!("Aborting commit due to empty commit message.");
            return Ok(None);
        }
        let title = message::reflog_title(&text);
        let parents: &[Id<H>] = match (self.parent, self.second) {
            (Some(first), Some(other)) => &[first, other],
            _ => self.parent.as_slice(),
        };
        let Some(id) = super::write_commit(ctx, machine, self.tree, parents, &self.author, &text, fold_source)? else {
            return Ok(None);
        };
        let verb: &[u8] = match self.purpose {
            Purpose::Continue
            | Purpose::ContinueEdit
            | Purpose::ContinueFold
            | Purpose::CleanFold
            | Purpose::EditFold => b" (continue): ",
            Purpose::Reword if self.second.is_some() => b" (merge): ",
            Purpose::Reword => b" (reword): ",
            Purpose::Squash => b" (squash): ",
            Purpose::Fixup => b" (fixup): ",
        };
        let log = [super::reflog_action().as_ref(), verb, title].concat();
        if self.purpose == Purpose::Continue && merge_head(ctx)? != self.second {
            return Err(Error::invalid("MERGE_HEAD changed during rebase"));
        }
        advance_commit(ctx, machine, before.tip, id, &log)?;
        state::finish_resolution(ctx, machine.refs)?;
        if matches!(self.purpose, Purpose::ContinueFold | Purpose::CleanFold | Purpose::EditFold) {
            state::discard(ctx, "SQUASH_MSG")?;
        }
        if machine.rerere {
            crate::rerere::record::<H>(ctx)?;
        }
        ctx.commit_hook(Hook::PostCommit, editing)?;
        ctx.author_env = None;
        if !editing {
            return Ok(Some(id));
        }
        let author =
            if self.purpose == Purpose::Continue && !picking { super::identity(&self.author)?.0 } else { &self.author };
        let mut subject = Vec::new();
        crate::pretty::commit_subject(&text, &mut subject);
        record::summary(ctx, machine.objects, old, self.tree, id, author, &subject)?;
        Ok(Some(id))
    }
}
