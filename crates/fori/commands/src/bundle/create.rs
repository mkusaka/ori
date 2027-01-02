use crate::{Context, ExitStatus, output_error, pack_objects, ranges, revision};
use fori_core::{Error, FileMode, Format, HashKind, Id, Lock, ObjectKind, Result};
use fori_history::Commit;
use fori_odb::PackOptions;
use std::{
    collections::HashSet,
    ffi::{OsStr, OsString},
    io::{BufRead, Write},
    os::unix::ffi::{OsStrExt, OsStringExt},
};

struct Selection<H: HashKind> {
    refs: Vec<(Vec<u8>, Id<H>)>,
    tips: Vec<Id<H>>,
    exclude: Vec<Id<H>>,
    filter: Option<Vec<u8>>,
    shown: Option<HashSet<Id<H>>>,
}
impl<H: HashKind> Selection<H> {
    fn add(&mut self, ctx: &Context<'_>, name: &[u8]) -> Result<()> {
        let rev = revision::resolve::<H>(ctx, name)?;
        self.tips.push(rev.id);
        if name == b"@" {
            let head = revision::head::<H>(&ctx.repo.layout)?;
            if head.id != Some(rev.id) {
                return Err(Error::invalid("HEAD changed during bundle preparation"));
            }
            self.refs.push((head.name, rev.id));
        } else if name == b"HEAD" {
            self.refs.push((name.to_vec(), rev.id));
        } else if fori_refs::RefName::new(name).is_ok()
            && let Some(name) = rev.name
        {
            self.refs.push((name, rev.id));
        }
        Ok(())
    }
    fn heads(&mut self, ctx: &Context<'_>, refs: &dyn fori_refs::RefStore<H>) -> Result<()> {
        let mut include = |name: Vec<u8>| -> Result<()> {
            if let Some(id) = refs.resolve(fori_refs::RefName::new(&name)?)?.id {
                self.refs.push((name, id));
                self.tips.push(id);
            }
            Ok(())
        };
        include(b"HEAD".to_vec())?;
        // Git revision.c:--all and worktree.c:other_head_refs. Preserve
        // registration directory order, not worktree list's path ordering.
        let layout = &ctx.repo.layout;
        for dir in crate::fsck::worktrees(layout)? {
            if dir == layout.git_dir {
                continue;
            }
            if dir == layout.common_dir {
                include(b"main-worktree/HEAD".to_vec())?;
            } else if crate::worktree::read(&dir.join("gitdir"))?.is_some_and(|link| !link.is_empty()) {
                let key = dir.file_name().ok_or_else(|| Error::invalid("invalid worktree registration"))?;
                include([b"worktrees/".as_slice(), key.as_bytes(), b"/HEAD"].concat())?;
            }
        }
        Ok(())
    }
    fn parse(ctx: &Context<'_>, args: &[OsString]) -> Result<Option<Self>> {
        let mut result = Self { refs: Vec::new(), tips: Vec::new(), exclude: Vec::new(), filter: None, shown: None };
        let mut options = fori_history::Options::default();
        let mut stdin = false;
        let mut ignore_missing = false;
        let mut negate = false;
        let mut literal = false;
        let explicit = args.iter().any(|arg| arg == "--");
        let mut paths = Vec::new();
        let mut pending = args.iter().cloned().rev().collect::<Vec<_>>();
        while let Some(arg) = pending.pop() {
            let raw = arg.as_bytes();
            if raw == b"--" {
                paths.extend(pending.into_iter().rev());
                break;
            }
            if raw == b"--end-of-options" && !literal {
                literal = true;
                continue;
            }
            if !explicit && crate::rev_parse::implicit_path_at(ctx, raw, true)? {
                crate::rev_parse::verify_paths_at(ctx, pending.iter().rev().map(|s| s.as_bytes()), true)?;
                paths.push(arg);
                paths.extend(pending.into_iter().rev());
                break;
            }
            let failure = |e| {
                if !revision::unresolved_operand(&e) {
                    return e;
                }
                if explicit || raw.starts_with(b"^") {
                    return Error::invalid(format!("bad revision '{}'", arg.to_string_lossy()));
                }
                if ranges::object_path(raw)
                    && let (name, Some(path)) = revision::split_path(raw)
                    && let Err(err) = crate::rev_parse::diagnose::<H>(ctx, name, path, None)
                {
                    return err;
                }
                revision::unknown_argument(raw)
            };
            if literal && raw.starts_with(b"-") {
                if explicit {
                    return Err(Error::invalid(format!("bad revision '{}'", arg.to_string_lossy())));
                }
                crate::rev_parse::verify_paths_at(ctx, std::iter::once(raw), true)?;
            }
            match raw {
                b"--objects" => (),
                b"--not" => negate = !negate,
                b"--all" | b"--branches" | b"--tags" | b"--stdin" if negate => {
                    return Err(Error::unsupported("negated bundle revision option"));
                }
                b"--max-count" | b"--since" => {
                    let value = pending.pop().ok_or_else(|| Error::invalid("missing bundle option value"))?;
                    pending.push(OsString::from_vec([arg.as_bytes(), b"=", value.as_bytes()].concat()));
                }
                raw if let Some(n) = raw.strip_prefix(b"--max-count=") => {
                    options.max_count = Some(revision::number(n)?)
                }
                [b'-', n @ ..] if !n.is_empty() && n.iter().all(u8::is_ascii_digit) => {
                    options.max_count = Some(revision::number(n)?)
                }
                raw if let Some(date) = raw.strip_prefix(b"--since=") => {
                    let date = std::str::from_utf8(date).map_err(|_| Error::invalid("invalid date"))?;
                    let stamp = fori_repo::parse_date(&date.replace('.', " "))
                        .map_err(|_| Error::unsupported("bundle date"))?;
                    options.since = Some(
                        stamp
                            .split_once(' ')
                            .and_then(|(n, _)| n.parse().ok())
                            .ok_or_else(|| Error::invalid("invalid date"))?,
                    );
                }
                raw if let Some(spec) = raw.strip_prefix(b"--filter=") => {
                    if spec.iter().any(|b| b.is_ascii_control()) || result.filter.replace(spec.to_vec()).is_some() {
                        return Err(Error::unsupported("bundle filter combination"));
                    }
                }
                b"--ignore-missing" => ignore_missing = true,
                b"--stdin" => {
                    if stdin {
                        return Err(Error::invalid("--stdin given twice"));
                    }
                    stdin = true;
                    let start = pending.len();
                    for line in std::io::stdin().lock().split(b'\n') {
                        let line = line.map_err(|e| Error::io("read", "stdin", e))?;
                        if line.is_empty() {
                            break;
                        }
                        if line.starts_with(b"-") || line.contains(&0) {
                            return Err(Error::invalid("invalid bundle revision on stdin"));
                        }
                        pending.push(OsString::from_vec(line));
                    }
                    pending[start..].reverse();
                }
                flag @ (b"--all" | b"--branches" | b"--tags") => {
                    let prefix = match flag {
                        b"--branches" => b"refs/heads/".as_slice(),
                        b"--tags" => b"refs/tags/",
                        _ => b"refs/",
                    };
                    let refs = revision::refs::<H>(&ctx.repo.layout)?;
                    ranges::ref_pages(refs.as_ref(), prefix, |page| {
                        for row in page.rows() {
                            result.refs.push((row.name.to_vec(), row.id));
                            result.tips.push(row.id);
                        }
                        Ok(())
                    })?;
                    if flag == b"--all" {
                        result.heads(ctx, refs.as_ref())?;
                    }
                }
                [b'-', ..] => {
                    eprintln!("error: unrecognized argument: {}", arg.to_string_lossy());
                    return Ok(None);
                }
                name if negate && name.windows(2).any(|w| matches!(w, b".." | b"^!")) => {
                    return Err(Error::unsupported("negated bundle range"));
                }
                [b'^', name @ ..] if negate => result.add(ctx, name).map_err(failure)?,
                name if negate || name.starts_with(b"^") => {
                    match revision::resolve::<H>(ctx, name.strip_prefix(b"^").unwrap_or(name)) {
                        Ok(rev) => result.exclude.push(rev.id),
                        Err(e)
                            if ignore_missing
                                && matches!(e.reason(), fori_core::Reason::Invalid(s) if s == "Needed a single revision") =>
                            {}
                        Err(e) => return Err(failure(e)),
                    }
                }
                spec if !ranges::object_path(spec)
                    && let Some(name) = spec.strip_suffix(b"^!").or_else(|| spec.strip_suffix(b"^@")) =>
                {
                    let store = ctx.objects::<H>()?;
                    let tip = ranges::commit(ctx, &store, name).map_err(failure)?;
                    let mut history = ranges::history(ctx, &store)?;
                    let pos = history.position(tip)?;
                    let excludes = spec.ends_with(b"!");
                    if excludes {
                        result.add(ctx, name).map_err(failure)?;
                    }
                    for parent in history.get(pos)?.parents.to_vec() {
                        let id = history.id(parent)?;
                        if excludes {
                            result.exclude.push(id);
                        } else {
                            result.tips.push(id);
                            if name == b"HEAD" {
                                result.refs.push((name.to_vec(), id));
                            } else if let Some(name) = revision::resolve::<H>(ctx, name)?.name {
                                result.refs.push((name, id));
                            }
                        }
                    }
                }
                name if !ranges::object_path(name)
                    && let Some((from, to, symmetric)) = ranges::dots(name) =>
                {
                    let from = if from.is_empty() { b"HEAD" } else { from };
                    let to = if to.is_empty() { b"HEAD" } else { to };
                    if symmetric {
                        let store = ctx.objects::<H>()?;
                        let a = ranges::commit(ctx, &store, from).map_err(failure)?;
                        let b = ranges::commit(ctx, &store, to).map_err(failure)?;
                        result.exclude.extend(ranges::history(ctx, &store)?.merge_bases(a, &[b])?);
                        result.add(ctx, from).map_err(failure)?;
                    } else {
                        result.exclude.push(revision::resolve::<H>(ctx, from).map_err(failure)?.id);
                    }
                    result.add(ctx, to).map_err(failure)?;
                }
                name => result.add(ctx, name).map_err(failure)?,
            }
        }
        if options.max_count.is_some() || options.since.is_some() || !paths.is_empty() {
            result.limit(ctx, options, &paths)?;
        }
        Ok(Some(result))
    }

