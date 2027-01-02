use super::{
    Request,
    edit::Edited,
    fold::{Mode, Step},
};
use crate::{Context, diff_tree::LogDiff, effects::sequence as state, pretty, revision};
use fori_core::{Error, HashKind, Id, Result};
use fori_history::Commit;
use fori_odb::ObjectStore;
use std::{io::Write, os::unix::fs::MetadataExt, path::Path};

pub(super) fn identity(dir: &Path) -> Result<(u64, u64)> {
    let meta = dir.symlink_metadata().map_err(|e| Error::io("inspect", dir, e))?;
    if !meta.is_dir() {
        return Err(Error::invalid("invalid rebase directory"));
    }
    Ok((meta.dev(), meta.ino()))
}

// Editor help from Git's sequencer.c, append_todo_help.
pub(super) const HELP: &[u8] = br#"#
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
    pub(super) completed: usize,
    pub(super) text: Vec<u8>,
    ends: Vec<usize>,
}
// Only the fixed startup files, never an entry per pick. A checkout filter or
// another client can replace the journal while the worktree is changing.
#[derive(Default)]
pub(super) struct Opening(Vec<(&'static str, crate::prune_packed::Stamp)>);

impl Opening {
    pub(super) fn capture(ctx: &Context<'_>, files: &[(&'static str, &[u8])]) -> Result<Self> {
        let dir = ctx.repo.layout.git_dir.join("rebase-merge");
        let mut opening = Self::default();
        for &(key, expected) in files {
            let stamp = crate::prune_packed::Stamp::get(&dir.join(key))?
                .ok_or_else(|| Error::invalid("missing initial rebase file"))?;
            if crate::sequence::resume::read(&dir, key)?.as_deref() != Some(expected) {
                return Err(Error::invalid("initial rebase state changed"));
            }
            opening.0.push((key, stamp));
        }
        opening.check(ctx)?;
        Ok(opening)
    }

    fn save(&mut self, dir: &Path, name: &'static str, data: &[u8]) -> Result<()> {
        self.0.push((name, state::fresh_rebase_start(dir, name, data)?));
        Ok(())
    }

    pub(super) fn check(&self, ctx: &Context<'_>) -> Result<()> {
        self.check_at(&ctx.repo.layout.git_dir.join("rebase-merge"))
    }

    fn check_at(&self, dir: &Path) -> Result<()> {
        if !dir.symlink_metadata().map_err(|e| Error::io("inspect", dir, e))?.is_dir()
            || self.0.iter().any(|(key, stamp)| !stamp.matches(&dir.join(key)))
        {
            return Err(Error::invalid("initial rebase journal changed during checkout"));
        }
        for entry in std::fs::read_dir(dir).map_err(|e| Error::io("read", dir, e))? {
            let file = entry.map_err(|e| Error::io("read", dir, e))?.file_name();
            if !self.0.iter().any(|&(key, _)| file == key) {
                return Err(Error::invalid("unexpected initial rebase state during checkout"));
            }
        }
        Ok(())
    }
}

fn write(ctx: &Context<'_>, file: &str, body: &[u8]) -> Result<()> {
    state::state(ctx, &format!("rebase-merge/{file}"), body)
}

pub(super) struct Instructions<'a, H: HashKind> {
    pub(super) objects: &'a ObjectStore<H>,
    pub(super) limit: usize,
    format: Option<pretty::Format>,
    names: std::collections::HashMap<Id<H>, Vec<u8>>,
    comment: Vec<u8>,
}

impl<'a, H: HashKind> Instructions<'a, H> {
    pub(super) fn plain(objects: &'a ObjectStore<H>) -> Self {
        Self { objects, limit: 0, format: None, names: Default::default(), comment: b"#".to_vec() }
    }

