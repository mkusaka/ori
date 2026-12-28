//! Collect before locking (Git builtin/commit.c:1628). A stale optional refresh is discarded,
//! never recomputed: a filter may already have observed the first scan.
use crate::{
    Context, ExitStatus, output_error, revision,
    stage::{self, Snapshot},
    working::{self, Action, Updates},
};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256, hash_object};
use fori_diff::{Item, quote_path};
use fori_index::Comparison;
use fori_work::{Cleaner, Untracked, scan};
use std::{ffi::OsString, io::Write, ops::Range, os::unix::ffi::OsStrExt};

struct Options {
    v2: bool,
    nul: bool,
    branch: bool,
    untracked: Untracked,
    quote: bool,
}

fn untracked(value: &[u8]) -> Result<Untracked> {
    match value {
        b"no" => Ok(Untracked::No),
        b"normal" => Ok(Untracked::Normal),
        b"all" => Ok(Untracked::All),
        _ if [b"false".as_slice(), b"off", b"no", b""].iter().any(|v| value.eq_ignore_ascii_case(v)) => {
            Ok(Untracked::No)
        }
        _ if [b"true".as_slice(), b"on", b"yes"].iter().any(|v| value.eq_ignore_ascii_case(v)) => Ok(Untracked::Normal),
        _ => match std::str::from_utf8(value).ok().and_then(|s| s.parse::<i64>().ok()) {
            Some(0) => Ok(Untracked::No),
            Some(_) => Ok(Untracked::Normal),
            None => Err(Error::invalid("invalid untracked files mode")),
        },
    }
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    if matches!(args,[arg] if arg=="-h") {
        ctx.line(b"usage: git status [--porcelain[=<version>]] [-b] [-z] [-u[<mode>]]")?;
        return Ok(ExitStatus::Success);
    }
    let mut opts = Options {
        v2: false,
        nul: false,
        branch: false,
        untracked: untracked(ctx.repo.config.get("status.showuntrackedfiles").unwrap_or(b"normal"))?,
        quote: ctx.repo.config.boolean("core.quotepath", true)?,
    };
    let mut porcelain = false;
    for arg in args {
        match arg.as_bytes() {
            b"--porcelain" | b"--porcelain=v1" | b"--porcelain=1" => {
                porcelain = true;
                opts.v2 = false;
            }
            b"--porcelain=v2" | b"--porcelain=2" => {
                porcelain = true;
                opts.v2 = true;
            }
            b"-z" => opts.nul = true,
            b"--branch" | b"-b" => opts.branch = true,
            b"--untracked-files" | b"-u" => opts.untracked = Untracked::All,
            bytes if bytes.starts_with(b"--untracked-files=") => {
                opts.untracked = untracked(bytes.strip_prefix(b"--untracked-files=").unwrap_or_default())?
            }
            bytes if bytes.starts_with(b"-u") => {
                opts.untracked = untracked(bytes.strip_prefix(b"-u").unwrap_or_default())?
            }
            b"--ignore-submodules=none" => (),
            _ => return Err(Error::unsupported("status option")),
        }
    }
    if !porcelain && !opts.nul {
        return Err(Error::unsupported("non-porcelain status"));
    }
    match ctx.repo.layout.format {
        Format::Sha1 => collect::<Sha1>(ctx, &opts),
        Format::Sha256 => collect::<Sha256>(ctx, &opts),
    }
}

struct Record<H: HashKind> {
    name: Range<usize>,
    x: u8,
    y: u8,
    head: Item<H>,
    index: Item<H>,
    disk: u32,
    stages: Option<[Item<H>; 3]>,
    sub: [u8; 4],
}

