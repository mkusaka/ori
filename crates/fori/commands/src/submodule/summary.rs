//! Summaries compare gitlinks, not ordinary dirty files inside a child.
use super::{Selection, foreach, mapping};
use crate::{Context, ExitStatus, output_error, ranges, rev_parse, revision, sparse_checkout, stage};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Reason, Result, Sha1, Sha256};
use fori_history::{Commit, Options};
use fori_repo::Repository;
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
}

struct Summary {
    for_status: bool,
    cached: bool,
    files: bool,
    limit: usize,
}

pub(super) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = Summary { for_status: false, cached: false, files: false, limit: usize::MAX };
    let mut iter = args.iter();
    let mut paths = Vec::new();
    let mut literal = false;
    while let Some(arg) = iter.next() {
        match arg.as_bytes() {
            b"--" => {
                literal = paths.is_empty();
                paths.extend(iter.cloned());
                break;
            }
            b"--cached" => opts.cached = true,
            b"--files" => opts.files = true,
            b"--for-status" => opts.for_status = true,
            a if a.starts_with(b"-n") || a == b"--summary-limit" || a.starts_with(b"--summary-limit=") => {
                let value = a
                    .strip_prefix(b"-n")
                    .filter(|s| !s.is_empty())
                    .or_else(|| a.strip_prefix(b"--summary-limit="))
                    .or_else(|| iter.next().map(|s| s.as_bytes()));
                let Some(n) = value.and_then(|v| std::str::from_utf8(v).ok()?.parse::<i32>().ok()) else {
                    return Ok(ExitStatus::Usage);
                };
                opts.limit = usize::try_from(n).unwrap_or(usize::MAX);
            }
            a if a.starts_with(b"-") => return Err(Error::unsupported("submodule summary option")),
            _ => paths.push(arg.clone()),
        }
    }
    if opts.limit == 0 {
        return Ok(ExitStatus::Success);
    }
    if opts.cached && opts.files {
        return Err(Error::invalid("options '--cached' and '--files' cannot be used together"));
    }
    match ctx.repo.layout.format {
        Format::Sha1 => opts.execute::<Sha1>(ctx, &paths, literal),
        Format::Sha256 => opts.execute::<Sha256>(ctx, &paths, literal),
    }
}

