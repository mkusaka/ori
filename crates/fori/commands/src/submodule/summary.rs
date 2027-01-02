//! Summaries compare gitlinks, not ordinary dirty files inside a child.
use super::children::{Check, Child};
use super::{Selection, foreach, mapping};
use crate::{Context, ExitStatus, output_error, ranges, rev_parse, revision, sparse_checkout, stage};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Reason, Result, Sha1, Sha256};
use fori_history::{Commit, Options};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
};

#[derive(Clone, Copy, PartialEq)]
enum Change {
    Link,
    FromBlob,
    ToBlob,
    Unmerged,
}

struct Summary {
    for_status: bool,
    cached: bool,
    files: bool,
    limit: usize,
}

const USAGE: &str = "usage: git submodule summary [<options>] [<commit>] [--] [<path>]

    --[no-]cached         use the commit stored in the index instead of the submodule HEAD
    --[no-]files          compare the commit in the index with that in the submodule HEAD
    --[no-]for-status     skip submodules with 'ignore_config' value set to 'all'
    -n, --[no-]summary-limit <n>
                          limit the summary size\n\n";

pub(super) fn run(ctx: &mut Context<'_>, args: &[OsString], cached: bool, helper: bool) -> Result<ExitStatus> {
    let mut opts = Summary { for_status: false, cached, files: false, limit: usize::MAX };
    if helper {
        return opts.direct(ctx, args);
    }
    // The script forwards only the final limit and stops at the first operand.
    let mut limit = None;
    let mut paths = args;
    while let Some((arg, rest)) = paths.split_first() {
        match arg.as_bytes() {
            b"--cached" => opts.cached = true,
            b"--files" => opts.files = true,
            b"--for-status" => opts.for_status = true,
            b"-n" | b"--summary-limit" => {
                let Some((value, rest)) = rest.split_first().filter(|(v, _)| !v.is_empty()) else {
                    return super::options::usage();
                };
                limit = Some(("option `summary-limit'", value.as_bytes()));
                paths = rest;
                continue;
            }
            [b'-', b'n', value @ ..] => limit = Some(("switch `n'", value)),
            a if let Some(value) = a.strip_prefix(b"--summary-limit=") => {
                limit = Some(("option `summary-limit'", value))
            }
            b"--" => {
                paths = rest;
                break;
            }
            a if a.starts_with(b"-") => return super::options::usage(),
            _ => break,
        }
        paths = rest;
    }
    if let Some((label, value)) = limit {
        let Some(n) = super::options::integer(label, value) else { return Ok(ExitStatus::Usage) };
        opts.limit = usize::try_from(n).unwrap_or(usize::MAX);
    }
    opts.finish(ctx, paths)
}

impl Summary {
    fn direct(mut self, ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
        use crate::options::{long_option, no_value, short_typo};
        const NAMES: &[&[u8]] = &[b"cached", b"files", b"for-status", b"summary-limit"];
        let mut paths = Vec::new();
        let mut iter = args.iter();
        while let Some(arg) = iter.next() {
            let (label, attached) = match arg.as_bytes() {
                b"--" | b"--end-of-options" => {
                    paths.extend(iter.cloned());
                    break;
                }
                [b'-', b'h', ..] | b"--help" | b"--help-all" => {
                    ctx.out.write_all(USAGE.as_bytes()).map_err(output_error)?;
                    return Ok(ExitStatus::Success);
                }
                [b'-', b'n', value @ ..] => ("switch `n'", (!value.is_empty()).then_some(value)),
                [b'-', b'-', long @ ..] => {
                    let Some((key, on)) = long_option(long, NAMES)? else {
                        eprint!("{USAGE}");
                        return Ok(ExitStatus::Usage);
                    };
                    let value = long.splitn(2, |&b| b == b'=').nth(1);
                    if key == b"summary-limit" && on {
                        ("option `summary-limit'", value)
                    } else {
                        if value.is_some() {
                            return no_value(key, on);
                        }
                        match key {
                            b"cached" => self.cached = on,
                            b"files" => self.files = on,
                            b"for-status" => self.for_status = on,
                            _ => self.limit = 0,
                        }
                        continue;
                    }
                }
                word @ [b'-', flag, ..] => {
                    if !short_typo(word, NAMES) {
                        eprint!("error: unknown switch `{}'\n{USAGE}", char::from(*flag));
                    }
                    return Ok(ExitStatus::Usage);
                }
                _ => {
                    paths.push(arg.clone());
                    continue;
                }
            };
            let Some(value) = attached.or_else(|| iter.next().map(|v| v.as_bytes())) else {
                eprintln!("error: {label} requires a value");
                return Ok(ExitStatus::Usage);
            };
            let Some(n) = super::options::integer(label, value) else { return Ok(ExitStatus::Usage) };
            self.limit = usize::try_from(n).unwrap_or(usize::MAX);
        }
        self.finish(ctx, &paths)
    }

