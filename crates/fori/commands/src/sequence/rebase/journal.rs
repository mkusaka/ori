use super::{Request, message};
use crate::{Context, diff_tree::LogDiff, effects::sequence as state, pretty, revision};
use fori_core::{Error, HashKind, Id, Result};
use fori_history::Commit;
use fori_odb::ObjectStore;
use std::{fs, io::Write};

// Editor help from Git's sequencer.c, append_todo_help.
const HELP: &[u8] = br#"#
# Commands:
# p, pick <commit> = use commit
# r, reword <commit> = use commit, but edit the commit message
# e, edit <commit> = use commit, but stop for amending
# s, squash <commit> = use commit, but meld into previous commit
# f, fixup [-C | -c] <commit> = like "squash" but keep only the previous
#                    commit's log message, unless -C is used, in which case
#                    keep only this commit's message; -c is same as -C but
#                    opens the editor
# x, exec <command> = run command (the rest of the line) using shell
# b, break = stop here (continue rebase later with 'git rebase --continue')
# d, drop <commit> = remove commit
# l, label <label> = label current HEAD with a name
# t, reset <label> = reset HEAD to a label
# m, merge [-C <commit> | -c <commit>] <label> [# <oneline>]
#         create a merge commit using the original merge commit's
#         message (or the oneline, if no original merge commit was
#         specified); use -c <commit> to reword the commit message
# u, update-ref <ref> = track a placeholder for the <ref> to be updated
#                       to this position in the new commits. The <ref> is
#                       updated at the end of the rebase
#
# These lines can be re-ordered; they are executed from top to bottom.
#
# If you remove a line here THAT COMMIT WILL BE LOST.
#
# However, if you remove everything, the rebase will be aborted.
#
"#;