impl Summary {
    fn execute<H: HashKind>(&self, ctx: &mut Context<'_>, mut paths: &[OsString], literal: bool) -> Result<ExitStatus> {
        let root = ctx.root()?;
        let (base, _) = sparse_checkout::read_expanded::<H>(ctx)?;
        let cfg = mapping::load(ctx, &base)?;
        let modules = mapping::by_path(&cfg)?;
        let mut start = revision::head::<H>(&ctx.repo.layout)?.id;
        if !literal && let Some((arg, rest)) = paths.split_first() {
            if arg == "HEAD" {
                paths = rest;
            } else if let Ok(rev) = revision::resolve::<H>(ctx, arg.as_bytes()) {
                start = Some(rev.id);
                paths = rest;
            }
        }
        let mut selection = Selection::new(ctx, paths)?;
        let mut links = BTreeMap::new();
        let disk = fori_work::checkout::Worktree::open(root, &ctx.repo.config)?;
        for slot in base.index.slots() {
            let e = base.index.entry(slot)?;
            if e.mode != 0o160000 {
                // A tracked blob may have been replaced by an embedded repository.
                if !self.cached
                    && !e.flags.skip_worktree
                    && disk.stat(fori_core::RepoPath::new(e.path)?)?.is_some_and(|f| f.mode & 0o170000 == 0o040000)
                {
                    links.insert(e.path.to_vec(), (e.id, e.id, Change::FromBlob));
                }
                continue;
            }
            if e.stage != 0 {
                return Err(Error::unsupported("summary with unmerged gitlink"));
            }
            links.insert(e.path.to_vec(), (e.id, e.id, Change::Link));
        }
        if !self.files {
            let store = ctx.objects::<H>()?;
            let tree = start.map(|id| revision::tree(&store, id, &mut Vec::new())).transpose()?;
            fori_diff::staged(&stage::Store(&store), tree, &base.index, fori_diff::Intent::Hide, |change| {
                let old = change.before.filter(|i| i.mode == 0o160000);
                let new = change.after.filter(|i| i.mode == 0o160000);
                if old.is_none() && new.is_none() {
                    if let Some(link) = links.get_mut(change.path) {
                        link.0 = change.before.map_or_else(Id::null, |i| i.id);
                        link.2 = if change.before.is_some() { Change::FromBlob } else { Change::Link };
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
        for (path, (old, index, kind)) in links {
            if !selection.selected(&path)? {
                continue;
            }
            let file = disk.stat(fori_core::RepoPath::new(&path)?)?;
            if kind == Change::ToBlob && !file.is_some_and(|f| f.mode & 0o170000 == 0o040000) {
                if !self.cached {
                    let mut data = Vec::new();
                    let mut cleaner = fori_work::Cleaner::new(&ctx.repo, &base.index)?;
                    if !file.is_some_and(|f| f.mode & 0o170000 == 0o100000)
                        || cleaner.would_convert(&path)?
                        || !cleaner.read_raw(&path, &mut data)?
                        || fori_core::hash_object::<H>(ObjectKind::Blob, &data)? != index
                    {
                        return Err(Error::unsupported("submodule summary with modified replacement blob"));
                    }
                }
                // The old gitlink's abbreviation is looked up from the
                // child directory; a replacement file prevents that lookup.
                diagnostics.extend_from_slice(b"fatal: exec 'rev-parse': cd to '");
                diagnostics.extend_from_slice(&path);
                diagnostics.extend_from_slice(if file.is_some() {
                    b"' failed: Not a directory\n"
                } else {
                    b"' failed: No such file or directory\n"
                });
                let dir = root.join(std::ffi::OsStr::from_bytes(&path));
                out.extend_from_slice(b"* ");
                out.extend_from_slice(&rev_parse::relative(&ctx.cwd, &dir));
                writeln!(out, " {:.7}(submodule)->{:.7}(blob):\n", old.hex().as_str(), index.hex().as_str())
                    .map_err(output_error)?;
                continue;
            }
            let dir = mapping::directory(root, &path)?;
            let display = rev_parse::relative(&ctx.cwd, &dir);
            if index.is_null() || (!self.cached && !dir.exists()) {
                if !old.is_null() {
                    out.extend_from_slice(b"* ");
                    out.extend_from_slice(&display);
                    writeln!(out, " {:.7}...0000000:\n", old.hex().as_str()).map_err(output_error)?;
                }
                continue;
            }
            let name = modules.get(path.as_slice()).map_or(path.as_slice(), |m| m.name);
            if self.for_status && kind == Change::Link && !old.is_null() && modules.contains_key(path.as_slice()) {
                let name = std::str::from_utf8(name).map_err(|_| Error::unsupported("non-UTF-8 submodule name"))?;
                let key = format!("submodule.{name}.ignore");
                if ctx.repo.config.get(&key).or_else(|| cfg.get(&key)) == Some(b"all") {
                    continue;
                }
            }
            if foreach::populated(&ctx.repo, root, &path, name)?.is_none() {
                continue;
            }
            let repo = Repository::discover_child(&dir, &ctx.overrides)?;
            if repo.layout.format != H::FORMAT
                || repo.layout.worktree.as_ref() != Some(&dir)
                || Repository::resolve_child_git_dir(&dir)?.as_ref() != Some(&repo.layout.git_dir)
            {
                return Err(Error::invalid("unexpected submodule repository"));
            }
            let new = if self.cached { index } else { revision::head::<H>(&repo.layout)?.id.unwrap_or(index) };
            if old == new {
                continue;
            }
            let mut sink = io::sink();
            let child = Context {
                repo,
                cwd: dir,
                out: &mut sink,
                overrides: ctx.overrides.clone(),
                optional_locks: false,
                git_dir: None,
                storage: Default::default(),
                author_env: None,
                paging: false,
            };
            self.describe(&child, old, new, kind, &display, &mut out)?;
        }
        io::stderr().write_all(&diagnostics).map_err(output_error)?;
        ctx.out.write_all(&out).map_err(output_error)?;
        Ok(ExitStatus::Success)
    }

    fn describe<H: HashKind>(
        &self,
        child: &Context<'_>,
        old: Id<H>,
        new: Id<H>,
        kind: Change,
        path: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<()> {
        let store = child.objects::<H>()?;
        let width = revision::minimum(&child.repo.config, &store)?;
        let mut missing = Vec::new();
        out.extend_from_slice(b"* ");
        out.extend_from_slice(path);
        let (separator, suffix): (&[u8], &[u8]) = match kind {
            Change::Link => (b"...", b""),
            Change::FromBlob => (b"(blob)->", b"(submodule)"),
            Change::ToBlob => (b"(submodule)->", b"(blob)"),
        };
        for (sep, id, blob) in
            [(b" ".as_slice(), old, kind == Change::FromBlob), (separator, new, kind == Change::ToBlob)]
        {
            out.extend_from_slice(sep);
            let hex = id.hex();
            if !id.is_null() && !blob {
                match store.header(&id) {
                    Ok((ObjectKind::Commit, _)) => {
                        out.extend_from_slice(revision::abbreviated(&store, id, &hex, width)?);
                        continue;
                    }
                    Ok(_) => return Err(Error::unsupported("non-commit gitlink")),
                    Err(e) if matches!(e.reason(), Reason::Missing(_)) => missing.push(id),
                    Err(e) => return Err(e),
                }
            }
            out.extend(hex.as_bytes().iter().take(7));
        }
        out.extend_from_slice(suffix);
        if !missing.is_empty() && kind == Change::ToBlob {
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
        let mut tips = vec![if kind == Change::ToBlob { old } else { new }];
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
        let mut data = Vec::new();
        let mut subjects = Vec::new();
        for id in history.excluding(&tips, &bases, options)? {
            let id = id?;
            if count < limit {
                store.read(&id, &mut data)?;
                let commit = Commit::<H>::parse(&data)?;
                if commit.encoding().is_some() {
                    return Err(Error::unsupported("encoded submodule summary"));
                }
                let marker = if kind == Change::ToBlob || left.contains(&id) { b'<' } else { b'>' };
                subjects.extend_from_slice(&[b' ', b' ', marker, b' ']);
                let mut first = true;
                for line in commit.message().split(|b| *b == b'\n').map(<[u8]>::trim_ascii_end) {
                    if line.is_empty() {
                        if first {
                            continue;
                        }
                        break;
                    }
                    if !first {
                        subjects.push(b' ');
                    }
                    first = false;
                    subjects.extend_from_slice(line);
                }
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