    fn limit(&mut self, ctx: &Context<'_>, options: fori_history::Options, paths: &[OsString]) -> Result<()> {
        let store = ctx.objects::<H>()?;
        let attribute_index;
        let mut history = ranges::history(ctx, &store)?;
        let mut buf = Vec::new();
        let mut peel = |ids: &[Id<H>]| {
            ids.iter().filter_map(|&id| ranges::peel(&store, id, &mut buf).transpose()).collect::<Result<Vec<_>>>()
        };
        let tips = peel(&self.tips)?;
        let exclude = peel(&self.exclude)?;
        let since = options.since;
        if !paths.is_empty() {
            // Git's bundle walk uses repository-root pathspecs, even when
            // the destination filename is resolved relative to the caller.
            let spec = ctx.repo.config.pathspec(b"", paths)?;
            if spec.needs_attributes() {
                if ctx.repo.layout.worktree.is_none() {
                    return Err(Error::unsupported("bundle attribute pathspec without a worktree"));
                }
                attribute_index = crate::stage::Snapshot::<H>::read_for_lookup(&ctx.repo.layout.index_file)?;
                crate::rev_list::filter_attributes(&mut history, &store, spec.into(), &ctx.repo, &attribute_index)?;
            } else {
                crate::rev_list::filter_paths(&mut history, &store, spec.into());
            }
        }
        let selected = history.excluding(&tips, &exclude, options)?.collect::<Result<Vec<_>>>()?;
        let shown: HashSet<_> = selected.iter().copied().collect();
        // Stop the object walk at the parents just beyond the revision limit.
        for &id in &selected {
            let pos = history.position(id)?;
            for parent in history.get(pos)?.parents.to_vec() {
                let parent = history.id(parent)?;
                if !shown.contains(&parent) {
                    self.exclude.push(parent);
                }
            }
        }
        let mut keep = shown;
        // An unshown commit still seeds packing; an out-of-date tag does not.
        let mut old_tags = HashSet::new();
        for &id in &self.tips {
            match store.header(&id)?.0 {
                ObjectKind::Commit => continue,
                ObjectKind::Tag if let Some(min) = since => {
                    store.read(&id, &mut buf)?;
                    if fori_history::Tag::<H>::parse(&buf)?.time < min {
                        old_tags.insert(id);
                        continue;
                    }
                }
                _ => (),
            }
            keep.insert(id);
        }
        self.refs.retain(|(name, id)| {
            let included = keep.contains(id);
            if !included && !old_tags.contains(id) {
                eprintln!("warning: ref '{}' is excluded by the rev-list options", String::from_utf8_lossy(name));
            }
            included
        });
        self.tips.retain(|id| !old_tags.contains(id));
        self.shown = Some(keep);
        Ok(())
    }
}
pub(super) fn run<H: HashKind>(
    ctx: &mut Context<'_>,
    path: &OsStr,
    args: &[OsString],
    version: Option<u8>,
    progress: bool,
) -> Result<ExitStatus> {
    let format = ctx.repo.layout.format;
    if let Some(flag) = args.first().filter(|arg| arg.as_bytes().starts_with(b"--version=")) {
        eprintln!("error: unrecognized argument: {}", flag.to_string_lossy());
        return Ok(ExitStatus::Failure);
    }
    let Some(selection) = Selection::<H>::parse(ctx, args)? else { return Ok(ExitStatus::Failure) };
    // Git locks the output before it walks anything.
    let lock = (path != "-").then(|| Lock::take(&ctx.cwd.join(path), FileMode::Normal)).transpose()?;
    let version = version.unwrap_or(if format == Format::Sha1 && selection.filter.is_none() { 2 } else { 3 });
    if version == 2 && selection.filter.is_some() {
        return Err(Error::invalid("filtered bundles require version 3"));
    }
    if version == 2 && format != Format::Sha1 {
        return Err(Error::invalid("cannot write a v2 bundle using SHA-256"));
    }
    let store = ctx.objects::<H>()?;
    let mut history = ranges::history(ctx, &store)?;
    let mut seen = HashSet::new();
    // As in Git, a bitmap gives the objects to send without a walk of the
    // excluded history. `seen` is then what is not bundled.
    let selected = match selection.filter {
        None => pack_objects::bitmap_closure(ctx, &store, &mut history, &selection.tips, &selection.exclude, None)?,
        Some(_) => None,
    };
    let mut bases = match selected {
        Some(_) => Vec::new(),
        None => pack_objects::closure(&store, &mut history, &selection.exclude, &mut seen)?,
    };
    let walked = selected.is_none();
    let included: Option<HashSet<_>> = selected.as_ref().map(|ids| ids.iter().copied().collect());
    let mut names = HashSet::new();
    let mut refs = Vec::new();
    for (name, id) in selection.refs {
        if included.as_ref().map_or(seen.contains(&id), |ids| !ids.contains(&id)) || !names.insert(name.clone()) {
            continue;
        }
        refs.extend_from_slice(id.hex().as_bytes());
        refs.push(b' ');
        refs.extend_from_slice(&name);
        refs.push(b'\n');
    }
    if refs.is_empty() {
        return Err(Error::invalid("Refusing to create empty bundle."));
    }
    let ids = match (selected, &selection.filter) {
        (Some(ids), _) => ids,
        (None, Some(filter)) => {
            pack_objects::filtered_closure(ctx, &store, &mut history, &selection.tips, &mut seen, filter)?
        }
        (None, None) => pack_objects::closure(&store, &mut history, &selection.tips, &mut seen)?,
    };
    // Without a walk of the excluded side, its boundary is the parents of
    // bundled commits that are not bundled themselves.
    if let Some(included) = included.filter(|_| !selection.exclude.is_empty()) {
        let mut reader = store.reader();
        let mut buf = Vec::new();
        for id in &ids {
            if reader.header(id)?.0 == ObjectKind::Commit {
                reader.read(id, &mut buf)?;
                bases.extend(Commit::<H>::parse(&buf)?.parents().filter(|parent| !included.contains(parent)));
            }
        }
    }
    let mut header = format!("# v{version} git bundle\n").into_bytes();
    if version == 3 {
        writeln!(header, "@object-format={}", format.name()).map_err(output_error)?;
        if let Some(spec) = selection.filter {
            header.extend_from_slice(b"@filter=");
            header.extend_from_slice(&spec);
            header.push(b'\n');
        }
    }
    if !bases.is_empty() {
        // A cut is a parent of a selected commit, not necessarily the
        // exclusion tip itself (the two sides may have diverged).
        let mut excluded: HashSet<_> = bases.iter().copied().collect();
        let mut reader = store.reader();
        let mut buf = Vec::new();
        let mut cut = Vec::new();
        for id in &ids {
            if selection.shown.as_ref().is_some_and(|shown| !shown.contains(id)) {
                continue;
            }
            if reader.header(id)?.0 == ObjectKind::Commit {
                reader.read(id, &mut buf)?;
                for parent in Commit::<H>::parse(&buf)?.parents() {
                    if excluded.remove(&parent) {
                        cut.push(parent);
                    }
                }
            }
        }
        // Revision walking prepends boundary commits before topological ordering.
        crate::log::boundaries::sort(&store, &mut cut, &HashSet::new(), false)?;
        for id in cut.into_iter().rev() {
            reader.read(&id, &mut buf)?;
            let commit = Commit::<H>::parse(&buf)?;
            let line = commit.message().trim_ascii_start().split(|&b| b == b'\n').next().unwrap_or_default();
            write!(header, "-{id} ").map_err(output_error)?;
            header.extend_from_slice(line);
            header.push(b'\n');
        }
    }
    header.extend_from_slice(&refs);
    header.push(b'\n');
    let storage = ctx.storage()?;
    let packed = store.pack_membership()?;
    let mut reuse = false;
    for id in &ids {
        reuse = packed(id)?;
        if reuse {
            break;
        }
    }
    let opts = PackOptions {
        // A walk found Git's order. Keeping it gives up copying verified runs
        // and stored deltas, so do that only when there are none.
        preserve_order: walked && !reuse,
        thin: true,
        delta_base_offset: true,
        compression: storage.pack_compression,
        threads: storage.pack_threads.unwrap_or(0),
        window: usize::try_from(ctx.repo.config.integer("pack.window", 10)?)
            .map_err(|_| Error::invalid("pack.window"))?,
        depth: usize::try_from(ctx.repo.config.integer("pack.depth", 50)?).map_err(|_| Error::invalid("pack.depth"))?,
        ..Default::default()
    };
    if let Some(mut lock) = lock {
        lock.write_all(&header).map_err(output_error)?;
        // Reused entries arrive one at a time.
        let mut out = std::io::BufWriter::with_capacity(1 << 17, &mut lock);
        store.write_pack(&ids, &bases, &opts, &mut out)?;
        out.flush().map_err(output_error)?;
        drop(out);
        lock.commit()?;
    } else {
        ctx.out.write_all(&header).map_err(output_error)?;
        store.write_pack(&ids, &bases, &opts, &mut ctx.out)?;
    }
    if progress {
        pack_objects::progress("Writing", ids.len());
    }
    Ok(ExitStatus::Success)
}
