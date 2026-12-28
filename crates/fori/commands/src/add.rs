//! Git builtin/add.c:536: hold index.lock even while resolving paths and running clean filters.
//! Only completed loose objects can remain after a failure before index publication.
use crate::{
    Context, ExitStatus, output_error,
    stage::Snapshot,
    working::{self, Action, Updates},
};
use fori_core::{Error, Format, HashKind, Lock, ObjectKind, RepoPath, Result, Sha1, Sha256, hash_object};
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
            option if option.starts_with(b"-") => return Ok(ExitStatus::Usage),
            path => opts.paths.push(path),
        }
    }
    if opts.update && opts.all {
        return Err(Error::invalid("options '-u' and '-A' cannot be used together"));
    }
    ctx.root()?;
    working::policy(ctx)?;
    let lock = working::lock_index(ctx)?;
    if !opts.update && !opts.all && opts.paths.is_empty() {
        return Ok(ExitStatus::Success);
    }
    match ctx.repo.layout.format {
        Format::Sha1 => apply::<Sha1>(ctx, opts, lock),
        Format::Sha256 => apply::<Sha256>(ctx, opts, lock),
    }
}

fn apply<H: HashKind>(ctx: &mut Context<'_>, opts: Options<'_>, lock: Lock) -> Result<ExitStatus> {
    let base = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let updates = plan(ctx, &base, &opts)?;
    if !opts.dry && !updates.is_empty() {
        let bytes = updates.encode(ctx, &base)?;
        working::publish(ctx, lock, &bytes)?;
    }
    Ok(ExitStatus::Success)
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

fn plan<H: HashKind>(ctx: &mut Context<'_>, base: &Snapshot<H>, opts: &Options<'_>) -> Result<Updates<H>> {
    let specs = opts.paths.iter().map(|path| normalize(&ctx.repo.layout.prefix, path)).collect::<Result<Vec<_>>>()?;
    let selected = |name: &[u8]| specs.is_empty() || specs.iter().any(|s| matches(s, name));
    let policy = working::policy(ctx)?;
    let scan = scan(&ctx.repo, &base.index, if opts.update { Untracked::No } else { Untracked::All })?;
    let mut cursor = base.index.cursor();
    let mut seen = vec![false; specs.len()];
    while let Some(entry) = cursor.advance()? {
        if entry.mode == 0o160000 && selected(entry.path) {
            return Err(Error::unsupported("gitlink update"));
        }
        for (spec, found) in specs.iter().zip(&mut seen) {
            *found |= matches(spec, entry.path);
        }
    }
    for (spec, found) in specs.iter().zip(seen) {
        if !found && !spec.is_empty() && !scan.untracked.iter().any(|path| matches(spec, path)) {
            let name = String::from_utf8_lossy(spec);
            return Err(Error::invalid(format!("pathspec '{name}' did not match any files")));
        }
    }
    let store = ctx.objects::<H>()?;
    let mut cleaner = Cleaner::with_blobs(&ctx.repo, &base.index, |id, buf| store.read(id, buf).map(|_| ()))?.for_add();
    let mut updates = Updates::default();
    let mut data = Vec::new();
    let mut cursor = base.index.cursor();
    let empty_blob = hash_object::<H>(ObjectKind::Blob, b"")?;
    let mut previous_conflict = Vec::new();
    for actual in &scan.tracked {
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
        let mode = working::mode(file, Some(entry.mode), policy)?;
        let read = cleaner.read(entry.path, file, &mut data)?;
        let id = if opts.dry { hash_object(ObjectKind::Blob, &data)? } else { store.write(ObjectKind::Blob, &data)? };
        if id == entry.id && mode == entry.mode && entry.stage == 0 && !entry.flags.intent_to_add {
            if entry.stat != read.stat.stat {
                updates.push(entry.path, Action::Refresh(read.stat.stat));
            }
        } else if opts.dry {
            show(ctx.out, entry.path, false)?;
        } else {
            updates.push(entry.path, Action::Put(id, mode, read.stat.stat));
        }
    }
    for path in scan.untracked.iter().filter(|p| selected(p)) {
        if path.ends_with(b"/") {
            return Err(Error::unsupported("nested repository"));
        }
        let full = ctx.root()?.join(OsStr::from_bytes(path));
        let meta = fs::symlink_metadata(&full).map_err(|e| Error::io("stat", &full, e))?;
        let file = FileStat { mode: meta.mode(), stat: StatData::from(&meta) };
        let mode = working::mode(&file, None, policy)?;
        let read = cleaner.read(path, &file, &mut data)?;
        if opts.dry {
            show(ctx.out, path, false)?;
        } else {
            let id = store.write(ObjectKind::Blob, &data)?;
            updates.push(path, Action::Put(id, mode, read.stat.stat));
        }
    }
    // Rewriting the index moves its racy boundary even for paths outside the pathspec.
    // Preserve a dirty equal-stat entry by smudging its size (Git read-cache.c:2978).
    if !opts.dry && !updates.is_empty() && !specs.is_empty() {
        let mut cursor = base.index.cursor();
        for actual in &scan.tracked {
            let entry = cursor.advance()?.ok_or_else(|| Error::corrupt("scan length"))?;
            let Some(file) = actual else { continue };
            if entry.stage != 0
                || entry.flags.skip_worktree
                || entry.flags.assume_valid
                || selected(entry.path)
                || !entry.stat.is_racy(entry.mode, base.timestamp(), policy.nanoseconds)
                || entry.stat.compare(entry.mode, &file.stat, file.mode, policy, entry.id == empty_blob, false)
                    != Comparison::Clean
            {
                continue;
            }
            cleaner.read(entry.path, file, &mut data)?;
            if hash_object(ObjectKind::Blob, &data)? != entry.id {
                updates.push(entry.path, Action::Racy);
            }
        }
    }
    Ok(updates)
}
