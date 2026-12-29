//! Quiet full-connectivity walks start at arbitrary objects, not just commits.
//! The boundary consists of previously advertised refs. Never follow gitlinks.
use crate::{Context, ExitStatus, ranges, revision};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_history::{Commit, Tag};
use fori_refs::RefStore;
use std::{collections::HashSet, ffi::OsString, io::BufRead, os::unix::ffi::OsStrExt};

fn collect<H: HashKind>(refs: &dyn RefStore<H>, rules: &[&[u8]], ids: &mut Vec<Id<H>>) -> Result<()> {
    ranges::ref_pages(refs, b"refs/", |page| {
        ids.extend(
            page.rows()
                .filter(|row| !ranges::groups::hidden(row.name, Some(row.name), rules.iter().copied()))
                .map(|row| row.id),
        );
        Ok(())
    })
}

pub(crate) fn alternate_refs<H: HashKind>(
    ctx: &Context<'_>,
    store: &fori_odb::ObjectStore<H>,
    target: &mut Vec<Id<H>>,
) -> Result<()> {
    let config = &ctx.repo.config;
    for key in ["core.alternateRefsCommand", "core.alternateRefsPrefixes"] {
        if config.raw(&key.to_ascii_lowercase()) == Some(None) {
            return Err(Error::invalid(format!("missing value for '{key}'")));
        }
    }
    let prefixes = config.get("core.alternaterefsprefixes").unwrap_or_default();
    let mut dirs = store.dirs().skip(1).peekable();
    if dirs.peek().is_none() {
        return Ok(());
    }
    let common =
        ctx.repo.layout.common_dir.canonicalize().map_err(|e| Error::io("resolve", &ctx.repo.layout.common_dir, e))?;
    for dir in dirs {
        let Ok(path) = dir.canonicalize() else { continue };
        let Some(base) = path.parent().filter(|p| path.ends_with("objects") && p.join("refs").is_dir()) else {
            continue;
        };
        // A shallow or grafted alternate cannot vouch for physical ancestry.
        if base == common || ["shallow", "info/grafts"].iter().any(|name| base.join(name).try_exists().unwrap_or(true))
        {
            continue;
        }
        if let Some(script) = config.get("core.alternaterefscommand") {
            // Git odb.c: pass the alternate as data, outside the calling repository's environment.
            use std::{
                ffi::OsStr,
                process::{Command, Stdio},
            };
            let root = ctx.repo.layout.worktree.as_ref().unwrap_or(&ctx.repo.layout.git_dir);
            let mut cmd = Command::new("/bin/sh");
            let mut line = OsString::from(OsStr::from_bytes(script));
            line.push(" \"$@\"");
            cmd.current_dir(root).arg("-c").arg(line).arg(OsStr::from_bytes(script)).arg(base).stderr(Stdio::inherit());
            for key in crate::rev_parse::LOCAL_ENV.split(|&b| b == b'\n').filter(|s| !s.is_empty()) {
                cmd.env_remove(OsStr::from_bytes(key));
            }
            let output =
                fori_core::child::output(&mut cmd).map_err(|e| Error::io("enumerate alternate refs", root, e))?;
            for line in output.stdout.split_inclusive(|&b| b == b'\n') {
                let line = line.strip_suffix(b"\n").unwrap_or(line);
                let Some(id) = Id::<H>::from_hex(line) else {
                    eprintln!("warning: invalid line while parsing alternate refs: {}", String::from_utf8_lossy(line));
                    break;
                };
                target.push(id);
            }
            continue;
        }
        if prefixes.iter().any(|b| b"*?[".contains(b)) {
            return Err(Error::unsupported("custom alternate ref enumeration"));
        }
        let refs: Box<dyn RefStore<H>> = if base.join("reftable").is_dir() {
            Box::new(fori_refs::Reftable::with_common_dir(base, base))
        } else {
            Box::new(fori_refs::Files::new(base, base))
        };
        ranges::ref_pages(&*refs, b"refs/", |page| {
            for row in page.rows() {
                if prefixes.trim_ascii().is_empty()
                    || prefixes.split(u8::is_ascii_whitespace).any(|prefix| {
                        !prefix.is_empty()
                            && row
                                .name
                                .strip_prefix(prefix)
                                .is_some_and(|rest| rest.is_empty() || rest.starts_with(b"/") || prefix.ends_with(b"/"))
                    })
                {
                    target.push(row.id);
                }
            }
            Ok(())
        })?;
    }
    Ok(())
}

