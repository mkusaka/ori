//! Git builtin/add.c:536: hold index.lock even while resolving paths and running clean filters.
//! Only completed loose objects can remain after a failure before index publication.
use crate::{
    Context, ExitStatus, output_error,
    stage::Snapshot,
    working::{self, Action, Updates},
};
use fori_core::{Error, Format, HashKind, ObjectKind, RepoPath, Result, Sha1, Sha256, hash_object};
use fori_index::{Comparison, StatData};
use fori_work::{Cleaner, FileStat, Untracked, scan};
use std::{
    ffi::{OsStr, OsString},
    fs,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
};

#[derive(Default)]
struct Options<'a> {
    update: bool,
    all: bool,
    dry: bool,
    paths: Vec<&'a [u8]>,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = Options::default();
    let mut literal = false;
    for arg in args {
        match arg.as_bytes() {
            path if literal => opts.paths.push(path),
            b"--" => literal = true,
            b"-A" | b"--all" => opts.all = true,
            b"-u" | b"--update" => opts.update = true,
            b"-n" | b"--dry-run" => opts.dry = true,
            option if option.starts_with(b"-") => return Err(Error::unsupported("add option")),
            path => opts.paths.push(path),
        }
    }
    if opts.update && opts.all {
        return Err(Error::invalid("options '-u' and '-A' cannot be used together"));
    }
    ctx.root()?;
    working::policy(ctx)?;
    match ctx.repo.layout.format {
        Format::Sha1 => apply::<Sha1>(ctx, opts),
        Format::Sha256 => apply::<Sha256>(ctx, opts),
    }
}

fn apply<H: HashKind>(ctx: &mut Context<'_>, opts: Options<'_>) -> Result<ExitStatus> {
    if !opts.update && !opts.all && opts.paths.is_empty() {
        if ctx.repo.config.boolean("advice.addemptypathspec", true)? {
            use std::io::Write;
            let _ = writeln!(
                std::io::stderr(),
                "Nothing specified, nothing added.\nhint: Maybe you wanted to say 'git add .'?\nhint: Disable this message with \"git config set --global advice.addEmptyPathspec false\""
            );
        }
        return Ok(ExitStatus::Success);
    }
    let specs = opts.paths.iter().map(|path| normalize(&ctx.repo.layout.prefix, path)).collect::<Result<Vec<_>>>()?;
    let root = ctx.root()?;
    let recursive = !opts.update
        && (specs.is_empty()
            || specs.iter().any(|name| {
                name.is_empty() || fs::symlink_metadata(root.join(OsStr::from_bytes(name))).is_ok_and(|m| m.is_dir())
            }));
    // Discover nested repositories before even touching index.lock. No content
    // reads or filters precede the lock, and it protects the exact scanned image.
    let (locked, preview) = if recursive {
        let base = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        let listing = scan(&ctx.repo, &base.index, Untracked::All)?;
        if listing
            .untracked
            .iter()
            .any(|p| p.ends_with(b"/") && (specs.is_empty() || specs.iter().any(|s| matches(s, p))))
        {
            return Err(Error::unsupported("nested repository"));
        }
        (working::LockedIndex::after_preflight(ctx, base)?, Some(listing))
    } else {
        (working::LockedIndex::<H>::take(ctx)?, None)
    };
    let (updates, status) = plan(ctx, locked.base(), &opts, &specs, preview)?;
    if !opts.dry && !updates.is_empty() {
        locked.check(ctx, updates)?.publish(ctx)?;
    }
    Ok(status)
}

fn normalize(prefix: &[u8], path: &[u8]) -> Result<Vec<u8>> {
    if path.is_empty()
        || path.starts_with(b"/")
        || path.starts_with(b":")
        || path.iter().any(|b| matches!(b, b'*' | b'?' | b'[' | b'\\'))
    {
        return Err(Error::unsupported("non-literal pathspec"));
    }
    let mut name = prefix.strip_suffix(b"/").unwrap_or(prefix).to_vec();
    for part in path.split(|b| *b == b'/') {
        match part {
            b"" | b"." => continue,
            b".." if name.is_empty() => return Err(Error::invalid("path is outside repository")),
            b".." => name.truncate(name.iter().rposition(|b| *b == b'/').unwrap_or_default()),
            _ => {
                if !name.is_empty() {
                    name.push(b'/');
                }
                name.extend_from_slice(part);
            }
        }
    }
    if !name.is_empty() {
        RepoPath::new(&name)?;
    }
    Ok(name)
}

