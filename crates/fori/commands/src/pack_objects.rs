use crate::{Context, ExitStatus, ranges, revision};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256};
use fori_history::{History, Tag};
use fori_net::protocol::BlobFilter;
use fori_odb::{ObjectStore, PackOptions};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io::{self, BufRead};
use std::os::unix::ffi::OsStrExt;

#[derive(Default)]
struct Plan {
    opts: PackOptions,
    stdout: bool,
    revs: bool,
    shallow: bool,
    ignore_shallow_file: bool,
    all: bool,
    unpacked: bool,
    incremental: bool,
    include_tag: bool,
    filter: Option<BlobFilter>,
    index_v1: bool,
    index_offset_limit: Option<u32>,
    bitmaps: bool,
    progress: bool,
    prefix: Option<OsString>,
    limit: u64,
}
mod coverage;
mod named;

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    run_with_boundary(ctx, args, false)
}

fn nonnegative(value: &[u8]) -> Result<usize> {
    if let Some(negative) = value.strip_prefix(b"-") {
        revision::number(negative)?;
        Ok(0)
    } else {
        revision::number(value)
    }
}

pub(super) fn run_with_boundary(
    ctx: &mut Context<'_>,
    args: &[OsString],
    ignore_shallow_file: bool,
) -> Result<ExitStatus> {
    // The receiver needs the parents and trees named by the packed bytes,
    // not those of a replacement visible only in the sending repository.
    ctx.repo.no_replace_objects = true;
    let storage = ctx.storage()?;
    let mut plan = Plan {
        ignore_shallow_file,
        bitmaps: ctx.repo.config.boolean("pack.usebitmaps", true)?,
        index_v1: match ctx.repo.config.integer("pack.indexversion", 2)? {
            0 | 1 => true,
            2 => false,
            _ => return Err(Error::invalid("invalid pack.indexVersion")),
        },
        ..Default::default()
    };
    let opts = &mut plan.opts;
    opts.compression = storage.pack_compression;
    opts.threads = storage.pack_threads.unwrap_or(0);
    opts.window = usize::try_from(ctx.repo.config.integer("pack.window", 10)?.max(0))
        .map_err(|_| Error::invalid("pack.window"))?;
    opts.depth =
        usize::try_from(ctx.repo.config.integer("pack.depth", 50)?).map_err(|_| Error::invalid("pack.depth"))?;
    for arg in args {
        match arg.as_bytes() {
            b"--stdout" => plan.stdout = true,
            b"--revs" => plan.revs = true,
            b"--shallow" => plan.shallow = true,
            b"--no-use-bitmap-index" => plan.bitmaps = false,
            b"--all" => {
                plan.all = true;
                plan.revs = true;
            }
            b"--unpacked" => {
                plan.unpacked = true;
                plan.revs = true;
            }
            b"--incremental" => plan.incremental = true,
            b"--thin" => {
                opts.thin = true;
                plan.revs = true;
            }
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
            b"--no-filter" => plan.filter = None,
            bytes if let Some(raw) = bytes.strip_prefix(b"--filter=") => {
                if plan.filter.is_some() {
                    return Err(Error::unsupported("combined pack filters"));
                }
                plan.filter = Some(crate::transfer::receive::blob_filter(raw)?);
            }
            bytes if let Some(raw) = bytes.strip_prefix(b"--max-pack-size=") => {
                plan.limit = u64::try_from(revision::number(raw)?).map_err(|_| Error::invalid("invalid pack size"))?;
            }
            bytes if let Some(raw) = bytes.strip_prefix(b"--index-version=") => {
                plan.index_v1 = crate::index_pack::index_version(raw, true, &mut plan.index_offset_limit)?;
            }
            b"--no-path-walk" => (), // This traversal already walks revisions, not path groups.
            bytes if let Some(value) = bytes.strip_prefix(b"--window=") => opts.window = nonnegative(value)?,
            bytes if let Some(value) = bytes.strip_prefix(b"--depth=") => opts.depth = nonnegative(value)?,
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
    if plan.filter.is_some() {
        if !plan.stdout || !plan.revs || plan.incremental || plan.unpacked || plan.all {
            return Err(Error::unsupported("pack filter outside protocol revisions"));
        }
        // A partial receiver may not have the blobs below its common
        // commits. Keep this pack independent of external delta bases.
        opts.thin = false;
        plan.bitmaps = false;
    }
    if plan.shallow || ignore_shallow_file {
        if !plan.stdout || !plan.revs || !plan.shallow || plan.all {
            return Err(Error::unsupported("shallow pack without protocol revisions"));
        }
        // A bitmap for the repository does not describe the client's boundary.
        plan.bitmaps = false;
    }
    if plan.stdout == plan.prefix.is_some() || (opts.thin && !plan.stdout) {
        return Ok(ExitStatus::Usage);
    }
    if plan.stdout && plan.limit != 0 {
        return Err(Error::invalid("--max-pack-size cannot be used to build a pack for transfer"));
    }
    if !plan.stdout && plan.limit == 0 {
        plan.limit = u64::try_from(ctx.repo.config.integer("pack.packsizelimit", 0)?)
            .map_err(|_| Error::invalid("invalid pack.packSizeLimit"))?;
    }
    if (1..1_048_576).contains(&plan.limit) {
        eprintln!("warning: minimum pack size limit is 1 MiB");
        plan.limit = 1_048_576;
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
    let metrics = fori_core::trace::wants_metrics();
    let bitmap_reuse = (plan.progress || metrics)
        && plan.stdout
        && plan.revs
        && !plan.unpacked
        && !plan.incremental
        && plan.bitmaps
        && match ctx.repo.config.get("pack.allowpackreuse") {
            Some(value) if value.eq_ignore_ascii_case(b"single") || value.eq_ignore_ascii_case(b"multi") => true,
            _ if plan.progress => ctx.repo.config.boolean("pack.allowpackreuse", true)?,
            // Diagnostics must not introduce a failure on a quiet write.
            _ => ctx.repo.config.boolean("pack.allowpackreuse", true).unwrap_or(false),
        };
    let selection = {
        let _enumerate = fori_core::trace::region("pack-objects", "enumerate-objects");
        select(ctx, &store, &plan, io::stdin().lock())?
    };
    if plan.progress && !selection.ids.is_empty() {
        let count = selection.ids.iter().collect::<HashSet<_>>().len();
        eprintln!("Enumerating objects: {}, done.", selection.ids.len());
        progress("Counting", count);
    }
    let write = fori_core::trace::region("pack-objects", "write-pack-file");
    let stats = if let Some(name) = &plan.prefix {
        named::write(ctx, &store, &plan, name, selection)?
    } else {
        store.write_named_pack_stats(&selection.ids, &selection.bases, &selection.names, &plan.opts, &mut ctx.out)?.1
    };
    fori_core::trace::number("pack-objects", "write_pack_file/wrote", stats.objects);
    drop(write);
    if plan.progress || metrics {
        if plan.progress && stats.candidates > 1 {
            progress("Compressing", stats.candidates);
        }
        // Whole-pack reuse is disjoint from ordinary compressed entry
        // reuse. Only count bytes the writer actually copied, and only
        // when a complete type bitmap covers that exact source pack.
        let full = bitmap_reuse
            && stats
                .full_run
                .is_some_and(|sum| coverage::covered(&store, &ctx.repo.layout.objects_dir, sum, stats.reused));
        let (packed, deltas) = if full { (stats.reused, stats.reused_deltas) } else { (0, 0) };
        let written_deltas = stats.deltas.saturating_sub(deltas);
        let reused = stats.reused.saturating_sub(packed);
        let reused_deltas = stats.reused_deltas.saturating_sub(deltas);
        let packs = usize::from(full);
        if plan.progress {
            eprintln!(
                "Total {} (delta {written_deltas}), reused {reused} (delta {reused_deltas}), pack-reused {packed} (from {packs})",
                stats.objects
            );
        }
        if metrics {
            for (key, n) in [
                ("written", stats.objects),
                ("written/delta", written_deltas),
                ("reused", reused),
                ("reused/delta", reused_deltas),
                ("pack-reused", packed),
                ("packs-reused", packs),
            ] {
                fori_core::trace::number("pack-objects", key, n);
            }
        }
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
    let mut shallow = if plan.shallow {
        let mut overrides = fori_history::Overrides::default();
        ranges::read_grafts(ctx, &mut overrides)?;
        if !plan.ignore_shallow_file {
            overrides.read_shallow(&ranges::optional(&ctx.repo.layout.common_dir.join("shallow"))?)?;
        }
        Some(overrides)
    } else {
        None
    };
    let mut history = if plan.revs && !plan.shallow { Some(ranges::history(ctx, store)?) } else { None };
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
        if let Some(boundary) = &mut shallow {
            // upload-pack supplies the complete negotiated set, including
            // new roots that were not shallow in the source repository.
            if line.is_empty() {
                break;
            }
            if let Some(raw) = line.strip_prefix(b"--shallow ") {
                boundary.shallow(Id::from_hex(raw).ok_or_else(|| Error::invalid("invalid shallow commit"))?);
            } else if line == b"--not" {
                inverted = !inverted;
            } else {
                let negative = line.strip_prefix(b"^");
                let id = Id::from_hex(negative.unwrap_or(line))
                    .ok_or_else(|| Error::invalid("expected a protocol object ID"))?;
                if inverted ^ negative.is_some() {
                    selection.bases.push(id);
                } else {
                    selection.ids.push(id);
                }
            }
        } else if let Some(history) = &mut history {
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
    if let Some(mut history) = history.or_else(|| shallow.map(|boundary| History::new(store, boundary))) {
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
        let haves = std::mem::take(&mut selection.bases);
        let excluded = walk(
            store,
            &mut history,
            &haves,
            &mut seen,
            (plan.opts.thin && plan.bitmaps).then_some(&mut selection.names),
            |_| Ok(true),
            Walk::Have,
        )?;
        // Exclusion needs the entire HAVE closure. Without bitmap reuse,
        // only the boundary trees are candidates for external deltas; do
        // not let an unrelated buried ancestor influence compression.
        selection.bases = if plan.opts.thin && !plan.bitmaps {
            drop(excluded);
            walk(
                store,
                &mut history,
                &haves,
                &mut HashSet::new(),
                Some(&mut selection.names),
                |_| Ok(true),
                Walk::Boundary,
            )?
        } else {
            excluded
        };
        let mode = match plan.filter {
            Some(filter) => Walk::Filtered(filter),
            None if plan.unpacked => Walk::Unpacked,
            None => Walk::Required,
        };
        selection.ids =
            walk(store, &mut history, &selection.ids, &mut seen, Some(&mut selection.names), include, mode)?;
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
    walk(store, history, roots, seen, None, |_| Ok(true), Walk::Required)
}

enum Walk {
    Required,
    Filtered(BlobFilter),
    Unpacked,
    Have,
    Boundary,
}
impl Walk {
    // A peer's negative tip need not have a complete local closure. Do
    // not nominate an absent ancestor as a thin base, or suppress errors
    // if the same object is required by a positive traversal.
    fn unavailable(&self, error: &Error) -> bool {
        matches!(self, Self::Have | Self::Boundary) && matches!(error.reason(), fori_core::Reason::Missing(_))
    }
}

fn walk<H: HashKind>(
    store: &ObjectStore<H>,
    history: &mut History<'_, H>,
    roots: &[Id<H>],
    seen: &mut HashSet<Id<H>>,
    mut names: Option<&mut HashMap<Id<H>, u32>>,
    include: impl Fn(&Id<H>) -> Result<bool>,
    mode: Walk,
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
        let commit = match history.get(pos) {
            Err(error) if mode.unavailable(&error) => {
                seen.remove(&id);
                continue;
            }
            result => result?,
        };
        let show = include(&id)?;
        if show {
            result.push(id);
        }
        // --unpacked skips a packed commit's tree, but not its parents.
        // --incremental filters the output without pruning the walk.
        if show || !matches!(mode, Walk::Unpacked) {
            trees.push((commit.tree, 0));
        }
        if !matches!(mode, Walk::Boundary) {
            commits.extend(commit.parents.iter().copied());
        }
    }
    if names.is_some() {
        trees.reverse();
    }
    while let Some((tree, prefix)) = trees.pop() {
        if !seen.insert(tree) {
            continue;
        }
        match reader.read(&tree, &mut bytes) {
            Err(error) if mode.unavailable(&error) => {
                seen.remove(&tree);
                continue;
            }
            Err(error) if matches!(error.reason(), fori_core::Reason::Missing(_)) => {
                return Err(Error::invalid(format!("bad tree object {tree}")));
            }
            Err(error) => return Err(error),
            Ok(ObjectKind::Tree) => (),
            Ok(_) => return Err(Error::corrupt("expected tree")),
        }
        if include(&tree)? {
            result.push(tree);
            if prefix != 0
                && let Some(hints) = &mut names
            {
                hints.insert(tree, prefix);
            }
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
                    // Only tree edges are filtered. Explicit wants (including
                    // targets of annotated tags) were emitted above.
                    match mode {
                        Walk::Filtered(BlobFilter::Omit) => continue,
                        Walk::Filtered(BlobFilter::Limit(limit)) if reader.header(&item.id)?.1 >= limit => continue,
                        _ => (),
                    }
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