    pub(super) fn new(ctx: &Context<'_>, objects: &'a ObjectStore<H>, graph: bool) -> Result<Self> {
        let mut lines = Self::plain(objects);
        lines.comment = crate::config::editor::comment(ctx)?.to_vec();
        if graph {
            // Leave room in NAME_MAX for the lock and a collision suffix.
            lines.limit =
                usize::try_from(crate::gc::number(ctx, "rebase.maxlabellength", 255 - 5 - 16)?).unwrap_or(usize::MAX);
        }
        let Some(pattern) = ctx.repo.config.get("rebase.instructionformat").filter(|p| !p.is_empty()) else {
            return Ok(lines);
        };
        if !pattern.contains(&b'%') {
            return Err(Error::invalid("invalid --pretty format"));
        }
        let mut style = b"format:".to_vec();
        if !pattern.starts_with(b"#") {
            style.extend_from_slice(b"# ");
        }
        style.extend_from_slice(pattern);
        let mut format = pretty::Format {
            style,
            date: b"default".to_vec(),
            notes_disabled: true,
            source_disabled: true,
            ..Default::default()
        };
        if format.requests(|s| s.starts_with(b"G")) {
            return Err(Error::unsupported("signature in rebase instruction format"));
        }
        if format.mapped_identities() {
            format.map.load(ctx)?;
        }
        if format.decorations() {
            if graph {
                // The graph generator loads only full local branch names, newest decoration first.
                let refs = revision::display_refs::<H>(&ctx.repo.layout)?;
                crate::ranges::ref_pages(&*refs, b"refs/heads/", |page| {
                    for row in page.rows() {
                        let names = lines.names.entry(row.id).or_default();
                        if !names.is_empty() {
                            names.extend_from_slice(b" ,");
                        }
                        names.extend(row.name.iter().rev());
                    }
                    Ok(())
                })?;
                #[expect(clippy::iter_over_hash_type)] // Only the order within each commit's names matters.
                for names in lines.names.values_mut() {
                    names.reverse();
                }
            } else {
                lines.names = crate::log::revision_labels(ctx, objects, &format, true, None)?;
            }
        }
        lines.format = Some(format);
        Ok(lines)
    }

    pub(super) fn render(&self, id: Id<H>, raw: &[u8], pick: Option<&mut Vec<u8>>, out: &mut Vec<u8>) -> Result<()> {
        let commit = Commit::<H>::parse(raw)?;
        let start = out.len();
        let empty = if let Some(buf) = pick {
            let base = commit.parents().next().map(|parent| revision::tree(self.objects, parent, buf)).transpose()?;
            super::equivalent::empty(base, commit.tree)?
        } else {
            false
        };
        if let Some(format) = &self.format {
            // Isolate wrapping and padding from the command and all preceding rows.
            let mut annotation = Vec::new();
            pretty::Entry {
                id,
                commit,
                raw,
                store: self.objects,
                encoding: None,
                // Command IDs are abbreviated separately. Pretty fields use full IDs.
                minimum: id.hex().as_bytes().len(),
                width: None,
                refs: self.names.get(&id).map_or(&[], Vec::as_slice),
                notes: &[],
            }
            .render(format, &mut annotation)?;
            out.extend_from_slice(&annotation);
        } else {
            out.extend_from_slice(b"# ");
            pretty::commit_subject(commit.message(), out);
        }
        if empty {
            out.push(b' ');
            out.extend_from_slice(&self.comment);
            out.extend_from_slice(b" empty");
        }
        // An annotation must never become another executable todo command.
        if !out
            .get(start..)
            .is_some_and(|line| line.starts_with(b"#") && !line.iter().any(|b| matches!(b, 0 | b'\r' | b'\n')))
        {
            return Err(Error::invalid("invalid multiline rebase instruction"));
        }
        Ok(())
    }
}

impl Journal {
    fn after<H: HashKind>(&mut self, id: Id<H>, exec: &[&[u8]], branches: &super::updates::Decorations<H>) {
        // An exec may amend HEAD. Record the resulting tip, not the original pick.
        for command in exec {
            self.text.extend_from_slice(b"exec ");
            self.text.extend_from_slice(command);
            self.text.push(b'\n');
            self.ends.push(self.text.len());
        }
        if let Some(names) = branches.get(&id) {
            for (name, occupied) in names.iter().rev() {
                if let Some(path) = occupied {
                    self.text.extend_from_slice(b"# Ref ");
                    self.text.extend_from_slice(name);
                    self.text.extend_from_slice(b" checked out at '");
                    fori_diff::quote_path(&mut self.text, path.as_os_str().as_encoded_bytes(), false);
                    self.text.extend_from_slice(b"'\n\n");
                    if let Some(end) = self.ends.last_mut() {
                        *end = self.text.len();
                    }
                    continue;
                }
                self.text.extend_from_slice(b"update-ref ");
                self.text.extend_from_slice(name);
                self.text.extend_from_slice(b"\n\n");
                self.ends.push(self.text.len());
            }
        }
    }

