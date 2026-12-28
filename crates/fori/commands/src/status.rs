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
        _ => Err(Error::invalid("invalid untracked files mode")),
    }
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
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
            _ => return Ok(ExitStatus::Usage),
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
}

fn collect<H: HashKind>(ctx: &mut Context<'_>, opts: &Options) -> Result<ExitStatus> {
    ctx.root()?;
    let layout = &ctx.repo.layout;
    let head = revision::head::<H>(layout)?;
    let base = Snapshot::<H>::read(&layout.index_file)?;
    let store = ctx.objects()?;
    let mut records = Vec::new();
    let mut names = Vec::new();
    let empty = Item { mode: 0, id: Id::null() };
    let renames = ctx.repo.config.boolean("status.renames", ctx.repo.config.boolean("diff.renames", true)?)?;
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
        });
        Ok(())
    })?;
    let staged = records.len();
    let scan = scan(&ctx.repo, &base.index, opts.untracked)?;
    let updates = refresh(ctx, &base, &store, &scan, |entry, y, disk| {
        let existing = records
            .get(..staged)
            .and_then(|s| s.binary_search_by(|r| names.get(r.name.clone()).unwrap_or_default().cmp(entry.path)).ok());
        if let Some(record) = existing.and_then(|i| records.get_mut(i)) {
            record.y = y;
            record.disk = disk;
        } else {
            let index = if entry.flags.intent_to_add { empty } else { Item { mode: entry.mode, id: entry.id } };
            let start = names.len();
            names.extend_from_slice(entry.path);
            records.push(Record { name: start..names.len(), x: b'.', y, head: index, index, disk });
        }
    })?;
    if !updates.is_empty()
        && let Some(locked) = working::LockedIndex::optional(ctx, base)
    {
        locked.check(ctx, updates)?.publish(ctx)?;
    }
    display(ctx, opts, &head, &scan, records, &names)
}

pub(super) fn refresh<H: HashKind>(
    ctx: &Context<'_>,
    base: &Snapshot<H>,
    store: &fori_odb::ObjectStore<H>,
    scan: &fori_work::Scan,
    mut changed: impl FnMut(fori_index::Entry<'_, H>, u8, u32),
) -> Result<Updates<H>> {
    let policy = working::policy(ctx)?;
    let mut updates = Updates::default();
    let mut cleaner = Cleaner::with_blobs(&ctx.repo, &base.index, |id, buf| store.read(id, buf).map(|_| ()))?;
    let mut cursor = base.index.cursor();
    let mut data = Vec::new();
    let empty_blob = hash_object::<H>(ObjectKind::Blob, b"")?;
    for actual in &scan.tracked {
        let position = cursor.position().saturating_add(1);
        let entry = cursor.advance()?.ok_or_else(|| Error::corrupt("worktree scan length"))?;
        if entry.stage != 0 || entry.mode == 0o160000 {
            return Err(Error::unsupported("unmerged or gitlink status"));
        }
        if entry.flags.assume_valid || entry.flags.skip_worktree {
            continue;
        }
        let mut disk = 0;
        let y = match actual {
            Some(file) if file.mode & 0o170000 != 0o040000 => {
                disk = working::mode(file, Some(entry.mode), policy)?;
                let cmp = entry.stat.compare(entry.mode, &file.stat, file.mode, policy, entry.id == empty_blob, false);
                let racy = entry.stat.is_racy(entry.mode, base.timestamp(), policy.nanoseconds);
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
                        if racy {
                            updates.compared(position);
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
        changed(entry, y, disk);
    }
    Ok(updates)
}

fn display<H: HashKind>(
    ctx: &mut Context<'_>,
    opts: &Options,
    head: &fori_refs::Resolved<H>,
    scan: &fori_work::Scan,
    mut records: Vec<Record<H>>,
    names: &[u8],
) -> Result<ExitStatus> {
    let mut buf = Vec::new();
    if opts.branch {
        branch(&mut buf, opts, head)?;
        ctx.out.write_all(&buf).map_err(output_error)?;
    }
    records.sort_unstable_by_key(|r| names.get(r.name.clone()));
    for r in records {
        buf.clear();
        if opts.v2 {
            write!(
                buf,
                "1 {}{} N... {:06o} {:06o} {:06o} {} {} ",
                char::from(r.x),
                char::from(r.y),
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

fn branch<H: HashKind>(out: &mut Vec<u8>, opts: &Options, head: &fori_refs::Resolved<H>) -> Result<()> {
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
    out.push(end);
    Ok(())
}