fn collect<H: HashKind>(ctx: &mut Context<'_>, opts: &Options) -> Result<ExitStatus> {
    ctx.root()?;
    let layout = &ctx.repo.layout;
    let base = Snapshot::<H>::read(&layout.index_file)?;
    let store = ctx.objects()?;
    ctx.repo.config.boolean("index.skiphash", false)?;
    let (mut observed, cache) = fori_work::status_scan(&ctx.repo, &base.index, opts.untracked, base.timestamp())?;
    let mut dirty = Vec::new();
    let mut updates =
        refresh(ctx, &base, &store, &observed, opts.untracked, |slot, y, disk, sub| dirty.push((slot, y, disk, sub)))?;
    updates.cache = cache;
    // Filters may have moved HEAD. Git collects staged changes only after refresh.
    let head = revision::head::<H>(layout)?;
    let mut records = Vec::new();
    let mut names = Vec::new();
    let empty = Item { mode: 0, id: Id::null() };
    let renames = ctx.repo.config.boolean("status.renames", ctx.repo.config.boolean("diff.renames", true)?)?;
    let mut conflicts = base.index.cursor();
    stage::changes(&store, head.id, &base.index, renames, |change| {
        let start = names.len();
        names.extend_from_slice(change.path);
        let index = change.after.unwrap_or(empty);
        records.push(Record {
            name: start..names.len(),
            x: stage::letter(change),
            y: b'.',
            head: change.before.unwrap_or(empty),
            index,
            disk: index.mode,
            sub: if index.mode == 0o160000 { *b"S..." } else { *b"N..." },
            stages: if change.unmerged {
                let mut items = [empty; 3];
                for (stage, slot) in (1..=3).zip(&mut items) {
                    if let Some(entry) = conflicts.get(change.path, stage)? {
                        *slot = Item { mode: entry.mode, id: entry.id };
                    }
                }
                Some(items)
            } else {
                None
            },
        });
        Ok(())
    })?;
    let staged = records.len();
    for (slot, y, disk, sub) in dirty {
        let entry = base.index.entry(slot)?;
        let existing = records
            .get(..staged)
            .and_then(|s| s.binary_search_by(|r| names.get(r.name.clone()).unwrap_or_default().cmp(entry.path)).ok());
        if let Some(record) = existing.and_then(|i| records.get_mut(i)) {
            record.y = y;
            record.disk = disk;
            record.sub = sub;
        } else {
            let index = if entry.flags.intent_to_add { empty } else { Item { mode: entry.mode, id: entry.id } };
            let start = names.len();
            names.extend_from_slice(entry.path);
            records.push(Record { name: start..names.len(), x: b'.', y, head: index, index, disk, stages: None, sub });
        }
    }
    // Refresh filters can create files or stage paths. Collect untracked paths against
    // the original index after these effects, without replaying any conversion.
    if updates.filter_ran && opts.untracked != Untracked::No {
        let (fresh, cache) = fori_work::status_scan(&ctx.repo, &base.index, opts.untracked, base.timestamp())?;
        observed.untracked = fresh.untracked;
        updates.cache = cache;
    }
    let mut header = Vec::new();
    if opts.branch {
        branch(ctx, &store, &mut header, opts, &head)?;
    }
    if !updates.is_empty()
        && let Some(locked) = working::LockedIndex::optional(ctx, base)
    {
        locked.check(ctx, updates)?.refresh(ctx)?;
    }
    ctx.out.write_all(&header).map_err(output_error)?;
    display(ctx, opts, &observed, records, &names)
}

pub(super) fn refresh<H: HashKind>(
    ctx: &Context<'_>,
    base: &Snapshot<H>,
    store: &fori_odb::ObjectStore<H>,
    scan: &fori_work::Scan,
    untracked: Untracked,
    mut changed: impl FnMut(fori_index::Slot, u8, u32, [u8; 4]),
) -> Result<Updates<H>> {
    let policy = working::policy(ctx)?;
    let mut updates = Updates::for_image(base);
    let mut cleaner = Cleaner::with_blobs(&ctx.repo, &base.index, |id, buf| store.read(id, buf).map(|_| ()))?;
    if scan.tracked.len() != base.index.len() {
        return Err(Error::corrupt("worktree scan length"));
    }
    let mut data = Vec::new();
    let empty_blob = hash_object::<H>(ObjectKind::Blob, b"")?;
    for (slot, actual) in base.index.slots().zip(&scan.tracked) {
        let entry = base.index.entry(slot)?;
        if entry.stage != 0 {
            let disk = actual
                .as_ref()
                .filter(|f| f.mode & 0o170000 != 0o040000)
                .map(|file| working::mode(file, None, policy))
                .transpose()?
                .unwrap_or_default();
            changed(slot, b'U', disk, *b"N...");
            continue;
        }
        if entry.flags.assume_valid || entry.flags.skip_worktree {
            continue;
        }
        if entry.mode == 0o160000
            && let Some(file) = actual
            && file.mode & 0o170000 == 0o040000
        {
            let ignore = ctx.repo.config.get("diff.ignoresubmodules");
            if ignore == Some(b"all") {
                continue;
            }
            let listing = if ignore == Some(b"untracked") { Untracked::No } else { untracked };
            let sub = submodule(ctx, entry.path, entry.id, listing)?;
            if sub != *b"S..." {
                changed(slot, b'M', entry.mode, sub);
            }
            continue;
        }
        let mut disk = 0;
        let y = match actual {
            Some(file) if file.mode & 0o170000 != 0o040000 => {
                disk = working::mode(file, Some(entry.mode), policy)?;
                let cmp = entry.stat.compare(entry.mode, &file.stat, file.mode, policy, entry.id == empty_blob, false);
                let racy = entry.stat.is_racy(entry.mode, base.timestamp(), policy.nanoseconds);
                updates.force_write |= racy;
                match cmp {
                    _ if entry.flags.intent_to_add => b'A',
                    Comparison::Clean if !racy => continue,
                    Comparison::TypeChanged => b'T',
                    Comparison::ModeChanged => b'M',
                    _ if entry.stat.size != 0
                        && entry.stat.size != file.stat.size
                        && !cleaner.would_convert(entry.path)? =>
                    {
                        b'M'
                    }
                    _ => {
                        data.clear();
                        let read = cleaner.read(entry.path, file, &mut data)?;
                        updates.filter_ran |= read.filter_ran;
                        if racy {
                            updates.compared(slot);
                        }
                        if hash_object::<H>(ObjectKind::Blob, &data)? == entry.id {
                            if cmp != Comparison::Clean {
                                updates.push(entry.path, Action::Refresh(read.stat.stat));
                            }
                            continue;
                        }
                        if racy && cmp == Comparison::Clean {
                            updates.push(entry.path, Action::Racy);
                        }
                        b'M'
                    }
                }
            }
            _ => b'D',
        };
        changed(slot, y, disk, *b"N...");
    }
    Ok(updates)
}