/// The incoming pack is verified independently. For a configured incremental
/// fetch, also walk the installed tips against the pre-update ref boundary
/// before the fetch can publish them. Never treat a promised object as local.
pub(crate) struct FetchCheck<H: HashKind> {
    boundary: Vec<Id<H>>,
    cutoff: usize,
}

impl<H: HashKind> FetchCheck<H> {
    pub(crate) fn prepare(ctx: &Context<'_>, refs: &dyn RefStore<H>) -> Result<Option<Self>> {
        let config = &ctx.repo.config;
        let Some(value) = config.get("transfer.connectivitycheck") else { return Ok(None) };
        if value.eq_ignore_ascii_case(b"full") {
            return Ok(None);
        }
        let cutoff = if value.eq_ignore_ascii_case(b"incremental") {
            usize::MAX
        } else if value.eq_ignore_ascii_case(b"auto") {
            1000
        } else if let Some((prefix, number)) = value.split_at_checked(5)
            && prefix.eq_ignore_ascii_case(b"auto=")
            && let Ok(limit) = fori_repo::config_integer(number)
            && let Ok(limit) = usize::try_from(limit)
        {
            limit
        } else {
            eprintln!(
                "warning: unknown transfer.connectivityCheck algorithm '{}', using 'full'",
                String::from_utf8_lossy(value)
            );
            return Ok(None);
        };
        if crate::fsck::has_promisor(ctx)? {
            return Ok(None);
        }
        let rules: Vec<_> = config
            .entries()
            .filter_map(|(_, key, value)| {
                matches!(key, b"transfer.hiderefs" | b"fetch.hiderefs").then_some(value).flatten()
            })
            .collect();
        let mut boundary = Vec::new();
        collect(refs, &rules, &mut boundary)?;
        boundary.extend(revision::head::<H>(&ctx.repo.layout)?.id);
        Ok((!boundary.is_empty()).then_some(Self { boundary, cutoff }))
    }

    pub(crate) fn verify(self, ctx: &Context<'_>, store: &fori_odb::ObjectStore<H>, tips: Vec<Id<H>>) -> Result<()> {
        if tips.is_empty() {
            return Ok(());
        }
        super::incremental::quiet(ctx, store, tips, self.boundary, self.cutoff)
    }
}

/// Reject orphaned markers, including in alternates, before reading stdin.
fn boundary<H: HashKind>(
    ctx: &Context<'_>,
    store: &fori_odb::ObjectStore<H>,
) -> Result<Option<super::promisor::Boundary<H>>> {
    let configured = crate::fsck::has_promisor(ctx)?;
    for dir in store.dirs() {
        let pack = dir.join("pack");
        let entries = match std::fs::read_dir(&pack) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(Error::io("read pack directory", &pack, err)),
        };
        for entry in entries {
            let entry = entry.map_err(|err| Error::io("read pack directory", &pack, err))?;
            if entry.file_name().as_bytes().ends_with(b".promisor") {
                let path = entry.path();
                if !configured
                    || !path.is_file()
                    || !path.with_extension("idx").is_file()
                    || !path.with_extension("pack").is_file()
                {
                    return Err(Error::unsupported("connectivity with orphaned promisor marker"));
                }
            }
        }
    }
    configured.then(|| super::promisor::Boundary::load(ctx, store)).transpose()
}