    pub(super) fn graph<H: HashKind>(
        self,
        steps: &[Step<H>],
        exec: &[&[u8]],
        branches: &super::updates::Decorations<H>,
    ) -> Result<Self> {
        if exec.is_empty() && branches.is_empty() {
            return Ok(self);
        }
        let mut out = Self { text: Vec::with_capacity(self.text.len()), ends: Vec::new(), completed: 0 };
        let mut steps = steps.iter();
        let mut start = 0;
        for (i, &end) in self.ends.iter().enumerate() {
            out.text.extend_from_slice(self.text.get(start..end).ok_or_else(|| Error::corrupt("invalid rebase row"))?);
            out.ends.push(out.text.len());
            start = end;
            if matches!(super::edit::word(self.line(i)?).0, b"pick" | b"merge") {
                let step = steps.next().ok_or_else(|| Error::corrupt("missing rebase step"))?;
                out.after(step.id, exec, branches);
            }
        }
        if steps.next().is_some() {
            return Err(Error::corrupt("unmatched rebase step"));
        }
        Ok(out)
    }

    pub(super) fn plan<H: HashKind>(
        lines: &Instructions<'_, H>,
        ids: &[Step<H>],
        range: (Option<Id<H>>, Id<H>),
        onto: Id<H>,
        minimum: usize,
        exec: &[&[u8]],
        branches: &super::updates::Decorations<H>,
    ) -> Result<Self> {
        let mut journal = Self { text: Vec::new(), ends: Vec::new(), completed: 0 };
        let mut scratch = Vec::new();
        let objects = lines.objects;
        let mut parent = Vec::new();
        for (i, &step) in ids.iter().enumerate() {
            let id = step.id;
            objects.read(&id, &mut scratch)?;
            let Self { text, ends, .. } = &mut journal;
            text.extend_from_slice(step.verb());
            text.extend_from_slice(id.hex().as_bytes());
            text.push(b' ');
            lines.render(id, &scratch, Some(&mut parent), text)?;
            text.push(b'\n');
            ends.push(text.len());
            let folding = ids.get(i.saturating_add(1)).is_some_and(|s| s.mode != Mode::Pick);
            journal.after(id, if folding { &[] } else { exec }, branches);
        }
        // An empty range still offers the editor a command. Only an
        // empty list returned by the editor means the user cancelled.
        if journal.ends.is_empty() {
            journal.text.extend_from_slice(b"noop\n");
            journal.ends.push(journal.text.len());
        }
        journal.help(objects, range, onto, minimum)
    }
    pub(super) fn help<H: HashKind>(
        self,
        objects: &ObjectStore<H>,
        (upstream, before): (Option<Id<H>>, Id<H>),
        onto: Id<H>,
        minimum: usize,
    ) -> Result<Self> {
        let Self { mut text, ends, completed } = self;
        let (a, b) = (onto.hex(), before.hex());
        let base = revision::abbreviated(objects, onto, &a, minimum)?;
        let head = revision::abbreviated(objects, before, &b, minimum)?;
        text.extend_from_slice(b"\n# Rebase ");
        if let Some(id) = upstream {
            let hex = id.hex();
            text.extend_from_slice(revision::abbreviated(objects, id, &hex, minimum)?);
            text.extend_from_slice(b"..");
        }
        text.extend_from_slice(head);
        text.extend_from_slice(b" onto ");
        text.extend_from_slice(base);
        let count = ends.len();
        let suffix = if count == 1 { "" } else { "s" };
        writeln!(text, " ({count} command{suffix})").map_err(crate::output_error)?;
        text.extend_from_slice(HELP);
        Ok(Self { text, ends, completed })
    }
    pub(super) fn resume<H: HashKind>(done: Vec<u8>, todo: &[u8]) -> Result<(Self, Vec<Step<H>>, usize)> {
        Self::parse(done, todo, Id::parse)
    }
    pub(super) fn parse<H: HashKind>(
        done: Vec<u8>,
        todo: &[u8],
        resolve: impl Fn(&[u8]) -> Result<Id<H>>,
    ) -> Result<(Self, Vec<Step<H>>, usize)> {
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
        let mut paused = false;
        for line in todo.split_inclusive(|b| *b == b'\n') {
            let mut fields = line.split(u8::is_ascii_whitespace).filter(|word| !word.is_empty());
            match fields.next() {
                None | Some(b"#") => {
                    text.extend_from_slice(line);
                    continue;
                }
                // An edit stops the current invocation. Keep the entire
                // remaining program durable, but only plan it after the
                // user has chosen the replacement HEAD and edited todo.
                _ if paused => (),
                Some(op @ (b"pick" | b"p" | b"edit" | b"e")) => {
                    let id = resolve(fields.next().ok_or_else(|| Error::invalid("missing todo commit"))?)?;
                    ids.push(Step { id, mode: Mode::Pick });
                    paused = matches!(op, b"edit" | b"e");
                }
                Some(op @ (b"squash" | b"s" | b"reword" | b"r")) => {
                    let mode = if matches!(op, b"squash" | b"s") { Mode::Squash } else { Mode::Reword };
                    if mode == Mode::Squash && ids.is_empty() && completed == 0 {
                        return Err(Error::invalid("cannot squash without a previous commit"));
                    }
                    let id = resolve(fields.next().ok_or_else(|| Error::invalid("missing todo commit"))?)?;
                    ids.push(Step { id, mode });
                }
                Some(b"fixup" | b"f") => {
                    if ids.is_empty() && completed == 0 {
                        return Err(Error::invalid("cannot fixup without a previous commit"));
                    }
                    let mut name = fields.next().ok_or_else(|| Error::invalid("missing fixup commit"))?;
                    let mode = if matches!(name, b"-C" | b"-c") {
                        let edit = name == b"-c";
                        name = fields.next().ok_or_else(|| Error::invalid("missing fixup commit"))?;
                        if edit { Mode::EditFixup } else { Mode::Replace }
                    } else {
                        Mode::Fixup
                    };
                    ids.push(Step { id: resolve(name)?, mode });
                }
                Some(b"exec" | b"x" | b"drop" | b"d" | b"update-ref" | b"u") if fields.next().is_some() => {}
                Some(b"noop" | b"break" | b"b" | b"label" | b"l" | b"reset" | b"t") => {}
                Some(b"merge" | b"m") if matches!(fields.next(), Some(b"-C" | b"-c")) => {
                    let id = resolve(fields.next().ok_or_else(|| Error::invalid("missing merge source"))?)?;
                    ids.push(Step { id, mode: Mode::Merge });
                }
                _ => return Err(Error::unsupported("rebase todo command")),
            }
            text.extend_from_slice(line);
            ends.push(text.len());
        }
        Ok((Self { text, ends, completed }, ids, completed))
    }
    pub(super) fn line(&self, index: usize) -> Result<&[u8]> {
        let start = index.checked_sub(1).and_then(|i| self.ends.get(i)).copied().unwrap_or_default();
        let end = *self.ends.get(index).ok_or_else(|| Error::corrupt("missing rebase command"))?;
        self.text
            .get(start..end)
            .and_then(|s| s.rsplit(|b| *b == b'\n').find(|line| !line.is_empty() && !line.starts_with(b"# Ref ")))
            .map(<[u8]>::trim_ascii)
            .ok_or_else(|| Error::corrupt("invalid command range"))
    }
    pub(super) fn has_labels(&self) -> bool {
        // A completed merge does not turn the remaining commands into a
        // graph. Failed attempts can also occur twice in the done file.
        let start = self.completed.checked_sub(1).and_then(|i| self.ends.get(i)).copied().unwrap_or(0);
        self.text.get(start..).unwrap_or_default().split(|b| *b == b'\n').any(|s| {
            matches!(s.split(u8::is_ascii_whitespace).next(), Some(b"label" | b"l" | b"reset" | b"t" | b"merge" | b"m"))
        })
    }
    pub(super) fn edits_merge(&self) -> bool {
        self.text.split(|b| *b == b'\n').any(|s| s.starts_with(b"merge -c ") || s.starts_with(b"m -c "))
    }
    pub(super) fn observed(&self) -> bool {
        self.text.split(|b| *b == b'\n').any(|line| {
            matches!(
                line.split(u8::is_ascii_whitespace).next(),
                Some(b"break" | b"b" | b"exec" | b"x" | b"edit" | b"e" | b"squash" | b"s" | b"reword" | b"r")
            ) || line.starts_with(b"fixup -c ")
                || line.starts_with(b"f -c ")
        })
    }
    pub(super) fn count(&self) -> usize {
        self.ends.len()
    }
    pub(super) fn open<H: HashKind>(
        &self,
        ctx: &Context<'_>,
        branch: &[u8],
        before: Id<H>,
        onto: Id<H>,
        request: &Request<'_>,
        has_autostash: bool,
    ) -> Result<()> {
        if has_autostash {
            self.header(ctx, branch, before, onto, request, |name, bytes| write(ctx, name, bytes))
        } else {
            self.start_at(ctx, branch, before, onto, request, None).map(drop)
        }
    }

