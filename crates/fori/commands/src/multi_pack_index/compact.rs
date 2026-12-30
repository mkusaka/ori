//! Collapse a contiguous range without changing the pack selected for any row.
use super::{
    Bitmaps, Context, Error, ExitStatus, FileMode, HashKind, HashMap, HashSet, Lock, ObjectStore, PackIndex, Path,
    Result, Stamp, Write, capture_layer, check_files, fs, index_inputs, publish_layer,
};
use fori_core::Id;
use std::path::PathBuf;

pub(super) struct Range<'a> {
    pub from: &'a [u8],
    pub to: &'a [u8],
    pub bitmap: bool,
    pub detached: bool,
    pub incremental: bool,
    pub base: Option<&'a [u8]>,
}

struct Bounds<'a, H: HashKind> {
    names: &'a [Id<H>],
    keep: usize,
    from: usize,
    to: usize,
}

fn changed() -> Error {
    Error::invalid("MIDX inputs changed during compaction")
}

pub(super) fn run<H: HashKind>(ctx: &mut Context<'_>, root: &Path, range: Range<'_>) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    let storage = ctx.storage()?;
    let dir = root.join("pack");
    let layers = dir.join("multi-pack-index.d");
    let chain = layers.join("multi-pack-index-chain");
    let flat = dir.join("multi-pack-index");
    if storage.shared_repository != 0 || !store.dirs().any(|p| p == root) || Stamp::get(&flat)?.is_some() {
        return Err(Error::unsupported("shared, unknown or flat MIDX compaction"));
    }
    let missing = |raw: &[u8]| Error::invalid(format!("could not find MIDX: {}", String::from_utf8_lossy(raw)));
    if !layers.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Err(missing(range.from));
    }
    let prior = Stamp::get(&chain)?.ok_or_else(|| missing(range.from))?;
    let data = fs::read(&chain).map_err(|e| Error::io("read", &chain, e))?;
    let names = data
        .split_inclusive(|&b| b == b'\n')
        .map(|line| Id::<H>::parse(line.strip_suffix(b"\n").ok_or_else(changed)?))
        .collect::<Result<Vec<_>>>()?;
    let position = |raw: &[u8]| names.iter().position(|sum| sum.hex().as_bytes() == raw);
    let from = position(range.from).ok_or_else(|| missing(range.from))?;
    let to = position(range.to).ok_or_else(|| missing(range.to))?;
    if from == to {
        return Err(Error::invalid("MIDX compaction endpoints must be unique"));
    }
    if from > to {
        return Err(Error::invalid(format!(
            "MIDX {} must be an ancestor of {}",
            String::from_utf8_lossy(range.from),
            String::from_utf8_lossy(range.to)
        )));
    }
    match ctx.repo.config.integer("midx.version", 2)? {
        2 => (),
        1 => return Err(Error::invalid("cannot perform MIDX compaction with v1 format")),
        _ => return Err(Error::invalid("unknown MIDX version")),
    }
    let mut keep = from;
    if let Some(raw) = range.base {
        keep = if raw == b"none" {
            0
        } else if let Some(i) = position(raw).filter(|&i| i < from) {
            i + 1
        } else {
            let _ = writeln!(
                std::io::stderr().lock(),
                "error: could not find base MIDX '{}'",
                String::from_utf8_lossy(raw)
            );
            return Ok(ExitStatus::Code(255));
        };
    }
    // Plain layers address their own packs and rows. Only an attached
    // shorter prefix shifts global positions in the surviving suffix.
    let shifts = range.incremental && !range.detached && keep < from;
    let mut pinned = Vec::new();
    for (i, sum) in names.iter().enumerate() {
        capture_layer(&layers, *sum, &mut pinned, shifts && i > to)?;
    }
    let mut packs = index_inputs::<H>(&dir)?;
    let bounds = Bounds { names: &names, keep, from, to };
    let super::chain::Layer { sum, bytes, bitmap, order } =
        prepare(ctx, &store, root, &pinned, &mut packs, bounds, &range)?;
    if range.bitmap && bitmap.is_none() {
        return Ok(super::bitmap_failure());
    }
    let target = if range.incremental { &layers } else { &dir };
    let cache = ctx.repo.config.boolean("pack.writebitmaphashcache", false)?;
    let bitmap = super::layer_bitmap(target, sum, bitmap, &order, cache)?;
    let check = |files: &[(PathBuf, Option<Stamp>)], installed| -> Result<()> {
        if !prior.matches(&chain) || Stamp::get(&flat)? != installed || !packs.iter().all(|p| p.unchanged()) {
            return Err(changed());
        }
        check_files(files)
    };
    let sync = storage.fsync_pack_metadata.then_some(storage.fsync_method);
    let mut lock = Lock::take(&chain, FileMode::Normal)?;
    let _flat = Lock::take(&flat, FileMode::Normal)?.close()?;
    check(&pinned, None)?;
    let old_count = pinned.len();
    let index = range.incremental.then_some(bytes.as_slice());
    let reverse = super::layer_reverse(target, sum, order)?;
    let output =
        publish_layer(target, sum, index, bitmap.as_deref(), reverse.as_deref(), sync, || check(&pinned, None))?;
    pinned.extend(output);
    if !range.incremental {
        // Publish without clobbering a competing flat index. Keep both locks
        // through removal of the captured chain and only its named files.
        let _guard = lock.close()?;
        let mut staged = fori_core::TempFile::new(&dir, FileMode::Normal)?;
        staged.write_all(&bytes).map_err(|e| Error::io("write", &flat, e))?;
        if let Some(method) = sync {
            fori_core::fsync_with(staged.file(), method).map_err(|e| Error::io("sync", &flat, e))?;
        }
        let written = staged.file().metadata().map_err(|e| Error::io("stat", &flat, e))?;
        check(&pinned, None)?;
        staged.persist_new(&flat)?;
        let installed = Stamp::get(&flat)?.filter(|s| s.published_from(&written)).ok_or_else(changed)?;
        // Linking changes ctime, so identity and restored mtime cannot rule out an in-place edit.
        if fs::read(&flat).map_err(|e| Error::io("read", &flat, e))? != bytes {
            return Err(changed());
        }
        check(&pinned, Some(installed))?;
        let mut output = pinned.split_off(old_count);
        output.push((flat, Some(installed)));
        let old = pinned.into_iter().filter_map(|(path, stamp)| stamp.map(|s| (path, s)));
        super::retire_index(std::iter::once((chain, prior)).chain(old), |_| check_files(&output))?;
    } else if range.detached {
        let _guard = lock.close()?;
        check(&pinned, None)?;
        ctx.line(sum.hex().as_bytes())?;
    } else {
        for id in names.iter().take(keep).chain([&sum]).chain(names.iter().skip(to + 1)) {
            writeln!(lock, "{id}").map_err(|e| Error::io("write", &chain, e))?;
        }
        if let Some(method) = sync {
            fori_core::fsync_with(lock.file(), method).map_err(|e| Error::io("sync", &chain, e))?;
        }
        let lock = lock.close()?;
        check(&pinned, None)?;
        lock.commit()?;
    }
    Ok(ExitStatus::Success)
}