    fn finish(&self, ctx: &mut Context<'_>, paths: &[OsString]) -> Result<ExitStatus> {
        if self.limit == 0 {
            return Ok(ExitStatus::Success);
        }
        match ctx.repo.layout.format {
            Format::Sha1 => self.execute::<Sha1>(ctx, paths),
            Format::Sha256 => self.execute::<Sha256>(ctx, paths),
        }
    }

    fn execute<H: HashKind>(&self, ctx: &mut Context<'_>, mut paths: &[OsString]) -> Result<ExitStatus> {
        let root = ctx.root()?;
        let mut start = revision::head::<H>(&ctx.repo.layout)?.id;
        // The helper tries the first remaining operand as a revision even after `--`.
        if let Some((arg, rest)) = paths.split_first() {
            if arg == "HEAD" {
                paths = rest;
            } else if let Ok(rev) = revision::resolve::<H>(ctx, arg.as_bytes()) {
                start = Some(rev.id);
                paths = rest;
            } else if start.is_none() {
                return Err(Error::invalid("could not fetch a revision for HEAD"));
            }
        }
        if self.cached && self.files {
            return Err(Error::invalid("options '--cached' and '--files' cannot be used together"));
        }
        let (base, _) = sparse_checkout::read_expanded::<H>(ctx)?;
        let cfg = mapping::load(ctx, &base)?;
        let modules = mapping::by_path(&cfg)?;
        let mut selection = Selection::new(ctx, paths)?;
        let mut links = BTreeMap::new();
        let disk = fori_work::checkout::Worktree::open(root, &ctx.repo.config)?;
        for slot in base.index.slots() {
            let e = base.index.entry(slot)?;
            // These entries contribute only staged differences, never a worktree pair.
            if self.cached && e.stage != 0 || e.stage == 0 && (e.flags.skip_worktree || e.flags.assume_valid) {
                continue;
            }
            // A tracked blob may have been replaced by an embedded repository.
            let kind = if e.mode == 0o160000 {
                Change::Link
            } else if !self.cached
                && !e.flags.skip_worktree
                && disk.stat(fori_core::RepoPath::new(e.path)?)?.is_some_and(|f| f.mode & 0o170000 == 0o040000)
            {
                Change::FromBlob
            } else {
                continue;
            };
            if e.stage == 0 {
                links.insert(e.path.to_vec(), (e.id, e.id, kind));
            } else {
                // diff-index stats the first stage. diff-files also compares stage two below.
                links.entry(e.path.to_vec()).or_insert((Id::null(), e.id, Change::Unmerged));
            }
        }
        let store = ctx.objects::<H>()?;
        if !self.files {
            let tree = start.map(|id| revision::tree(&store, id, &mut Vec::new())).transpose()?;
            fori_diff::staged(&stage::Store(&store), tree, &base.index, fori_diff::Intent::Hide, |change| {
                let old = change.before.filter(|i| i.mode == 0o160000);
                let new = change.after.filter(|i| i.mode == 0o160000);
                if change.unmerged && self.cached {
                    // A cached conflict has a tree side but no destination mode, unlike a deletion.
                    if let Some(old) = old {
                        links.insert(change.path.to_vec(), (old.id, Id::null(), Change::Unmerged));
                    }
                    return Ok(());
                }
                if change.unmerged || old.is_none() && new.is_none() {
                    if let Some(link) = links.get_mut(change.path) {
                        link.0 = change.before.map_or_else(Id::null, |i| i.id);
                        link.2 = if old.is_none() && change.before.is_some() { Change::FromBlob } else { Change::Link };
                    } else if let Some(old) = old {
                        links.insert(change.path.to_vec(), (old.id, old.id, Change::Link));
                    }
                    return Ok(());
                }
                let kind = if old.is_none() && change.before.is_some() {
                    Change::FromBlob
                } else if new.is_none() && change.after.is_some() {
                    if self.cached || !links.contains_key(change.path) { Change::ToBlob } else { Change::Link }
                } else {
                    Change::Link
                };
                links.insert(
                    change.path.to_vec(),
                    (change.before.map_or_else(Id::null, |i| i.id), change.after.map_or_else(Id::null, |i| i.id), kind),
                );
                Ok(())
            })?;
        }
        let mut out = Vec::new();
        let mut diagnostics = Vec::new();
        let mut cursor = base.index.cursor();
        for (path, (mut old, index, mut kind)) in links {
            if !selection.selected(&path, true)? {
                continue;
            }
            // diff-index can be index-only for a single path even without --cached.
            let cached = self.cached
                || !self.files
                    && old != index
                    && cursor.get(&path, 0)?.is_some_and(|e| e.flags.skip_worktree || e.flags.assume_valid);
            let file = disk.stat(fori_core::RepoPath::new(&path)?)?;
            let regular = file.is_some_and(|f| f.mode & 0o170000 == 0o100000);
            let dir = root.join(std::ffi::OsStr::from_bytes(&path));
            let display = rev_parse::relative(&ctx.cwd, &dir);
            let unmerged_files = self.files && kind == Change::Unmerged;
            if unmerged_files {
                if let Some(ours) = cursor.get(&path, 2)? {
                    old = ours.id;
                    kind = if ours.mode == 0o160000 { Change::Link } else { Change::FromBlob };
                }
                if kind != Change::Link && !file.is_some_and(|f| f.mode & 0o170000 == 0o040000) {
                    continue;
                }
            }
            if index.is_null() && kind != Change::Unmerged || !cached && file.is_none() {
                if !old.is_null() {
                    out.extend_from_slice(b"* ");
                    out.extend_from_slice(&display);
                    writeln!(out, " {:.7}...0000000:\n", old.hex().as_str()).map_err(output_error)?;
                }
                continue;
            }
            if regular && (kind == Change::FromBlob || old.is_null() || cached && kind != Change::ToBlob) {
                continue;
            }
            if regular || kind == Change::ToBlob && !file.is_some_and(|f| f.mode & 0o170000 == 0o040000) {
                let blob = if cached {
                    index
                } else {
                    let mut data = Vec::new();
                    let gitlink = cursor.get(&path, 0)?.filter(|e| e.mode == 0o160000).map(|e| e.id);
                    let mut cleaner = fori_work::Cleaner::with_blobs(&ctx.repo, &base.index, |id, buf| {
                        // text=auto checks for CRLF in the indexed blob. A gitlink has no such blob.
                        if Some(*id) == gitlink {
                            return Ok(());
                        }
                        store.read(id, buf).map(drop)
                    })?;
                    let Some(stat) = file.filter(|_| regular) else {
                        return Err(Error::unsupported("non-regular submodule replacement"));
                    };
                    // Apply built-in clean conversions without starting external drivers.
                    if let fori_repo::Attribute::Value(driver) = cleaner.attributes(&path, false)?.get(b"filter")
                        && ctx.repo.policies()?.conversion.driver(driver).is_some()
                    {
                        return Err(Error::unsupported("filtered submodule replacement"));
                    }
                    cleaner.read(&path, &stat, &mut data)?;
                    fori_core::hash_object::<H>(ObjectKind::Blob, &data)?
                };
                // The old gitlink's abbreviation is looked up from the
                // child directory; a replacement file prevents that lookup.
                diagnostics.extend_from_slice(b"fatal: exec 'rev-parse': cd to '");
                diagnostics.extend_from_slice(&path);
                diagnostics.extend_from_slice(if file.is_some() {
                    b"' failed: Not a directory\n"
                } else {
                    b"' failed: No such file or directory\n"
                });
                out.extend_from_slice(b"* ");
                out.extend_from_slice(&display);
                writeln!(out, " {:.7}(submodule)->{:.7}(blob):\n", old.hex().as_str(), blob.hex().as_str())
                    .map_err(output_error)?;
                continue;
            }
            let dir = mapping::directory(root, &path)?;
            let name = modules.get(path.as_slice()).map_or(path.as_slice(), |m| m.name);
            let mut show_unmerged = unmerged_files;
            if self.for_status
                && (unmerged_files || kind == Change::Unmerged || kind == Change::Link && !old.is_null())
                && modules.contains_key(path.as_slice())
            {
                let name = std::str::from_utf8(name).map_err(|_| Error::unsupported("non-UTF-8 submodule name"))?;
                let key = format!("submodule.{name}.ignore");
                if ctx.repo.config.get(&key).or_else(|| cfg.get(&key)) == Some(b"all") {
                    // Ignore the unmerged pair, but never suppress a stage-two type change.
                    if kind != Change::FromBlob {
                        continue;
                    }
                    show_unmerged = false;
                }
            }
            if foreach::populated(&ctx.repo, root, &path, name)?.is_none() {
                continue;
            }
            let session = Child::open(&dir, H::FORMAT, &ctx.overrides, Check::GitDir)?;
            let new = if cached { index } else { revision::head::<H>(&session.repo.layout)?.id.unwrap_or(index) };
            let mut sink = io::sink();
            let child = session.context(dir, &mut sink);
            // diff-files emits the unmerged worktree pair before the optional ours pair.
            if show_unmerged {
                self.describe(&child, (Id::null(), new), Change::Link, &display, &mut out, &mut diagnostics)?;
                if old.is_null() {
                    continue;
                }
            }
            // diff-index has already queued a dirty gitlink even if HEAD returned to the tree tip.
            if old != new || !self.files && !cached && index != new {
                self.describe(&child, (old, new), kind, &display, &mut out, &mut diagnostics)?;
            }
        }
        io::stderr().write_all(&diagnostics).map_err(output_error)?;
        ctx.out.write_all(&out).map_err(output_error)?;
        Ok(ExitStatus::Success)
    }