fn submodule<H: HashKind>(ctx: &Context<'_>, path: &[u8], id: Id<H>, listing: Untracked) -> Result<[u8; 4]> {
    let cwd = ctx.root()?.join(std::ffi::OsStr::from_bytes(path));
    let mut state = *b"S...";
    if !cwd.join(".git").try_exists().map_err(|e| Error::io("inspect submodule", &cwd, e))? {
        return Ok(state);
    }
    if cwd.components().count() > 128 {
        return Err(Error::unsupported("submodule depth"));
    }
    let mut repo = fori_repo::Repository::discover(&cwd, &ctx.overrides)?;
    if repo.layout.worktree.as_ref() != Some(&cwd) || repo.layout.format != ctx.repo.layout.format {
        return Err(Error::unsupported("submodule layout"));
    }
    repo.optional_locks = false;
    let head = revision::head::<H>(&repo.layout)?;
    let mut output = std::io::sink();
    let child = Context {
        repo,
        cwd,
        overrides: ctx.overrides.clone(),
        optional_locks: false,
        git_dir: None,
        out: &mut output,
        storage: Default::default(),
        author_env: None,
    };
    let base = Snapshot::<H>::read(&child.repo.layout.index_file)?;
    let store = child.objects()?;
    let mut modified = false;
    stage::changes(&store, head.id, &base.index, false, |_| {
        modified = true;
        Ok(())
    })?;
    let seen = scan(&child.repo, &base.index, listing)?;
    refresh(&child, &base, &store, &seen, listing, |_, _, _, _| modified = true)?;
    {
        let [_, commit, dirty, untracked] = &mut state;
        if head.id != Some(id) {
            *commit = b'C';
        }
        if modified {
            *dirty = b'M';
        }
        if seen.untracked.iter().next().is_some() {
            *untracked = b'U';
        }
    }
    Ok(state)
}

