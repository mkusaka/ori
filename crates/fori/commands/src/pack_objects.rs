use crate::{Context, ExitStatus, ranges, revision};
use fori_core::{Error, FileMode, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256, TempFile};
use fori_history::{History, Tag};
use fori_odb::{ObjectStore, PackOptions, ReceiveOptions};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io::{self, BufRead, Seek};
use std::os::unix::ffi::OsStrExt;

#[derive(Default)]
struct Plan {
    opts: PackOptions,
    stdout: bool,
    revs: bool,
    all: bool,
    unpacked: bool,
    incremental: bool,
    include_tag: bool,
    progress: bool,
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
            b"--unpacked" => {
                plan.unpacked = true;
                plan.revs = true;
            }
            b"--incremental" => plan.incremental = true,
            b"--thin" => opts.thin = true,
            b"--delta-base-offset" => opts.delta_base_offset = true,
            b"--no-delta-base-offset" => opts.delta_base_offset = false,
            b"--no-reuse-delta" => opts.reuse_deltas = false,
            b"--no-reuse-object" => {
                opts.reuse_objects = false;
                opts.reuse_deltas = false;
            }
            b"--quiet" | b"-q" | b"--no-progress" => plan.progress = false,
            b"--progress" => plan.progress = true,
            b"--include-tag" => plan.include_tag = true,
            b"--no-include-tag" => plan.include_tag = false,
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
    if !plan.stdout && ctx.repo.config.integer("pack.packsizelimit", 0)? != 0 {
        return Err(Error::unsupported("split output packs"));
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
    names: HashMap<Id<H>, u32>,
}

// Git pack-objects.h, pack_name_hash v1. Carry the prefix through the
// tree stack so hashing a leaf never needs the complete path.
pub(super) fn name_hash(prefix: u32, path: &[u8]) -> u32 {
    path.iter()
        .filter(|b| !b.is_ascii_whitespace())
        .fold(prefix, |hash, &b| (hash >> 2).wrapping_add(u32::from(b) << 24))
}

fn produce<H: HashKind>(ctx: &mut Context<'_>, plan: Plan) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    let selection = select(ctx, &store, &plan, io::stdin().lock())?;
    if plan.progress && !selection.ids.is_empty() {
        let count = selection.ids.iter().collect::<HashSet<_>>().len();
        eprintln!("Enumerating objects: {}, done.", selection.ids.len());
        progress("Counting", count);
    }
    let stats = if let Some(mut name) = plan.prefix {
        let storage = ctx.storage()?;
        let mut file = TempFile::new(&ctx.repo.layout.objects_dir, FileMode::ReadOnly)?;
        let (checksum, stats) = store.write_named_pack_stats(
            &selection.ids,
            &[],
            &selection.names,
            &plan.opts,
            io::BufWriter::new(&mut file),
        )?;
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
        stats
    } else {
        store.write_named_pack_stats(&selection.ids, &selection.bases, &selection.names, &plan.opts, &mut ctx.out)?.1
    };
    if plan.progress {
        if stats.candidates > 1 {
            progress("Compressing", stats.candidates);
        }
        eprintln!(
            "Total {} (delta {}), reused {} (delta {}), pack-reused 0 (from 0)",
            stats.objects, stats.deltas, stats.reused, stats.reused_deltas
        );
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
    let packed = (plan.unpacked || plan.incremental).then(|| store.pack_membership()).transpose()?;
    let include = |id: &Id<H>| -> Result<bool> {
        match &packed {
            Some(in_pack) => Ok(!in_pack(id)?),
            None => Ok(true),
        }
    };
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
        let raw = line.as_slice();
        let line = raw.strip_suffix(b"\n").unwrap_or(raw);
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
                let rev = revision::resolve::<H>(ctx, name.unwrap_or(line)).map_err(|error| {
                    if matches!(error.reason(), fori_core::Reason::Invalid(_) | fori_core::Reason::Missing(_)) {
                        Error::invalid(format!("bad revision '{}'", String::from_utf8_lossy(line)))
                    } else {
                        error
                    }
                })?;
                if inverted ^ name.is_some() {
                    selection.bases.push(rev.id);
                } else {
                    selection.ids.push(rev.id);
                }
            }
        } else {
            // An ID has fixed width. Validate its separator without
            // scanning the same hexadecimal digits twice.
            let base = line.strip_prefix(b"-");
            let garbage =
                || Error::invalid(format!("expected object ID, got garbage:\n {}", String::from_utf8_lossy(raw)));
            let (hex, name) = base.unwrap_or(line).split_at_checked(2 * H::LEN).ok_or_else(garbage)?;
            let id = Id::from_hex(hex).ok_or_else(garbage)?;
            if name.first().is_some_and(|b| !b.is_ascii_whitespace()) {
                return Err(garbage());
            }
            if base.is_none() && plan.incremental && !include(&id)? {
                continue;
            }
            if !name.is_empty() {
                selection.names.entry(id).or_insert_with(|| name_hash(0, name));
            }
            if base.is_some() {
                selection.bases.push(id);
            } else {
                selection.ids.push(id);
            }
        }
    }
    if let Some(mut history) = history {
        selection.ids.extend(range.tips);
        selection.bases.extend(range.negative);
        // With only explicit tree/blob wants there is no positive commit
        // walk. A negotiated common commit says nothing about which blobs
        // a partial client has. Explicit negative trees/blobs still prune.
        if !selection.bases.is_empty() && !selection.ids.is_empty() {
            let mut reader = store.reader();
            let mut direct = true;
            for id in &selection.ids {
                if !matches!(reader.header(id)?.0, ObjectKind::Blob | ObjectKind::Tree) {
                    direct = false;
                    break;
                }
            }
            if direct {
                let mut bytes = Vec::new();
                let mut kept = 0;
                for i in 0..selection.bases.len() {
                    let id = selection.bases[i];
                    let kind = match reader.header(&id)?.0 {
                        ObjectKind::Tag => fori_history::peel(store, id, fori_history::Peel::Tags, &mut bytes)?.1,
                        kind => kind,
                    };
                    if kind != ObjectKind::Commit {
                        selection.bases[kept] = id;
                        kept += 1;
                    }
                }
                selection.bases.truncate(kept);
            }
        }
        let mut seen = HashSet::new();
        selection.bases = walk(
            store,
            &mut history,
            &selection.bases,
            &mut seen,
            plan.opts.thin.then_some(&mut selection.names),
            |_| Ok(true),
            false,
        )?;
        selection.ids =
            walk(store, &mut history, &selection.ids, &mut seen, Some(&mut selection.names), include, plan.unpacked)?;
    }
    if plan.include_tag && !selection.ids.is_empty() {
        include_tags(ctx, store, &mut selection.ids, |id| Ok(!plan.incremental || include(id)?))?;
    }
    Ok(selection)
}

