use super::{Options, Record, quoted};
use crate::{Context, output_error, revision};
use fori_core::{Error, HashKind, Result};
use fori_odb::ObjectStore;
use fori_refs::{RefName, Resolved};
use fori_work::Untracked;
use std::io::{self, Write};

pub(super) struct Comments<'a> {
    pub(super) out: &'a mut dyn Write,
    pub(super) prefix: Vec<u8>,
    pub(super) start: bool,
}

impl Write for Comments<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        for line in data.split_inclusive(|&b| b == b'\n') {
            if self.start {
                self.out.write_all(&self.prefix)?;
                if !matches!(line.first(), Some(b'\n' | b'\t')) {
                    self.out.write_all(b" ")?;
                }
            }
            self.out.write_all(line)?;
            self.start = line.ends_with(b"\n");
        }
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

pub(super) fn heading<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    opts: &Options,
    head: &Resolved<H>,
    out: &mut Vec<u8>,
) -> Result<()> {
    let Some(name) = head.name.strip_prefix(b"refs/heads/") else {
        let label = if let Some(id) = head.id {
            let refs = revision::refs::<H>(&ctx.repo.layout)?;
            crate::branch::detached(ctx, &*refs, store, id)?
        } else {
            Vec::new()
        };
        if let Some(text) = label.strip_prefix(b"(").and_then(|s| s.strip_suffix(b")"))
            && text.starts_with(b"HEAD detached ")
        {
            out.extend_from_slice(text);
        } else {
            out.extend_from_slice(b"Not currently on any branch.");
        }
        out.push(b'\n');
        return Ok(());
    };
    out.extend_from_slice(b"On branch ");
    out.extend_from_slice(name);
    out.push(b'\n');
    let Some(tip) = head.id else {
        out.extend_from_slice(if opts.preview { b"\nInitial commit\n\n" } else { b"\nNo commits yet\n\n" });
        return Ok(());
    };
    let start = out.len();
    tracking(ctx, store, name, tip, opts.ahead_behind, opts.preview, out)?;
    if out.len() != start {
        out.push(b'\n');
    }
    Ok(())
}

/// Common status and checkout tracking block, without a trailing blank line.
pub(crate) fn tracking<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    name: &[u8],
    tip: fori_core::Id<H>,
    ahead_behind: bool,
    preview: bool,
    out: &mut Vec<u8>,
) -> Result<()> {
    let config = &ctx.repo.config;
    let upstream = crate::for_each_ref::tracking::read(config)?
        .into_iter()
        .find(|t| t.branch == name && !t.target.is_empty())
        .map(|t| t.target);
    let comparisons = config.get("status.comparebranches");
    if upstream.is_none() && comparisons.is_none() {
        return Ok(());
    }
    let hints = super::advice(config, "advice.statushints")?;
    let start = out.len();
    let mapped = revision::push::destination(config, name).ok();
    let push = mapped.as_ref().map(|(_, target)| target.as_slice());
    let mut seen = [false; 2];
    for word in comparisons.unwrap_or(b"@{upstream}").split(|&b| b == b' ').filter(|w| !w.is_empty()) {
        let target = if word.eq_ignore_ascii_case(b"@{upstream}") {
            upstream.as_deref()
        } else if word.eq_ignore_ascii_case(b"@{push}") {
            push
        } else {
            let _ = writeln!(
                io::stderr().lock(),
                "warning: ignoring value '{}' for status.compareBranches, only @{{upstream}} and @{{push}} are supported",
                String::from_utf8_lossy(word)
            );
            continue;
        };
        let Some(target) = target else {
            continue;
        };
        let is_upstream = Some(target) == upstream.as_deref();
        let is_push = Some(target) == push || (is_upstream && push.is_none());
        let slot = usize::from(!is_upstream);
        if std::mem::replace(&mut seen[slot], true) {
            continue;
        }
        let short = target
            .strip_prefix(b"refs/heads/")
            .or_else(|| target.strip_prefix(b"refs/remotes/"))
            .or_else(|| target.strip_prefix(b"refs/"))
            .unwrap_or(target);
        let upstream = revision::refs::<H>(&ctx.repo.layout)?.resolve(RefName::new(target)?)?.id;
        let short = String::from_utf8_lossy(short);
        let mut hint = "";
        if upstream.is_none() && !is_upstream {
            continue;
        }
        if out.len() != start {
            out.push(b'\n');
        }
        let result = match upstream {
            None => {
                hint = "  (use \"git branch --unset-upstream\" to fixup)\n";
                writeln!(out, "Your branch is based on '{short}', but the upstream is gone.")
            }
            Some(id) if id == tip => writeln!(out, "Your branch is up to date with '{short}'."),
            Some(_) if !ahead_behind => {
                if is_push {
                    hint = "  (use \"git status --ahead-behind\" for details)\n";
                }
                writeln!(out, "Your branch and '{short}' refer to different commits.")
            }
            Some(id) => {
                let counts = crate::ranges::history(ctx, store)?.ahead_behind(tip, id)?;
                hint = match (counts.ahead, counts.behind) {
                    (_, 0) if is_push => "  (use \"git push\" to publish your local commits)\n",
                    (0, _) if is_upstream => "  (use \"git pull\" to update your local branch)\n",
                    (a, b) if a != 0 && b != 0 && is_upstream && !preview => {
                        "  (use \"git pull\" if you want to integrate the remote branch with yours)\n"
                    }
                    _ => "",
                };
                match (counts.ahead, counts.behind) {
                    (n, 0) => writeln!(
                        out,
                        "Your branch is ahead of '{short}' by {n} commit{}.",
                        if n == 1 { "" } else { "s" }
                    ),
                    (0, n) => {
                        writeln!(
                            out,
                            "Your branch is behind '{short}' by {n} commit{}, and can be fast-forwarded.",
                            if n == 1 { "" } else { "s" }
                        )
                        .map_err(output_error)?;
                        if hints
                            && !is_upstream
                            && let Some((remote, _)) = &mapped
                            && let Some(branch) = target
                                .strip_prefix(b"refs/remotes/")
                                .and_then(|s| s.strip_prefix(*remote))
                                .and_then(|s| s.strip_prefix(b"/"))
                        {
                            writeln!(
                                out,
                                "  (use \"git pull {} {}\" to update your local branch)",
                                String::from_utf8_lossy(remote),
                                String::from_utf8_lossy(branch)
                            )
                            .map_err(output_error)?;
                        }
                        Ok(())
                    }
                    (a, b) => writeln!(
                        out,
                        "Your branch and '{short}' have diverged,\nand have {a} and {b} different commits each, respectively."
                    ),
                }
            }
        };
        result.map_err(output_error)?;
        if hints {
            out.extend_from_slice(hint.as_bytes());
        }
    }
    Ok(())
}