pub(super) fn check<H: HashKind>(ctx: &Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    let promises =
        if args.iter().any(|arg| arg == "--exclude-promisor-objects") { boundary(ctx, &store)? } else { None };
    let mut positive = Vec::new();
    let mut negative = Vec::new();
    let mut inverted = false;
    let mut stdin = false;
    let mut rules = Vec::new();
    let mut cutoff = None;
    let mut progress = None;
    for arg in args {
        let target = if inverted { &mut negative } else { &mut positive };
        match arg.as_bytes() {
            b"--quiet" | b"--objects" | b"--exclude-promisor-objects" => (),
            mode if mode.starts_with(b"--progress=") => progress = mode.strip_prefix(b"--progress="),
            b"--connectivity-check=full" => cutoff = None,
            b"--connectivity-check=incremental" => cutoff = Some(usize::MAX),
            b"--connectivity-check=auto" => cutoff = Some(1000),
            mode if mode.starts_with(b"--connectivity-check=auto=") => {
                cutoff = Some(
                    mode.strip_prefix(b"--connectivity-check=auto=")
                        .and_then(|raw| std::str::from_utf8(raw).ok())
                        .and_then(|raw| raw.parse::<usize>().ok())
                        .ok_or_else(|| Error::unsupported("connectivity cutoff"))?,
                );
            }
            b"--not" => inverted = !inverted,
            b"--stdin" if !stdin => stdin = true,
            mode @ (b"--exclude-hidden=fetch" | b"--exclude-hidden=receive") => {
                let hide: &[u8] = if mode.ends_with(b"receive") { b"receive.hiderefs" } else { b"fetch.hiderefs" };
                rules.extend(ctx.repo.config.entries().filter_map(|(_, key, value)| {
                    (key == b"transfer.hiderefs" || key == hide).then_some(value).flatten()
                }));
            }
            b"--all" => {
                // A clone can have initialized the backend directory but not
                // written its first table. Never ignore a damaged nonempty stack.
                let layout = &ctx.repo.layout;
                if inverted
                    && layout.ref_storage == fori_repo::RefStorage::Reftable
                    && layout.common_dir == layout.git_dir
                    && std::fs::read_dir(layout.git_dir.join("reftable")).is_ok_and(|mut dir| dir.next().is_none())
                    && ranges::optional(&layout.git_dir.join("HEAD"))? == b"ref: refs/heads/.invalid\n"
                {
                    rules.clear();
                    continue;
                }
                collect(&*revision::refs(layout)?, &rules, target)?;
                // builtin/clone.c deliberately installs an invalid HEAD while
                // checking connectivity, before it creates the initial refs.
                match revision::head(&ctx.repo.layout) {
                    Ok(head) => target.extend(head.id),
                    Err(e)
                        if matches!(e.reason(), fori_core::Reason::Corrupt(_))
                            && ctx.repo.layout.ref_storage == fori_repo::RefStorage::Files
                            && ranges::optional(&ctx.repo.layout.git_dir.join("HEAD"))?
                                == b"ref: refs/heads/.invalid\n" => {}
                    Err(e) => return Err(e),
                }
                rules.clear();
            }
            b"--alternate-refs" => alternate_refs(ctx, &store, target)?,
            name if !name.starts_with(b"-") => target.push(revision::original::<H>(ctx, name)?.id),
            _ => return Err(Error::unsupported("connectivity option")),
        }
    }
    if progress.is_some() && cutoff.is_some() {
        return Err(Error::unsupported("incremental connectivity progress"));
    }
    // --not on the command line never inverts the separate stdin stream.
    if stdin {
        for line in std::io::stdin().lock().split(b'\n') {
            let line = line.map_err(|e| Error::io("read", "stdin", e))?;
            if line.is_empty() {
                break;
            }
            let (target, name) = if let Some(name) = line.strip_prefix(b"^") {
                (&mut negative, name)
            } else {
                (&mut positive, line.as_slice())
            };
            target.push(revision::original::<H>(ctx, name)?.id);
        }
    }
    // A promised link visited first must not hide a missing explicit root.
    if promises.is_some() {
        for id in &positive {
            if !super::objects::present(&store, id)? {
                return Err(Error::invalid(format!("bad revision '{id}'")));
            }
        }
    }
    // A promised parent need not have a tree to compare. Walk the physical
    // closure instead of trusting an unavailable incremental base.
    if let Some(limit) = cutoff
        && promises.is_none()
        && !negative.is_empty()
    {
        super::incremental::quiet(ctx, &store, positive, negative, limit)?;
    } else {
        let start = std::time::Instant::now();
        let count = traverse(ctx, &store, positive, negative, promises.as_ref())?;
        if let Some(label) = progress
            && count != 0
            && crate::maintenance::show_progress(start)
        {
            eprintln!("{}: {count}, done.", String::from_utf8_lossy(label));
        }
    }
    Ok(ExitStatus::Success)
}

