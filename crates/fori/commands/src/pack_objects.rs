use crate::{Context, ExitStatus, ranges, revision};
use fori_core::{Error, FileMode, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256, TempFile};
use fori_history::{History, Tag};
use fori_odb::{ObjectStore, PackOptions, ReceiveOptions};
use std::collections::HashSet;
use std::ffi::OsString;
use std::io::{self, BufRead, Seek};
use std::os::unix::ffi::OsStrExt;

#[derive(Default)]
struct Plan {
    opts: PackOptions,
    stdout: bool,
    revs: bool,
    all: bool,
    prefix: Option<OsString>,
}
pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let storage = ctx.storage()?;
    let mut plan = Plan::default();
    let opts = &mut plan.opts;
    opts.compression = storage.pack_compression;
    opts.threads = storage.pack_threads.unwrap_or(0);
    opts.window =
        usize::try_from(ctx.repo.config.integer("pack.window", 10)?).map_err(|_| Error::invalid("pack.window"))?;
    opts.depth =
        usize::try_from(ctx.repo.config.integer("pack.depth", 50)?).map_err(|_| Error::invalid("pack.depth"))?;
    for arg in args {
        match arg.as_bytes() {
            b"--stdout" => plan.stdout = true,
            b"--revs" => plan.revs = true,
            b"--all" => {
                plan.all = true;
                plan.revs = true;
            }
            b"--thin" => opts.thin = true,
            b"--delta-base-offset" => opts.delta_base_offset = true,
            b"--no-delta-base-offset" => opts.delta_base_offset = false,
            b"--no-reuse-delta" => opts.reuse_deltas = false,
            b"--no-reuse-object" => {
                opts.reuse_objects = false;
                opts.reuse_deltas = false;
            }
            b"--quiet" | b"-q" | b"--no-progress" => (),
            bytes if bytes.starts_with(b"--window=") => opts.window = revision::number(&bytes[9..])?,
            bytes if bytes.starts_with(b"--depth=") => opts.depth = revision::number(&bytes[8..])?,
            bytes if bytes.starts_with(b"--threads=") => opts.threads = revision::number(&bytes[10..])?,
            bytes if bytes.starts_with(b"--compression=") => {
                opts.compression = std::str::from_utf8(&bytes[14..])
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(|| Error::invalid("pack compression"))?
            }
            bytes if bytes.starts_with(b"-") => return Err(Error::unsupported("pack-objects option")),
            _ if plan.prefix.is_none() => plan.prefix = Some(arg.clone()),
            _ => return Ok(ExitStatus::Usage),
        }
    }
    if plan.stdout == plan.prefix.is_some() || (opts.thin && !plan.stdout) {
        return Ok(ExitStatus::Usage);
    }
    match ctx.repo.layout.format {
        Format::Sha1 => produce::<Sha1>(ctx, plan),
        Format::Sha256 => produce::<Sha256>(ctx, plan),
    }
}

#[derive(Default)]
struct Selection<H: HashKind> {
    ids: Vec<Id<H>>,
    bases: Vec<Id<H>>,
}

fn produce<H: HashKind>(ctx: &mut Context<'_>, plan: Plan) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    let selection = select(ctx, &store, &plan, io::stdin().lock())?;
    if let Some(mut name) = plan.prefix {
        let storage = ctx.storage()?;
        let mut file = TempFile::new(&ctx.repo.layout.objects_dir, FileMode::ReadOnly)?;
        let checksum = store.write_pack(&selection.ids, &[], &plan.opts, io::BufWriter::new(&mut file))?;
        file.file_mut().rewind().map_err(|e| Error::io("rewind pack", file.path(), e))?;
        name.push(format!("-{checksum}.pack"));
        let options = ReceiveOptions {
            pack_path: Some(ctx.cwd.join(name)),
            fsync_pack: storage.fsync_pack,
            fsync_index: storage.fsync_pack_metadata,
            no_reverse_index: !storage.write_reverse_index,
            ..Default::default()
        };
        store.receive_pack(file.file(), &options)?;
        ctx.line(checksum.hex().as_bytes())?;
    } else {
        store.write_pack(&selection.ids, &selection.bases, &plan.opts, &mut ctx.out)?;
    }
    Ok(ExitStatus::Success)
}