    fn describe<H: HashKind>(
        &self,
        child: &Context<'_>,
        (mut old, mut new): (Id<H>, Id<H>),
        kind: Change,
        path: &[u8],
        out: &mut Vec<u8>,
        diagnostics: &mut Vec<u8>,
    ) -> Result<()> {
        let store = child.objects::<H>()?;
        let width = revision::minimum(&child.repo.config, &store)?;
        let mut missing = Vec::new();
        out.extend_from_slice(b"* ");
        out.extend_from_slice(path);
        let (separator, suffix): (&[u8], &[u8]) = match kind {
            Change::Link | Change::Unmerged => (b"...", b""),
            Change::FromBlob => (b"(blob)->", b"(submodule)"),
            Change::ToBlob => (b"(submodule)->", b"(blob)"),
        };
        let mut data = Vec::new();
        for (sep, id, blob) in
            [(b" ".as_slice(), &mut old, kind == Change::FromBlob), (separator, &mut new, kind == Change::ToBlob)]
        {
            out.extend_from_slice(sep);
            if !id.is_null() && !blob {
                // rev-parse --short <id>^0 uses the peeled tip for both display and traversal.
                match fori_history::peel(&store, *id, fori_history::Peel::Tags, &mut data) {
                    Ok((tip, ObjectKind::Commit)) => {
                        *id = tip;
                        out.extend_from_slice(revision::abbreviated(&store, tip, &tip.hex(), width)?);
                        continue;
                    }
                    Ok((_, actual)) => {
                        writeln!(diagnostics, "error: object {id} is a {}, not a commit", actual.name())
                            .map_err(output_error)?;
                    }
                    Err(e) if matches!(e.reason(), Reason::Missing(_)) => (),
                    Err(e) => return Err(e),
                }
                missing.push(*id);
            }
            out.extend(id.hex().as_bytes().iter().take(7));
        }
        out.extend_from_slice(suffix);
        let source_only = matches!(kind, Change::ToBlob | Change::Unmerged);
        if !missing.is_empty() && source_only {
            out.extend_from_slice(b":\n\n");
            return Ok(());
        }
        if !missing.is_empty() {
            out.extend_from_slice(b":\n  Warn: ");
            out.extend_from_slice(path);
            match missing.as_slice() {
                [id] => writeln!(out, " doesn't contain commit {id}\n"),
                [a, b] => writeln!(out, " doesn't contain commits {a} and {b}\n"),
                _ => return Err(Error::invalid("invalid submodule summary")),
            }
            .map_err(output_error)?;
            return Ok(());
        }
        let mut history = ranges::history(child, &store)?;
        let options = Options { first_parent: true, ..Default::default() };
        let mut left = std::collections::HashSet::new();
        let mut tips = vec![if source_only { old } else { new }];
        let mut bases = Vec::new();
        let mut limit = 1;
        if !old.is_null() && kind == Change::Link {
            bases = history.merge_bases(old, &[new])?;
            tips.insert(0, old);
            limit = self.limit;
            for id in history.excluding(&[old], &bases, options.clone())? {
                if left.len() == limit {
                    break;
                }
                left.insert(id?);
            }
        }
        let mut count = 0usize;
        let utf8 = crate::log::Encoding::parse(b"UTF-8")?;
        let output = crate::log::Encoding::configured(&child.repo.config)?;
        let mut decoded = Vec::new();
        let mut converted = Vec::new();
        let mut subject = Vec::new();
        let mut subjects = Vec::new();
        for id in history.excluding(&tips, &bases, options)? {
            let id = id?;
            if count < limit {
                store.read(&id, &mut data)?;
                // Git formats %s in UTF-8 before converting the rendered line, not the entire body.
                let mut commit = Commit::<H>::parse(&data)?;
                if let Some(source) = commit.encoding() {
                    commit = Commit::<H>::parse(utf8.convert(Some(source), &data, &mut decoded)?)?;
                }
                let marker = if source_only || left.contains(&id) { b'<' } else { b'>' };
                subjects.extend_from_slice(&[b' ', b' ', marker, b' ']);
                subject.clear();
                crate::pretty::commit_subject(commit.message(), &mut subject);
                subjects.extend_from_slice(output.convert(None, &subject, &mut converted)?);
                subjects.push(b'\n');
            }
            count = count.saturating_add(1);
        }
        writeln!(out, " ({count}):").map_err(output_error)?;
        out.extend_from_slice(&subjects);
        out.push(b'\n');
        Ok(())
    }
}