fn matches(spec: &[u8], path: &[u8]) -> bool {
    spec.is_empty() || path == spec || path.strip_prefix(spec).is_some_and(|rest| rest.starts_with(b"/"))
}

fn show(out: &mut dyn std::io::Write, path: &[u8], remove: bool) -> Result<()> {
    out.write_all(if remove { b"remove '" } else { b"add '" })
        .and_then(|()| out.write_all(path))
        .and_then(|()| out.write_all(b"'\n"))
        .map_err(output_error)
}

pub(super) fn tracked<H: HashKind>(ctx: &mut Context<'_>, base: &Snapshot<H>) -> Result<Updates<H>> {
    plan(ctx, base, &Options { update: true, ..Options::default() }, &[], None).map(|(updates, _)| updates)
}

fn plan<H: HashKind>(
    ctx: &mut Context<'_>,
    base: &Snapshot<H>,
    opts: &Options<'_>,
    specs: &[Vec<u8>],
    preview: Option<fori_work::Scan>,
) -> Result<(Updates<H>, ExitStatus)> {
    let mut status = ExitStatus::Success;
    let selected = |name: &[u8]| specs.is_empty() || specs.iter().any(|s| matches(s, name));
    let policy = working::policy(ctx)?;
    use fori_work::{Literal, Scan};
    let listing = if opts.update { Untracked::No } else { Untracked::All };
    let observation = match specs {
        [name] if preview.is_none() => fori_work::literal(&ctx.repo, &base.index, name, listing)?,
        _ => Literal::Walk,
    };
    let (scan, start, single) = match observation {
        Literal::Walk => (
            match preview {
                Some(scan) => scan,
                None => scan(&ctx.repo, &base.index, listing)?,
            },
            0,
            None,
        ),
        Literal::Tracked { range, stat } => {
            (Scan { tracked: vec![stat; range.len()], ..Default::default() }, range.start, None)
        }
        Literal::Untracked(stat) => (Scan::default(), 0, Some(stat)),
        Literal::Unmatched => (Scan::default(), 0, None),
    };
    let untracked = || scan.untracked.iter().chain(single.and_then(|_| specs.first().map(Vec::as_slice)));
    let mut cursor = base.index.cursor();
    cursor.seek(start)?;
    let mut seen = vec![false; specs.len()];
    for _ in &scan.tracked {
        let entry = cursor.advance()?.ok_or_else(|| Error::corrupt("scan length"))?;
        if entry.mode == 0o160000 && selected(entry.path) {
            return Err(Error::unsupported("gitlink update"));
        }
        for (spec, found) in specs.iter().zip(&mut seen) {
            *found |= matches(spec, entry.path);
        }
    }
    for (spec, found) in specs.iter().zip(seen) {
        if !found && !spec.is_empty() && !untracked().any(|path| matches(spec, path)) {
            let name = String::from_utf8_lossy(spec);
            if !opts.update
                && let Ok(meta) = fs::symlink_metadata(ctx.root()?.join(OsStr::from_bytes(spec)))
            {
                if meta.is_dir() && !fori_work::ignored_directory(&ctx.repo, spec)? {
                    continue;
                }
                if meta.is_dir() || meta.is_file() || meta.is_symlink() {
                    use std::io::Write;
                    if status == ExitStatus::Success {
                        let _ = writeln!(
                            std::io::stderr(),
                            "The following paths are ignored by one of your .gitignore files:"
                        );
                    }
                    let _ = writeln!(std::io::stderr(), "{name}");
                    status = ExitStatus::Failure;
                    continue;
                }
            }
            return Err(Error::invalid(format!("pathspec '{name}' did not match any files")));
        }
    }
    if scan.untracked.iter().any(|p| selected(p) && p.ends_with(b"/")) {
        return Err(Error::unsupported("nested repository"));
    }
    let store = ctx.objects::<H>()?;
    let mut cleaner = Cleaner::with_blobs(&ctx.repo, &base.index, |id, buf| store.read(id, buf).map(|_| ()))?.for_add();
    let mut preflight = base.index.cursor();
    preflight.seek(start)?;
    for file in &scan.tracked {
        let entry = preflight.advance()?.ok_or_else(|| Error::corrupt("scan length"))?;
        if selected(entry.path)
            && !entry.flags.skip_worktree
            && !entry.flags.assume_valid
            && file.is_some_and(|f| f.mode & 0o170000 == 0o100000)
        {
            cleaner.preflight(entry.path)?;
        }
    }
    for path in untracked().filter(|p| selected(p)) {
        cleaner.preflight(path)?;
    }
    let mut transaction = store.transaction();
    let mut updates = Updates::for_image(base);
    let mut data = Vec::new();
    let mut cursor = base.index.cursor();
    cursor.seek(start)?;
    let empty_blob = hash_object::<H>(ObjectKind::Blob, b"")?;
    let mut previous_conflict = Vec::new();
    for actual in &scan.tracked {
        let position = cursor.position();
        let entry = cursor.advance()?.ok_or_else(|| Error::corrupt("scan length"))?;
        if !selected(entry.path) || entry.flags.assume_valid || entry.flags.skip_worktree {
            continue;
        }
        if entry.stage != 0 {
            if previous_conflict == entry.path {
                continue;
            }
            previous_conflict.clear();
            previous_conflict.extend_from_slice(entry.path);
        }
        let Some(file) = actual.as_ref().filter(|f| f.mode & 0o170000 != 0o040000) else {
            if opts.dry {
                show(ctx.out, entry.path, true)?;
            } else {
                updates.push(entry.path, Action::Remove);
            }
            continue;
        };
        if entry.stage == 0
            && !entry.flags.intent_to_add
            && entry.stat.compare(entry.mode, &file.stat, file.mode, policy, entry.id == empty_blob, false)
                == Comparison::Clean
            && !entry.stat.is_racy(entry.mode, base.timestamp(), policy.nanoseconds)
        {
            continue;
        }
        let read = cleaner.read(entry.path, file, &mut data)?;
        let prior = if entry.stage != 0 {
            base.index.cursor().get(entry.path, 2)?.map(|ours| ours.mode)
        } else {
            Some(entry.mode)
        };
        let mode = working::mode(&read.stat, prior, policy)?;
        updates.filter_ran |= read.filter_ran;
        if entry.stat.is_racy(entry.mode, base.timestamp(), policy.nanoseconds) {
            updates.compared(base.index.slot(position).ok_or_else(|| Error::corrupt("scan slot"))?);
        }
        let id = if opts.dry {
            hash_object(ObjectKind::Blob, &data)?
        } else {
            transaction.write(ObjectKind::Blob, &data)?
        };
        if id == entry.id && mode == entry.mode && entry.stage == 0 && !entry.flags.intent_to_add {
            if entry.stat != read.stat.stat {
                updates.push(entry.path, Action::Refresh(read.stat.stat));
            }
        } else if opts.dry {
            show(ctx.out, entry.path, false)?;
        } else {
            updates.push(entry.path, Action::Stage(0, id, mode, read.stat.stat, Default::default()));
        }
    }
    for path in untracked().filter(|p| selected(p)) {
        let file = if let Some(file) = single {
            file
        } else {
            let full = ctx.root()?.join(OsStr::from_bytes(path));
            let meta = fs::symlink_metadata(&full).map_err(|e| Error::io("stat", &full, e))?;
            FileStat { mode: meta.mode(), stat: StatData::from(&meta) }
        };
        let read = cleaner.read(path, &file, &mut data)?;
        let mode = working::mode(&read.stat, None, policy)?;
        updates.filter_ran |= read.filter_ran;
        if opts.dry {
            show(ctx.out, path, false)?;
        } else {
            let id = transaction.write(ObjectKind::Blob, &data)?;
            updates.push(path, Action::Stage(0, id, mode, read.stat.stat, Default::default()));
        }
    }
    transaction.commit()?;
    Ok((updates, status))
}