fn select<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    plan: &Plan,
    mut input: impl BufRead,
) -> Result<Selection<H>> {
    let mut selection = Selection::default();
    let mut history = if plan.revs { Some(ranges::history(ctx, store)?) } else { None };
    let mut range = ranges::Range::default();
    if plan.all {
        ranges::ref_pages(revision::refs::<H>(&ctx.repo.layout)?.as_ref(), b"refs/", |page| {
            selection.ids.extend(page.rows().map(|row| row.id));
            Ok(())
        })?;
        if let Some(head) = revision::head(&ctx.repo.layout)?.id {
            selection.ids.push(head);
        }
    }
    let mut line = Vec::new();
    let mut inverted = false;
    loop {
        line.clear();
        if input.read_until(b'\n', &mut line).map_err(|e| Error::io("read pack list", "stdin", e))? == 0 {
            break;
        }
        let line = line.strip_suffix(b"\n").unwrap_or(&line);
        if let Some(history) = &mut history {
            if line.is_empty() {
                break;
            }
            if line == b"--not" {
                inverted = !inverted;
                range.add(ctx, store, history, line)?;
                continue;
            }
            if line.windows(2).any(|s| s == b"..") || line.ends_with(b"^!") || line.ends_with(b"^@") {
                range.add(ctx, store, history, line)?;
            } else {
                let name = line.strip_prefix(b"^");
                let rev = revision::resolve::<H>(ctx, name.unwrap_or(line))?;
                if inverted ^ name.is_some() {
                    selection.bases.push(rev.id);
                } else {
                    selection.ids.push(rev.id);
                }
            }
        } else {
            let token = line.split(|b| b.is_ascii_whitespace()).next().unwrap_or_default();
            if let Some(base) = token.strip_prefix(b"-") {
                selection.bases.push(Id::parse(base)?);
            } else {
                selection.ids.push(Id::parse(token)?);
            }
        }
    }
    if let Some(mut history) = history {
        selection.ids.extend(range.tips);
        selection.bases.extend(range.negative);
        let mut seen = HashSet::new();
        selection.bases = closure(store, &mut history, &selection.bases, &mut seen)?;
        selection.ids = closure(store, &mut history, &selection.ids, &mut seen)?;
    }
    Ok(selection)
}

pub(crate) fn closure<H: HashKind>(
    store: &ObjectStore<H>,
    history: &mut History<'_, H>,
    roots: &[Id<H>],
    seen: &mut HashSet<Id<H>>,
) -> Result<Vec<Id<H>>> {
    let mut result = Vec::new();
    let mut trees = Vec::new();
    let mut commits = Vec::new();
    let mut bytes = Vec::new();
    let mut reader = store.reader();
    for &root in roots {
        let mut id = root;
        while !seen.contains(&id) {
            match reader.header(&id)?.0 {
                ObjectKind::Commit => {
                    commits.push(history.position(id)?);
                    break;
                }
                ObjectKind::Tree => {
                    trees.push(id);
                    break;
                }
                ObjectKind::Blob => {
                    seen.insert(id);
                    result.push(id);
                    break;
                }
                ObjectKind::Tag => {
                    seen.insert(id);
                    result.push(id);
                    reader.read(&id, &mut bytes)?;
                    id = Tag::<H>::parse(&bytes)?.target;
                }
            }
        }
    }
    while let Some(pos) = commits.pop() {
        let id = history.id(pos)?;
        if !seen.insert(id) {
            continue;
        }
        result.push(id);
        let commit = history.get(pos)?;
        trees.push(commit.tree);
        commits.extend(commit.parents.iter().copied());
    }
    while let Some(tree) = trees.pop() {
        if !seen.insert(tree) {
            continue;
        }
        result.push(tree);
        if reader.read(&tree, &mut bytes)? != ObjectKind::Tree {
            return Err(Error::corrupt("expected tree"));
        }
        for entry in fori_diff::TreeIter::<H>::new(&bytes) {
            let item = entry?.item;
            match item.mode {
                0o040000 => trees.push(item.id),
                0o160000 => (),
                _ if seen.insert(item.id) => result.push(item.id),
                _ => (),
            }
        }
    }
    Ok(result)
}