fn display<H: HashKind>(
    ctx: &mut Context<'_>,
    opts: &Options,
    scan: &fori_work::Scan,
    mut records: Vec<Record<H>>,
    names: &[u8],
) -> Result<ExitStatus> {
    let mut buf = Vec::new();
    records.sort_unstable_by_key(|r| (opts.v2 && r.stages.is_some(), names.get(r.name.clone())));
    for r in records {
        buf.clear();
        if let Some([a, b, c]) = r.stages {
            // Git wt-status.c:wt_porcelain_v2_print_unmerged_entry.
            let key = match (a.mode != 0, b.mode != 0, c.mode != 0) {
                (true, false, false) => "DD",
                (false, true, false) => "AU",
                (true, true, false) => "UD",
                (false, false, true) => "UA",
                (true, false, true) => "DU",
                (false, true, true) => "AA",
                (true, true, true) => "UU",
                _ => return Err(Error::corrupt("empty conflict")),
            };
            if opts.v2 {
                write!(
                    buf,
                    "u {key} N... {:06o} {:06o} {:06o} {:06o} {} {} {} ",
                    a.mode, b.mode, c.mode, r.disk, a.id, b.id, c.id
                )
                .map_err(output_error)?;
            } else {
                buf.extend_from_slice(key.as_bytes());
                buf.push(b' ');
            }
        } else if opts.v2 {
            write!(
                buf,
                "1 {}{} {} {:06o} {:06o} {:06o} {} {} ",
                char::from(r.x),
                char::from(r.y),
                std::str::from_utf8(&r.sub).map_err(|_| Error::corrupt("submodule status"))?,
                r.head.mode,
                r.index.mode,
                r.disk,
                r.head.id,
                r.index.id
            )
            .map_err(output_error)?;
        } else {
            for c in [r.x, r.y] {
                buf.push(if c == b'.' { b' ' } else { c });
            }
            buf.push(b' ');
        }
        path(&mut buf, opts, names.get(r.name).ok_or_else(|| Error::invalid("status path"))?);
        ctx.out.write_all(&buf).map_err(output_error)?;
    }
    for name in scan.untracked.iter() {
        buf.clear();
        buf.extend_from_slice(if opts.v2 { b"? " } else { b"?? " });
        path(&mut buf, opts, name);
        ctx.out.write_all(&buf).map_err(output_error)?;
    }
    Ok(ExitStatus::Success)
}

fn path(out: &mut Vec<u8>, opts: &Options, name: &[u8]) {
    if opts.nul {
        out.extend_from_slice(name);
        out.push(0);
    } else {
        quote_path(out, name, opts.quote);
        out.push(b'\n');
    }
}

fn branch<H: HashKind>(
    ctx: &Context<'_>,
    store: &fori_odb::ObjectStore<H>,
    out: &mut Vec<u8>,
    opts: &Options,
    head: &fori_refs::Resolved<H>,
) -> Result<()> {
    let end = if opts.nul { 0 } else { b'\n' };
    let name = head.name.strip_prefix(b"refs/heads/");
    if opts.v2 {
        out.extend_from_slice(b"# branch.oid ");
        if let Some(id) = head.id {
            write!(out, "{id}").map_err(output_error)?;
        } else {
            out.extend_from_slice(b"(initial)");
        }
        out.push(end);
        out.extend_from_slice(b"# branch.head ");
        out.extend_from_slice(name.unwrap_or(b"(detached)"));
    } else {
        out.extend_from_slice(b"## ");
        if head.id.is_none() {
            out.extend_from_slice(b"No commits yet on ");
        }
        out.extend_from_slice(name.unwrap_or(b"HEAD (no branch)"));
    }
    if let (Some(name), Some(tip)) = (name, head.id)
        && let Some(t) = crate::for_each_ref::tracking::read(&ctx.repo.config)?
            .into_iter()
            .find(|t| t.branch == name && !t.target.is_empty())
    {
        let short = t
            .target
            .strip_prefix(b"refs/heads/")
            .or_else(|| t.target.strip_prefix(b"refs/remotes/"))
            .unwrap_or(&t.target);
        if opts.v2 {
            out.push(end);
            out.extend_from_slice(b"# branch.upstream ");
        } else {
            out.extend_from_slice(b"...");
        }
        out.extend_from_slice(short);
        let upstream = revision::refs::<H>(&ctx.repo.layout)?.resolve(fori_refs::RefName::new(&t.target)?)?.id;
        if let Some(id) = upstream {
            let (a, b) = if id == tip {
                (0, 0)
            } else {
                let count = crate::ranges::history(ctx, store)?.ahead_behind(tip, id)?;
                (count.ahead, count.behind)
            };
            if opts.v2 {
                out.push(end);
                write!(out, "# branch.ab +{a} -{b}").map_err(output_error)?;
            } else if a != 0 || b != 0 {
                out.extend_from_slice(b" [");
                if a != 0 {
                    write!(out, "ahead {a}").map_err(output_error)?;
                }
                if a != 0 && b != 0 {
                    out.extend_from_slice(b", ");
                }
                if b != 0 {
                    write!(out, "behind {b}").map_err(output_error)?;
                }
                out.push(b']');
            }
        } else if !opts.v2 {
            out.extend_from_slice(b" [gone]");
        }
    }
    out.push(end);
    Ok(())
}