fn prepare<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    root: &Path,
    pinned: &[(PathBuf, Option<Stamp>)],
    packs: &mut Vec<super::Pack<H>>,
    Bounds { names, keep, from, to }: Bounds<'_, H>,
    options: &Range<'_>,
) -> Result<super::chain::Layer<H>> {
    let bitmap = options.bitmap;
    let mut limits = Vec::new();
    let paths = store.multi_pack_layout(root, |id, rows, count| limits.push((id, rows, count)))?;
    if !limits.iter().map(|e| e.0).eq(names.iter().copied()) {
        return Err(changed());
    }
    let all = paths.iter().map(PathBuf::as_path).collect::<HashSet<_>>();
    packs.retain(|p| all.contains(p.path.as_path()));
    if packs.len() != paths.len() || all.len() != paths.len() {
        return Err(changed());
    }
    let slots = packs.iter().map(|p| (&p.path, &p.catalog)).collect::<HashMap<_, _>>();
    let mut selected = HashMap::new();
    let mut ids = Vec::new();
    let mut invalid = false;
    // Source rows and preferred packs use the original prefix. Only the
    // retained prefix contributes positions or closure to the new layer.
    let rows_before = |end| limits.iter().take(end).map(|e| e.1).sum::<usize>();
    let start = rows_before(from);
    let retained = if options.incremental { rows_before(keep) } else { 0 };
    let mut seen = 0;
    let external = super::reverse_files(pinned.iter().filter_map(|(path, stamp)| stamp.map(|s| (path, s))));
    let prefix = store.visit_multi_pack_prefix_paths(root, names.get(to).copied(), bitmap, external, |id, path| {
        if seen >= start {
            ids.push(id);
        }
        if let Some(&owner) = all.get(path) {
            invalid |= selected.insert(id, owner).is_some();
        } else {
            invalid = true;
        }
        seen += 1;
    })?;
    let order = bitmap.then_some(prefix.order.map_err(|_| Error::invalid("could not determine preferred pack"))?);
    if invalid || !paths.starts_with(&prefix.paths) {
        return Err(changed());
    }
    // Each bitmapped layer starts with its preferred pack. Other packs
    // follow in that layer's PNAM order, not a global lexical sort.
    let mut row = 0;
    let mut rest = paths.as_slice();
    let mut indexes = Vec::new();
    for (i, &(_, rows, count)) in limits.iter().take(to + 1).enumerate() {
        let (group, tail) = rest.split_at_checked(count).ok_or_else(changed)?;
        rest = tail;
        if i >= from {
            let preferred = if let Some(order) = &order {
                let owner = *selected.get(order.get(row).ok_or_else(changed)?).ok_or_else(changed)?;
                Some(group.iter().find(|p| p.as_path() == owner).ok_or_else(changed)?)
            } else {
                None
            };
            for path in preferred.into_iter().chain(group.iter().filter(|p| Some(*p) != preferred)) {
                indexes.push((path, *slots.get(path).ok_or_else(changed)?));
            }
        }
        row += rows;
    }
    if seen != row {
        return Err(changed());
    }
    let positions = indexes.iter().enumerate().map(|(i, (path, _))| (path.as_path(), i)).collect::<HashMap<_, _>>();
    let owners = ids
        .iter()
        .map(|id| {
            let path = selected.get(id).ok_or_else(changed)?;
            Ok((*id, *positions.get(path).ok_or_else(changed)?))
        })
        .collect::<Result<HashMap<_, _>>>()?;
    drop(selected);
    ids.sort_unstable();
    let mut inverse = Vec::new();
    let bytes = PackIndex::encode_compacted_layer(
        indexes.iter().map(|(_, p)| *p),
        &owners,
        bitmap.then_some((retained, &mut inverse)),
    )?;
    let sum = Id::<H>::from_bytes(bytes.get(bytes.len().saturating_sub(H::LEN)..).ok_or_else(changed)?)
        .ok_or_else(changed)?;
    let bitmap = if let Some(order) = order {
        let (base, suffix) = order.split_at_checked(start).ok_or_else(changed)?;
        if !inverse.iter().filter_map(|&i| ids.get(i)).eq(suffix) || crate::fsck::has_promisor(ctx)? {
            return Err(Error::unsupported("incomplete or reordered MIDX bitmap"));
        }
        if options.incremental {
            Bitmaps::layer(ctx, store, base.get(..retained).ok_or_else(changed)?, &ids, None)?
        } else {
            Bitmaps::for_midx(ctx, store, &ids, &[], None)?
        }
    } else {
        None
    };
    Ok(super::chain::Layer { sum, bytes, bitmap, order: inverse })
}
