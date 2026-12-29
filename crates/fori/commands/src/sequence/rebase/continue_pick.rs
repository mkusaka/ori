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
    let mut words = line.splitn(3, |b| *b == b' ');
    let verb = words.next().unwrap_or_default();
    let name = words.next().ok_or_else(|| Error::invalid("invalid rebase command"))?;
    let id = Id::<H>::parse(name)?;
    let hex = id.hex();
    out.extend_from_slice(b"#    ");
    out.extend_from_slice(verb);
    out.push(b' ');
    out.extend_from_slice(revision::abbreviated(machine.objects, id, &hex, machine.minimum)?);
    if let Some(rest) = words.next() {
        out.push(b' ');
        out.extend_from_slice(rest);
    }
    out.push(b'\n');
    Ok(())
}

pub(super) struct Resolution<H: HashKind> {
    pub tree: Id<H>,
    author: Vec<u8>,
    template: Vec<u8>,
}
impl<H: HashKind> Resolution<H> {
    pub(super) fn prepare(
        ctx: &Context<'_>,
        machine: &Replay<'_, H>,
        ready: Ready<H>,
        branch: &[u8],
        onto: Id<H>,
        journal: &Journal,
        completed: usize,
    ) -> Result<Self> {
        let dir = ctx.repo.layout.git_dir.join("rebase-merge");
        let required =
            |name| crate::sequence::resume::read(&dir, name)?.ok_or_else(|| Error::invalid("missing replay metadata"));
        let source = Id::<H>::parse(required("stopped-sha")?.trim_ascii_end())?;
        let mut raw = Vec::new();
        machine.objects.read(&source, &mut raw)?;
        let author = Commit::<H>::parse(&raw)?
            .headers()
            .find_map(|h| h.value(b"author"))
            .ok_or_else(|| Error::corrupt("missing author"))?
            .to_vec();
        let mut template = required("message")?;
        let config = &ctx.repo.config;
        if config.boolean("commit.gpgsign", false)?
            || config.get("commit.cleanup").is_some()
            || editor::comment(ctx)? != b"#"
        {
            return Err(Error::unsupported("rebase commit settings"));
        }
        if config.boolean("commit.status", true)? {
            let hex = onto.hex();
            let short = revision::abbreviated(machine.objects, onto, &hex, machine.minimum)?;
            // Commit editor instructions and progress from Git builtin/commit.c and wt-status.c.
            template.extend_from_slice(b"\n# Please enter the commit message for your changes. Lines starting\n# with '#' will be ignored, and an empty message aborts the commit.\n#\n# interactive rebase in progress; onto ");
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
            if completed > 2 {
                template.extend_from_slice(b"#  (see more in file .git/rebase-merge/done)\n");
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
            template.extend_from_slice(b"# You are currently rebasing branch '");
            template.extend_from_slice(branch.strip_prefix(b"refs/heads/").unwrap_or(branch));
            template.extend_from_slice(b"' on '");
            template.extend_from_slice(short);
            template.extend_from_slice(b"'.\n#\n");
            resolution::changes(ctx, machine.objects, ready.tip, &mut template)?;
        }
        Ok(Self { tree: ready.tree, author, template })
    }
    pub(super) fn commit(
        self,
        ctx: &mut Context<'_>,
        machine: &Replay<'_, H>,
        before: Ready<H>,
    ) -> Result<Option<Id<H>>> {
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
        let id = record::write(ctx, machine.objects, self.tree, &[before.tip], &self.author, &text)?;
        let log = [b"rebase (continue): ".as_slice(), title].concat();
        update(ctx, machine.refs, b"HEAD", Expected::Id(before.tip), Change::Set(id), &log)?;
        state::finish_resolution(ctx, machine.refs)?;
        if machine.rerere {
            crate::rerere::record::<H>(ctx)?;
        }
        ctx.hook(Hook::PostCommit)?;
        ctx.author_env = None;
        record::summary(ctx, machine.objects, before.tree, self.tree, id, b"", title)?;
        Ok(Some(id))
    }
}