pub(super) fn walk<H: HashKind>(
    ctx: &Context<'_>,
    store: &fori_odb::ObjectStore<H>,
    positive: Vec<Id<H>>,
    negative: Vec<Id<H>>,
) -> Result<()> {
    traverse(ctx, store, positive, negative, None).map(drop)
}

fn traverse<H: HashKind>(
    ctx: &Context<'_>,
    store: &fori_odb::ObjectStore<H>,
    positive: Vec<Id<H>>,
    negative: Vec<Id<H>>,
    promises: Option<&super::promisor::Boundary<H>>,
) -> Result<usize> {
    let shallow = ranges::optional(&ctx.repo.layout.common_dir.join("shallow"))?;
    let boundaries =
        shallow.split(|&b| b == b'\n').filter(|s| !s.is_empty()).map(Id::<H>::parse).collect::<Result<HashSet<_>>>()?;
    let mut seen: HashSet<_> = negative.into_iter().collect();
    let excluded = seen.len();
    let mut pending: Vec<_> = positive.into_iter().map(|id| (id, None, None)).collect();
    let mut reader = store.reader();
    let mut data = Vec::new();
    while let Some((id, expected, child)) = pending.pop() {
        if !seen.insert(id) {
            continue;
        }
        if let Some(boundary) = promises
            && expected.is_some()
            && !super::objects::present(store, &id)?
            && boundary.promised(store, &id)?
        {
            continue;
        }
        let kind = reader
            .header(&id)
            .map_err(|err| match (err.reason(), expected, child) {
                (fori_core::Reason::Missing(_), _, Some(child)) => {
                    eprintln!("error: Could not read {id}");
                    Error::invalid(format!("Failed to traverse parents of commit {child}"))
                }
                (fori_core::Reason::Missing(_), Some(ObjectKind::Blob), _) => {
                    Error::invalid(format!("missing blob object '{id}'"))
                }
                (fori_core::Reason::Missing(_), Some(ObjectKind::Tree), _) => {
                    Error::invalid(format!("bad tree object {id}"))
                }
                _ => err,
            })?
            .0;
        if let Some(expected) = expected {
            require(id, kind, expected)?;
        }
        if kind == ObjectKind::Blob || promises.is_some_and(|b| b.contains(&id)) {
            continue;
        }
        reader.read(&id, &mut data)?;
        match kind {
            ObjectKind::Commit => {
                let commit = Commit::<H>::parse(&data)?;
                if !boundaries.contains(&id) {
                    pending.extend(commit.parents().map(|p| (p, Some(ObjectKind::Commit), Some(id))));
                }
                pending.push((commit.tree, Some(ObjectKind::Tree), None));
            }
            ObjectKind::Tree => {
                for row in fori_diff::TreeIter::<H>::new(&data) {
                    let item = row?.item;
                    let kind = match item.mode {
                        0o160000 => continue,
                        0o040000 => ObjectKind::Tree,
                        _ => ObjectKind::Blob,
                    };
                    pending.push((item.id, Some(kind), None));
                }
            }
            ObjectKind::Tag => {
                let tag = Tag::<H>::parse(&data)?;
                pending.push((tag.target, Some(tag.kind), None));
            }
            ObjectKind::Blob => (),
        }
    }
    Ok(seen.len() - excluded)
}

pub(super) fn require<H: HashKind>(id: Id<H>, actual: ObjectKind, expected: ObjectKind) -> Result<()> {
    if actual != expected {
        return Err(Error::invalid(format!("object {id} is a {}, not a {}", actual.name(), expected.name())));
    }
    Ok(())
}