    pub(super) fn start<H: HashKind>(
        &self,
        ctx: &Context<'_>,
        branch: &[u8],
        before: Id<H>,
        onto: Id<H>,
        request: &Request<'_>,
    ) -> Result<Opening> {
        self.start_at(ctx, branch, before, onto, request, Some(self.split(0)?.1))
    }

    fn start_at<H: HashKind>(
        &self,
        ctx: &Context<'_>,
        branch: &[u8],
        before: Id<H>,
        onto: Id<H>,
        request: &Request<'_>,
        todo: Option<&[u8]>,
    ) -> Result<Opening> {
        // Do not expose an incomplete journal: even --abort needs orig-head.
        let git_dir = &ctx.repo.layout.git_dir;
        // The inner directory gets the ordinary mode, as if made in place.
        let private = crate::effects::claim::Claimed::create(git_dir)?;
        let draft = private.checkout()?;
        let mut opening = Opening::default();
        self.header(ctx, branch, before, onto, request, |name, bytes| opening.save(draft.path(), name, bytes))?;
        if let Some(todo) = todo {
            opening.save(draft.path(), "git-rebase-todo", todo)?;
        }
        opening.check_at(draft.path())?;
        draft.publish(&git_dir.join("rebase-merge"))?;
        private.release_container();
        Ok(opening)
    }