fn label(status: u8) -> &'static [u8] {
    match status {
        b'A' => b"new file:   ",
        b'D' => b"deleted:    ",
        b'T' => b"typechange: ",
        b'R' => b"renamed:    ",
        b'C' => b"copied:     ",
        _ => b"modified:   ",
    }
}

fn conflict<H: HashKind>(stages: &[fori_diff::Item<H>; 3]) -> &'static [u8] {
    let [base, ours, theirs] = stages;
    match (base.mode != 0, ours.mode != 0, theirs.mode != 0) {
        (true, false, false) => b"both deleted:    ",
        (false, true, false) => b"added by us:     ",
        (true, true, false) => b"deleted by them: ",
        (false, false, true) => b"added by them:   ",
        (true, false, true) => b"deleted by us:   ",
        (false, true, true) => b"both added:      ",
        _ => b"both modified:   ",
    }
}

pub(super) fn display<H: HashKind>(
    out: &mut dyn Write,
    opts: &Options,
    scan: &super::Listing<'_>,
    records: &[Record<H>],
    names: &[u8],
    initial: bool,
    stash: usize,
) -> Result<()> {
    let mut buf = Vec::new();
    let mut scratch = Vec::new();
    let staged = records.iter().any(|r| r.x != b'.' && r.stages.is_none())
        || opts.progress.merging() && records.iter().all(|r| r.stages.is_none());
    let dirty = records.iter().any(|r| r.y != b'.' || r.stages.is_some());
    let get = |range| names.get(range).ok_or_else(|| Error::corrupt("status path"));
    for section in *b"XUY" {
        let mut first = true;
        let colour = match section {
            b'X' => opts.colours.slot("added", b"\x1b[32m"),
            b'U' => opts.colours.slot("unmerged", b"\x1b[31m"),
            _ => opts.colours.slot("changed", b"\x1b[31m"),
        };
        for r in records {
            let status = match section {
                b'X' if r.stages.is_none() => r.x,
                b'U' if r.stages.is_some() => b'U',
                b'Y' if r.stages.is_none() => r.y,
                _ => continue,
            };
            if status == b'.' {
                continue;
            }
            buf.clear();
            if first {
                first = false;
                buf.extend_from_slice(match section {
                    b'X' => b"Changes to be committed:\n",
                    b'U' => b"Unmerged paths:\n",
                    _ => b"Changes not staged for commit:\n",
                });
                if opts.hints {
                    if section != b'Y' && !opts.progress.suppress_unstage() {
                        buf.extend_from_slice(if initial {
                            b"  (use \"git rm --cached <file>...\" to unstage)\n"
                        } else if opts.amend {
                            b"  (use \"git restore --source=HEAD^1 --staged <file>...\" to unstage)\n"
                        } else {
                            b"  (use \"git restore --staged <file>...\" to unstage)\n"
                        });
                    }
                    if section == b'Y' {
                        let add = if records.iter().any(|r| r.y == b'D') { "add/rm" } else { "add" };
                        writeln!(buf, "  (use \"git {add} <file>...\" to update what will be committed)")
                            .map_err(output_error)?;
                        buf.extend_from_slice(
                            b"  (use \"git restore <file>...\" to discard changes in working directory)\n",
                        );
                        if records.iter().any(|r| matches!(r.sub, [b'S', _, b'M', _] | [b'S', _, _, b'U'])) {
                            buf.extend_from_slice(
                                b"  (commit or discard the untracked or modified content in submodules)\n",
                            );
                        }
                    } else if section == b'U' {
                        let (mut add, mut remove) = (false, false);
                        for [base, ours, theirs] in records.iter().filter_map(|r| r.stages.as_ref()) {
                            add |= ours.mode != 0 || theirs.mode != 0;
                            remove |= base.mode != 0 && (ours.mode == 0 || theirs.mode == 0);
                        }
                        buf.extend_from_slice(match (add, remove) {
                            (true, true) => b"  (use \"git add/rm <file>...\" as appropriate to mark resolution)\n",
                            (false, true) => b"  (use \"git rm <file>...\" to mark resolution)\n",
                            _ => b"  (use \"git add <file>...\" to mark resolution)\n",
                        });
                    }
                }
            }
            buf.push(b'\t');
            buf.extend_from_slice(colour);
            buf.extend_from_slice(r.stages.as_ref().map_or_else(|| label(status), conflict));
            if let Some((from, kind, _)) = &r.rename
                && status == *kind
            {
                quoted(&mut buf, opts, get(from.clone())?, &mut scratch);
                buf.extend_from_slice(b" -> ");
            }
            quoted(&mut buf, opts, get(r.name.clone())?, &mut scratch);
            if !colour.is_empty() {
                buf.extend_from_slice(opts.colours.reset());
            }
            if section == b'Y'
                && let [b'S', commit, modified, untracked] = r.sub
            {
                let mut sep = " (";
                for (flag, text) in
                    [(commit, "new commits"), (modified, "modified content"), (untracked, "untracked content")]
                {
                    if flag != b'.' {
                        write!(buf, "{sep}{text}").map_err(output_error)?;
                        sep = ", ";
                    }
                }
                if sep == ", " {
                    buf.push(b')');
                }
            }
            buf.push(b'\n');
            out.write_all(&buf).map_err(output_error)?;
        }
        if !first {
            out.write_all(b"\n").map_err(output_error)?;
        }
    }
    out.write_all(&scan.summaries).map_err(output_error)?;
    let untracked = scan.names().next().is_some();
    if untracked {
        out.write_all(b"Untracked files:\n").map_err(output_error)?;
        if opts.hints {
            out.write_all(b"  (use \"git add <file>...\" to include in what will be committed)\n")
                .map_err(output_error)?;
        }
        let colour = opts.colours.slot("untracked", b"\x1b[31m");
        opts.columns.list(out, opts, colour, scan.names())?;
        out.write_all(b"\n").map_err(output_error)?;
    }
    if !scan.ignored.is_empty() {
        out.write_all(b"Ignored files:\n").map_err(output_error)?;
        if opts.hints {
            out.write_all(b"  (use \"git add -f <file>...\" to include in what will be committed)\n")
                .map_err(output_error)?;
        }
        let colour = opts.colours.slot("ignored", b"\x1b[31m");
        opts.columns.list(out, opts, colour, scan.ignored.iter().copied())?;
        out.write_all(b"\n").map_err(output_error)?;
    }
    if scan.elapsed > 2000 {
        // Git wt-status.c:wt_longstatus_print.
        let suffix =
            if scan.monitored { ",\nbut the results were cached, and subsequent runs may be faster." } else { "." };
        write!(out,"\nIt took {:.2} seconds to enumerate untracked files{suffix}\nSee 'git help status' for information on how to improve this.\n\n",scan.elapsed as f64/1000.0).map_err(output_error)?;
    }
    out.write_all(&scan.patch).map_err(output_error)?;
    let summary: &[u8] = match (staged, dirty, untracked, initial, opts.untracked) {
        (true, _, _, _, Untracked::No) if opts.hints => {
            b"Untracked files not listed (use -u option to show untracked files)\n"
        }
        (true, _, _, _, Untracked::No) => b"Untracked files not listed\n",
        (true, ..) => b"",
        _ if opts.amend => b"No changes\n",
        _ if opts.draft => b"",
        (_, true, ..) if opts.hints => b"no changes added to commit (use \"git add\" and/or \"git commit -a\")\n",
        (_, true, ..) => b"no changes added to commit\n",
        (_, _, true, ..) if !opts.hints => b"nothing added to commit but untracked files present\n",
        (_, _, true, ..) => b"nothing added to commit but untracked files present (use \"git add\" to track)\n",
        (_, _, _, true, _) | (_, _, _, _, Untracked::No) if !opts.hints => b"nothing to commit\n",
        (_, _, _, true, _) => b"nothing to commit (create/copy files and use \"git add\" to track)\n",
        (_, _, _, _, Untracked::No) => b"nothing to commit (use -u to show untracked files)\n",
        _ => b"nothing to commit, working tree clean\n",
    };
    out.write_all(summary).map_err(output_error)?;
    if stash > 0 {
        writeln!(out, "Your stash currently has {stash} {}", if stash == 1 { "entry" } else { "entries" })
            .map_err(output_error)?;
    }
    Ok(())
}