pub(super) struct Journal {
    text: Vec<u8>,
    ends: Vec<usize>,
}
fn write(ctx: &Context<'_>, file: &str, body: &[u8]) -> Result<()> {
    state::state(ctx, &format!("rebase-merge/{file}"), body)
}
impl Journal {
    pub(super) fn plan<H: HashKind>(
        objects: &ObjectStore<H>,
        ids: &[Id<H>],
        before: Id<H>,
        onto: Id<H>,
        minimum: usize,
    ) -> Result<Self> {
        let mut text = Vec::new();
        let mut ends = Vec::new();
        let mut scratch = Vec::new();
        for &id in ids {
            objects.read(&id, &mut scratch)?;
            let commit = Commit::<H>::parse(&scratch)?;
            text.extend_from_slice(b"pick ");
            text.extend_from_slice(id.hex().as_bytes());
            text.extend_from_slice(b" # ");
            text.extend_from_slice(message::subject(commit.message()));
            text.push(b'\n');
            ends.push(text.len());
        }
        let (a, b) = (onto.hex(), before.hex());
        let base = revision::abbreviated(objects, onto, &a, minimum)?;
        let head = revision::abbreviated(objects, before, &b, minimum)?;
        text.extend_from_slice(b"\n# Rebase ");
        text.extend_from_slice(base);
        text.extend_from_slice(b"..");
        text.extend_from_slice(head);
        text.extend_from_slice(b" onto ");
        text.extend_from_slice(base);
        let count = ids.len();
        let suffix = if count == 1 { "" } else { "s" };
        writeln!(text, " ({count} command{suffix})").map_err(crate::output_error)?;
        text.extend_from_slice(HELP);
        Ok(Self { text, ends })
    }
    pub(super) fn resume<H: HashKind>(done: Vec<u8>, todo: &[u8]) -> Result<(Self, Vec<Id<H>>, usize)> {
        let mut ends = Vec::new();
        let mut offset = 0usize;
        for line in done.split_inclusive(|b| *b == b'\n') {
            offset = offset.saturating_add(line.len());
            if !line.trim_ascii().is_empty() && !line.starts_with(b"#") {
                ends.push(offset);
            }
        }
        let completed = ends.len();
        let mut text = done;
        let mut ids = Vec::new();
        for line in todo.split_inclusive(|b| *b == b'\n') {
            let mut fields = line.split(u8::is_ascii_whitespace).filter(|word| !word.is_empty());
            match fields.next() {
                None | Some(b"#") => continue,
                Some(b"pick" | b"p") => {}
                _ => return Err(Error::unsupported("rebase todo command")),
            }
            let id = Id::parse(fields.next().ok_or_else(|| Error::invalid("missing todo commit"))?)?;
            ids.push(id);
            text.extend_from_slice(line);
            ends.push(text.len());
        }
        Ok((Self { text, ends }, ids, completed))
    }
    pub(super) fn line(&self, index: usize) -> Result<&[u8]> {
        let start = index.checked_sub(1).and_then(|i| self.ends.get(i)).copied().unwrap_or_default();
        let end = *self.ends.get(index).ok_or_else(|| Error::corrupt("missing rebase command"))?;
        self.text.get(start..end).map(<[u8]>::trim_ascii_end).ok_or_else(|| Error::corrupt("invalid command range"))
    }
    pub(super) fn count(&self) -> usize {
        self.ends.len()
    }
    pub(super) fn begin<H: HashKind>(
        &self,
        ctx: &Context<'_>,
        branch: &[u8],
        before: Id<H>,
        onto: Id<H>,
        request: &Request<'_>,
    ) -> Result<()> {
        let dir = ctx.repo.layout.git_dir.join("rebase-merge");
        fs::create_dir(&dir).map_err(|e| Error::io("mkdir", dir, e))?;
        write(ctx, "head-name", &[branch, b"\n"].concat())?;
        write(ctx, "orig-head", format!("{before}\n").as_bytes())?;
        write(ctx, "onto", format!("{onto}\n").as_bytes())?;
        for file in ["interactive", "no-reschedule-failed-exec", "drop_redundant_commits"] {
            write(ctx, file, b"")?;
        }
        if request.quiet {
            write(ctx, "quiet", b"")?;
        }
        if request.author_date {
            write(ctx, "cdate_is_adate", b"")?;
        }
        if request.signoff {
            write(ctx, "signoff", b"--signoff\n")?;
        }
        write(ctx, "git-rebase-todo.backup", &self.text)?;
        write(ctx, "end", format!("{}\n", self.count()).as_bytes())?;
        self.advance(ctx, 0)
    }
    pub(super) fn advance(&self, ctx: &Context<'_>, number: usize) -> Result<()> {
        let end = self.ends.last().copied().unwrap_or(0);
        let offset = number.checked_sub(1).and_then(|i| self.ends.get(i)).copied().unwrap_or(0);
        let todo = self.text.get(offset..end).ok_or_else(|| Error::corrupt("invalid rebase position"))?;
        write(ctx, "git-rebase-todo", todo)?;
        if number != 0 {
            write(ctx, "done", self.text.get(..offset).ok_or_else(|| Error::corrupt("missing rebase history"))?)?;
            write(ctx, "msgnum", format!("{number}\n").as_bytes())?;
        }
        Ok(())
    }
    pub(super) fn finish(self, ctx: &Context<'_>) -> Result<()> {
        let dir = ctx.repo.layout.git_dir.join("rebase-merge");
        fs::remove_dir_all(&dir).map_err(|e| Error::io("remove", dir, e))
    }
}

pub(super) struct Pause {
    author: Vec<u8>,
    patch: Vec<u8>,
}
impl Pause {
    pub(super) fn prepare<H: HashKind>(
        ctx: &Context<'_>,
        objects: &ObjectStore<H>,
        raw: &[u8],
        base: Id<H>,
        tree: Id<H>,
        minimum: usize,
    ) -> Result<Self> {
        let person = pretty::Person::parse(raw, b"author ");
        let mut author = Vec::new();
        for (key, value) in [(b"NAME".as_slice(), person.name), (b"EMAIL", person.email), (b"DATE", person.date)] {
            author.extend_from_slice(b"GIT_AUTHOR_");
            author.extend_from_slice(key);
            author.extend_from_slice(b"='");
            if key == b"DATE" {
                author.push(b'@');
            }
            for &b in value {
                if b == b'\'' {
                    author.extend_from_slice(b"'\\''");
                } else {
                    author.push(b);
                }
            }
            author.extend_from_slice(b"'\n");
        }
        let mut patch = Vec::new();
        LogDiff::parse(ctx, &["-p".into()])?.render(objects, minimum, Some(base), tree, &mut patch)?;
        Ok(Self { author, patch })
    }
    pub(super) fn save<H: HashKind>(self, ctx: &Context<'_>, id: Id<H>, text: &[u8]) -> Result<()> {
        write(ctx, "author-script", &self.author)?;
        write(ctx, "patch", &self.patch)?;
        write(ctx, "message", text)?;
        write(ctx, "stopped-sha", format!("{id}\n").as_bytes())
    }
}