fn progress(phase: &str, count: usize) {
    if count == 0 {
        return;
    }
    let mut last = None;
    for percentage in 0..=100u128 {
        let n = (percentage * count as u128).div_ceil(100).max(1);
        if last != Some(n) {
            let percent = n * 100 / count as u128;
            eprint!("{phase} objects: {percent:3}% ({n}/{count})\r");
            last = Some(n);
        }
    }
    eprintln!("{phase} objects: 100% ({count}/{count}), done.");
}

// Only the peeled target decides membership. A nested tag can name an
// intermediate tag that has no ref of its own.
fn include_tags<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    ids: &mut Vec<Id<H>>,
    include: impl Fn(&Id<H>) -> Result<bool>,
) -> Result<()> {
    let mut selected: HashSet<_> = ids.iter().copied().collect();
    let mut reader = store.reader();
    let mut bytes = Vec::new();
    let mut chain = Vec::new();
    let mut visiting = HashSet::new();
    ranges::ref_pages(revision::refs::<H>(&ctx.repo.layout)?.as_ref(), b"refs/tags/", |page| {
        for row in page.rows() {
            let mut id = row.id;
            if selected.contains(&id) || reader.header(&id)?.0 != ObjectKind::Tag {
                continue;
            }
            chain.clear();
            visiting.clear();
            loop {
                if !visiting.insert(id) || reader.read(&id, &mut bytes)? != ObjectKind::Tag {
                    return Err(Error::corrupt("invalid tag chain"));
                }
                chain.push(id);
                let tag = Tag::<H>::parse(&bytes)?;
                id = tag.target;
                if tag.kind != ObjectKind::Tag {
                    break;
                }
            }
            if selected.contains(&id) {
                for &tag in &chain {
                    if include(&tag)? && selected.insert(tag) {
                        ids.push(tag);
                    }
                }
            }
        }
        Ok(())
    })
}

pub(crate) fn closure<H: HashKind>(
    store: &ObjectStore<H>,
    history: &mut History<'_, H>,
    roots: &[Id<H>],
    seen: &mut HashSet<Id<H>>,
) -> Result<Vec<Id<H>>> {
    walk(store, history, roots, seen, None, |_| Ok(true), false)
}

fn walk<H: HashKind>(
    store: &ObjectStore<H>,
    history: &mut History<'_, H>,
    roots: &[Id<H>],
    seen: &mut HashSet<Id<H>>,
    mut names: Option<&mut HashMap<Id<H>, u32>>,
    include: impl Fn(&Id<H>) -> Result<bool>,
    unpacked: bool,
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
                    trees.push((id, 0));
                    break;
                }
                ObjectKind::Blob => {
                    seen.insert(id);
                    if include(&id)? {
                        result.push(id);
                    }
                    break;
                }
                ObjectKind::Tag => {
                    seen.insert(id);
                    if include(&id)? {
                        result.push(id);
                    }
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
        let commit = history.get(pos)?;
        let show = include(&id)?;
        if show {
            result.push(id);
        }
        // --unpacked skips a packed commit's tree, but not its parents.
        // --incremental filters the output without pruning the walk.
        if show || !unpacked {
            trees.push((commit.tree, 0));
        }
        commits.extend(commit.parents.iter().copied());
    }
    if names.is_some() {
        trees.reverse();
    }
    while let Some((tree, prefix)) = trees.pop() {
        if !seen.insert(tree) {
            continue;
        }
        if include(&tree)? {
            result.push(tree);
            if prefix != 0
                && let Some(hints) = &mut names
            {
                hints.insert(tree, prefix);
            }
        }
        if reader.read(&tree, &mut bytes)? != ObjectKind::Tree {
            return Err(Error::corrupt("expected tree"));
        }
        for entry in fori_diff::TreeIter::<H>::new(&bytes) {
            let entry = entry?;
            let item = entry.item;
            match item.mode {
                0o040000 => {
                    let path = if names.is_some() { name_hash(name_hash(prefix, entry.name), b"/") } else { 0 };
                    trees.push((item.id, path));
                }
                0o160000 => (),
                _ if seen.insert(item.id) && include(&item.id)? => {
                    result.push(item.id);
                    if let Some(hints) = &mut names {
                        hints.insert(item.id, name_hash(prefix, entry.name));
                    }
                }
                _ => (),
            }
        }
    }
    Ok(result)
}