    // The backup keeps generated branch headings. The executable list does not.
    pub(super) fn strip_headings<H: HashKind>(&mut self) -> Result<()> {
        let (_, todo) = self.split(0)?;
        let rows = todo.split_inclusive(|&b| b == b'\n').filter(|line| !line.starts_with(b"#"));
        let text: Vec<_> = rows.flatten().copied().collect();
        let (next, _, _) = Self::resume::<H>(Vec::new(), &text)?;
        if next.count() != self.count() {
            return Err(Error::corrupt("invalid generated graph command count"));
        }
        *self = next;
        Ok(())
    }

    pub(super) fn backup(&self, ctx: &Context<'_>) -> Result<std::borrow::Cow<'_, [u8]>> {
        let end = self.ends.last().copied().unwrap_or_default();
        if ctx.repo.config.boolean("rebase.abbreviatecommands", false)? {
            let (commands, footer) = self.text.split_at_checked(end).ok_or_else(|| Error::corrupt("invalid backup"))?;
            let mut text = super::edit::editor_verbs(commands);
            let len = text.len();
            text.extend_from_slice(footer);
            return Ok(super::edit::help(ctx, &text, len)?.into_owned().into());
        }
        super::edit::help(ctx, &self.text, end)
    }
    fn header<H: HashKind>(
        &self,
        ctx: &Context<'_>,
        branch: &[u8],
        before: Id<H>,
        onto: Id<H>,
        request: &Request<'_>,
        mut save: impl FnMut(&'static str, &[u8]) -> Result<()>,
    ) -> Result<()> {
        save("head-name", &[branch, b"\n"].concat())?;
        save("orig-head", format!("{before}\n").as_bytes())?;
        save("onto", format!("{onto}\n").as_bytes())?;
        if request.root && request.onto.is_empty() {
            save("squash-onto", format!("{onto}\n").as_bytes())?;
        }
        save("interactive", b"")?;
        save(if request.reschedule { "reschedule-failed-exec" } else { "no-reschedule-failed-exec" }, b"")?;
        if !request.trailers.is_empty() {
            let mut body = request.trailers.join(&b'\n');
            body.push(b'\n');
            save("trailer", &body)?;
        }
        if request.quiet {
            save("quiet", b"")?;
        }
        if request.verbose.is_some() {
            save("verbose", b"")?;
        }
        request.strategy.save(&mut save)?;
        if let Some(auto) = request.rerere_auto {
            save("allow_rerere_autoupdate", if auto { b"--rerere-autoupdate\n" } else { b"--no-rerere-autoupdate\n" })?;
        }
        if request.ignore_date {
            save("ignore_date", b"")?;
        }
        if request.author_date {
            save("cdate_is_adate", b"")?;
        }
        if let Some(key) = &request.signing {
            save("gpg_sign_opt", &[b"-S".as_slice(), key, b"\n"].concat())?;
        }
        if request.signoff {
            save("signoff", b"--signoff\n")?;
        }
        match request.redundant {
            super::Redundant::Drop => save("drop_redundant_commits", b"")?,
            super::Redundant::Keep => save("keep_redundant_commits", b"")?,
            super::Redundant::Stop => (),
        }
        if !request.interactive {
            save("git-rebase-todo.backup", &self.backup(ctx)?)?;
        }
        Ok(())
    }
    pub(super) fn edit<H: HashKind>(
        &self,
        ctx: &Context<'_>,
        objects: &ObjectStore<H>,
        minimum: usize,
        onto: Id<H>,
    ) -> Result<Edited<(Self, Vec<Step<H>>)>> {
        let len = self.ends.last().copied().unwrap_or_default();
        let full = match super::edit::initial(ctx, objects, &self.text, len, minimum)? {
            Edited::Ready(full) => full,
            Edited::Cancelled => return Ok(Edited::Cancelled),
            Edited::Repair => return Ok(Edited::Repair),
        };
        if full.is_empty() {
            eprintln!("error: nothing to do");
            return Ok(Edited::Cancelled);
        }
        // A lone merge of an existing ancestor creates no commit and needs no message.
        let (op, name) = super::edit::word(full.trim_ascii());
        let full = if op == b"merge"
            && !name.iter().any(u8::is_ascii_whitespace)
            && let Ok(side) = crate::ranges::commit(ctx, objects, name)
            && crate::ranges::history(ctx, objects)?.is_ancestor(side, onto)?
        {
            b"noop\n".to_vec()
        } else {
            full
        };
        let (journal, ids, _) = Self::resume(Vec::new(), &full)?;
        Ok(Edited::Ready((journal, ids)))
    }
    pub(super) fn begin(&self, ctx: &Context<'_>) -> Result<()> {
        write(ctx, "end", format!("{}\n", self.count()).as_bytes())
    }
    pub(super) fn split(&self, number: usize) -> Result<(&[u8], &[u8])> {
        let end = self.ends.last().copied().unwrap_or(0);
        let offset = number.checked_sub(1).and_then(|i| self.ends.get(i)).copied().unwrap_or(0);
        let todo = self.text.get(offset..end).ok_or_else(|| Error::corrupt("invalid rebase position"))?;
        let todo = if todo.ends_with(b"\n\n") { todo.strip_suffix(b"\n").unwrap_or(todo) } else { todo };
        Ok((self.text.get(..offset).ok_or_else(|| Error::corrupt("missing rebase history"))?, todo))
    }
    pub(super) fn advance(&self, ctx: &Context<'_>, number: usize) -> Result<state::Publication<&[u8]>> {
        let (done, todo) = self.split(number)?;
        let line = match number.checked_sub(1) {
            Some(pos) => self.line(pos)?,
            None => b"".as_slice(),
        };
        let publication = state::TodoFile::Rebase.prepare(todo, line).publish(ctx)?;
        if let state::Publication::Stopped = publication {
            return Ok(publication);
        }
        if number != 0 {
            write(ctx, "done", done)?;
            write(ctx, "msgnum", format!("{number}\n").as_bytes())?;
        }
        Ok(publication)
    }
    /// A failed checkout or exec already consumed a command in `done`. Put
    /// that same line back at the front of the todo without undoing done.
    pub(super) fn retry(&self, ctx: &Context<'_>, pos: usize) -> Result<crate::ExitStatus> {
        let line = self.line(pos)?;
        // Git sequencer.c:rescheduled_advice.
        eprintln!(
            "hint: Could not execute the todo command\nhint:\nhint:     {}\nhint:\nhint: It has been rescheduled; To edit the command before continuing, please\nhint: edit the todo list first:\nhint:\nhint:     git rebase --edit-todo\nhint:     git rebase --continue",
            String::from_utf8_lossy(line)
        );
        let _ = state::TodoFile::Rebase.prepare(self.split(pos)?.1, ()).publish(ctx)?;
        Ok(crate::ExitStatus::Failure)
    }
    pub(super) fn finish<H: HashKind>(self, ctx: &Context<'_>, saved: Option<super::Receipt<H>>) -> Result<()> {
        let dir = ctx.repo.layout.git_dir.join("rebase-merge");
        match saved {
            Some(receipt) => {
                state::retire_rebase_with(&dir, Some(receipt.id), || super::check_saved(ctx, false, saved))
            }
            None => state::retire_rebase_checked::<H>(&dir, None),
        }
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
        let mut patch = Vec::new();
        // Git's log-tree shows neither a root nor a merge here.
        if fori_history::Commit::<H>::parse(raw)?.parents().count() == 1 {
            LogDiff::parse(ctx, &["-p".into()])?.render(objects, minimum, Some(base), tree, &mut patch)?;
        }
        Ok(Self { author: Self::author(raw), patch })
    }
    pub(super) fn author_script(&self) -> &[u8] {
        &self.author
    }
    pub(super) fn author(raw: &[u8]) -> Vec<u8> {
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
        author
    }
    pub(super) fn amend<H: HashKind>(
        self,
        ctx: &Context<'_>,
        source: Id<H>,
        head: Id<H>,
        text: &[u8],
        stop: Option<(&[u8], &[u8])>,
    ) -> Result<crate::ExitStatus> {
        self.save(ctx, source, text)?;
        write(ctx, "amend", format!("{head}\n").as_bytes())?;
        if let Some((short, subject)) = stop {
            eprintln!("Stopped at {}...  {}", String::from_utf8_lossy(short), String::from_utf8_lossy(subject));
        }
        Self::amend_advice();
        Ok(crate::ExitStatus::Success)
    }
    pub(super) fn amend_advice() {
        // Git sequencer.c:error_with_patch for both edits and failed amendments.
        eprintln!(
            "You can amend the commit now, with\n\n  git commit --amend \n\nOnce you are satisfied with your changes, run\n\n  git rebase --continue"
        );
    }
    pub(super) fn save<H: HashKind>(self, ctx: &Context<'_>, id: Id<H>, text: &[u8]) -> Result<()> {
        write(ctx, "author-script", &self.author)?;
        write(ctx, "patch", &self.patch)?;
        write(ctx, "message", text)?;
        write(ctx, "stopped-sha", format!("{id}\n").as_bytes())
    }
}

// A journal that only its creator may enter would lock out a shared repository.
#[cfg(test)]
#[test]
fn a_stopped_rebase_leaves_a_journal_of_the_usual_mode() -> std::result::Result<(), Box<dyn std::error::Error>> {
    use crate::repack::tests::git;
    use std::os::unix::fs::PermissionsExt;
    let fixture = crate::effects::claim::Claimed::scratch(None)?;
    let root = fixture.path();
    git(root, &["init", "-q", "-b", "main", "--object-format=sha1"]);
    let commit = |text: &str| -> std::io::Result<()> {
        std::fs::write(root.join("file"), text)?;
        git(root, &["add", "file"]);
        git(root, &["commit", "-qm", text]);
        Ok(())
    };
    commit("base")?;
    git(root, &["branch", "topic"]);
    commit("ours")?;
    git(root, &["checkout", "-q", "topic"]);
    commit("theirs")?;
    let args = ["-c", "user.name=Test", "-c", "user.email=t@example.org", "rebase", "--merge", "main"];
    let mut words = vec!["-C".into(), root.as_os_str().to_owned()];
    words.extend(args.map(std::ffi::OsString::from));
    assert_ne!(crate::options::dispatch(&words, &mut std::io::sink())?, crate::ExitStatus::Success);
    std::fs::create_dir(root.join("usual"))?;
    let mode = |name: &str| std::fs::metadata(root.join(name)).map(|meta| meta.permissions().mode() & 0o777);
    assert_eq!(mode(".git/rebase-merge")?, mode("usual")?);
    Ok(())
}
