use crate::effects::bitmap::Sidecar;
use crate::prune_packed::{Pack, Stamp, index_inputs, midx_catalogs as catalogs};
use crate::repack::bitmap::Bitmaps;
use crate::{Context, ExitStatus, repack};
use fori_core::{Error, FileDigest, FileMode, Format, HashKind, Lock, Reason, Result, Sha1, Sha256};
use fori_odb::{ObjectStore, PackIndex, PackOptions};
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

mod chain;
mod compact;

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut dir = None;
    let mut action: Option<&[u8]> = None;
    let mut bitmap = false;
    let mut progress = false;
    let mut stdin_packs = false;
    let mut incremental = false;
    let mut detached = false;
    let mut base = None;
    let mut preferred = None;
    let mut snapshot = None;
    let mut batch = 0;
    let mut endpoints = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            b"--progress" | b"--no-progress" => progress = arg == "--progress",
            b"--stdin-packs" | b"--no-stdin-packs" if action == Some(b"write") => stdin_packs = arg == "--stdin-packs",
            b"--object-dir" => {
                let Some(value) = args.next() else { return Ok(ExitStatus::Usage) };
                dir = Some(object_dir(&ctx.cwd, value)?);
            }
            value if value.starts_with(b"--object-dir=") => {
                let value = OsStr::from_bytes(value.strip_prefix(b"--object-dir=").unwrap_or_default());
                dir = Some(object_dir(&ctx.cwd, value)?);
            }
            b"--no-object-dir" => dir = None,
            b"write" | b"compact" | b"verify" | b"expire" | b"repack" if action.is_none() => {
                fori_core::trace::mode(&arg.to_string_lossy());
                action = Some(arg.as_bytes());
            }
            b"--incremental" | b"--no-incremental" if matches!(action, Some(b"write" | b"compact")) => {
                incremental = arg == "--incremental"
            }
            b"--no-write-chain-file" | b"--write-chain-file" if matches!(action, Some(b"write" | b"compact")) => {
                detached = arg == "--no-write-chain-file"
            }
            b"--base" if matches!(action, Some(b"write" | b"compact")) => {
                let Some(value) = args.next() else { return Ok(ExitStatus::Usage) };
                base = Some(value.as_bytes());
            }
            value if matches!(action, Some(b"write" | b"compact")) && value.starts_with(b"--base=") => {
                base = value.strip_prefix(b"--base=")
            }
            value if action == Some(b"repack") && (value == b"--batch-size" || value.starts_with(b"--batch-size=")) => {
                let Some(raw) = value.strip_prefix(b"--batch-size=").or_else(|| args.next().map(|s| s.as_bytes()))
                else {
                    return Ok(ExitStatus::Usage);
                };
                let Some(size) = fori_repo::config_integer(raw).ok().and_then(|n| u64::try_from(n).ok()) else {
                    let _ = writeln!(
                        io::stderr().lock(),
                        "error: option `batch-size' expects a non-negative integer value with an optional k/m/g suffix"
                    );
                    return Ok(ExitStatus::Usage);
                };
                batch = size;
            }
            b"--bitmap" | b"--no-bitmap" if matches!(action, Some(b"write" | b"compact")) => bitmap = arg == "--bitmap",
            value if action == Some(b"compact") && !value.starts_with(b"-") => endpoints.push(value),
            b"--refs-snapshot" if action == Some(b"write") => {
                let Some(value) = args.next() else { return Ok(ExitStatus::Usage) };
                snapshot = Some(ctx.cwd.join(value));
            }
            value if action == Some(b"write") && value.starts_with(b"--refs-snapshot=") => {
                snapshot = value.strip_prefix(b"--refs-snapshot=").map(|p| ctx.cwd.join(OsStr::from_bytes(p)));
            }
            b"--preferred-pack" if action == Some(b"write") => {
                let Some(value) = args.next() else { return Ok(ExitStatus::Usage) };
                preferred = Some(value.as_bytes());
            }
            value if action == Some(b"write") && value.starts_with(b"--preferred-pack=") => {
                preferred = value.strip_prefix(b"--preferred-pack=")
            }
            _ => return Err(Error::unsupported("multi-pack-index operation")),
        }
    }
    let action = match action {
        Some(b"write") if detached && !incremental => {
            return Err(Error::invalid("cannot use --no-write-chain-file without --incremental"));
        }
        Some(b"write") if base.is_some() && !detached => {
            return Err(Error::invalid("cannot use --base without --no-write-chain-file"));
        }
        Some(b"write") => {
            let options = WriteOptions { preferred, bitmap, stdin_packs, snapshot: snapshot.as_deref() };
            if incremental { Action::Layer { options, detached, base } } else { Action::Write(options) }
        }
        Some(b"compact") => {
            let [from, to] = endpoints.as_slice() else { return Ok(ExitStatus::Usage) };
            if !incremental && detached {
                return Ok(ExitStatus::Usage);
            }
            Action::Compact(compact::Range { from, to, bitmap, detached, base, incremental })
        }
        Some(b"verify") => Action::Verify,
        Some(b"expire") => Action::Expire,
        Some(b"repack") => Action::Repack(batch),
        _ => return Ok(ExitStatus::Usage),
    };
    let dir = match dir {
        Some(dir) => dir,
        None => {
            let root = &ctx.repo.layout.objects_dir;
            root.canonicalize().map_err(|e| Error::io("open object directory", root, e))?
        }
    };
    match ctx.repo.layout.format {
        Format::Sha1 => dispatch::<Sha1>(ctx, &dir, action, progress),
        Format::Sha256 => dispatch::<Sha256>(ctx, &dir, action, progress),
    }
}

fn object_dir(cwd: &Path, value: &OsStr) -> Result<std::path::PathBuf> {
    if value.is_empty() {
        return Err(Error::invalid("The empty string is not a valid path"));
    }
    let path = cwd.join(value);
    match path.canonicalize() {
        Ok(dir) => Ok(dir),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            // Git real_pathdup permits a missing final component. It cannot
            // be a known object directory; do not create it or its parent.
            if let (Some(parent), Some(name)) = (path.parent(), path.file_name())
                && let Ok(base) = parent.canonicalize()
            {
                return Ok(base.join(name));
            }
            Err(Error::io("open object directory", path, err))
        }
        Err(err) => Err(Error::io("open object directory", path, err)),
    }
}

struct WriteOptions<'a> {
    preferred: Option<&'a [u8]>,
    bitmap: bool,
    stdin_packs: bool,
    snapshot: Option<&'a Path>,
}

enum Action<'a> {
    Write(WriteOptions<'a>),
    Compact(compact::Range<'a>),
    Layer { options: WriteOptions<'a>, detached: bool, base: Option<&'a [u8]> },
    Verify,
    Expire,
    Repack(u64),
}

pub(super) fn missing_reverse<H: HashKind>(sum: fori_core::Id<H>) -> ExitStatus {
    let _ = writeln!(io::stderr().lock(), "error: could not load reverse index for MIDX {sum}");
    ExitStatus::Code(255)
}

fn bitmap_failure() -> ExitStatus {
    let _ = writeln!(io::stderr().lock(), "error: could not write multi-pack bitmap");
    ExitStatus::Code(255)
}

fn dispatch<H: HashKind>(ctx: &mut Context<'_>, dir: &Path, action: Action<'_>, progress: bool) -> Result<ExitStatus> {
    if let Action::Compact(range) = action {
        return compact::run::<H>(ctx, dir, range);
    }
    if let Action::Layer { options, detached, base } = action {
        let store = ctx.objects::<H>()?;
        if !store.dirs().any(|root| root == dir) {
            return Err(Error::unsupported("unknown MIDX object directory"));
        }
        // Automatic discovery appends to the tip. Explicit pack lists select a base.
        let requested = base.filter(|_| options.stdin_packs);
        return write_layer(ctx, &store, dir, options, detached, requested);
    }
    execute::<H>(ctx, dir, action, progress)
}

fn write_layer<H: HashKind>(
    ctx: &mut Context<'_>,
    store: &ObjectStore<H>,
    root: &Path,
    mut options: WriteOptions<'_>,
    detached: bool,
    requested: Option<&[u8]>,
) -> Result<ExitStatus> {
    let storage = ctx.storage()?;
    let dir = root.join("pack");
    let flat = dir.join("multi-pack-index");
    let layers = dir.join("multi-pack-index.d");
    let chain = layers.join("multi-pack-index-chain");
    let prior = Stamp::get(&chain)?;
    let original = Stamp::get(&flat)?;
    if storage.shared_repository != 0 || original.is_some() && (prior.is_some() || detached) {
        return Err(Error::unsupported("shared or ambiguous MIDX conversion"));
    }
    let sync = storage.fsync_pack_metadata.then_some(storage.fsync_method);
    let mut packs = index_inputs::<H>(&dir)?;
    if packs.is_empty() && !options.stdin_packs {
        let _ = writeln!(io::stderr().lock(), "error: no pack files to index.");
        return Ok(ExitStatus::Code(255));
    }
    let mut base = HashSet::new();
    let mut names = Vec::new();
    let mut indexed = HashSet::new();
    let mut order = options.bitmap.then(Vec::new);
    let through = requested.filter(|raw| *raw != b"none");
    let missing = |raw: &[u8]| {
        let _ = writeln!(io::stderr().lock(), "error: could not find base MIDX '{}'", String::from_utf8_lossy(raw));
        ExitStatus::Code(255)
    };
    let mut moved = Vec::new();
    let mut pinned = Vec::new();
    if (prior.is_some() || original.is_some()) && requested != Some(b"none") {
        if let Some(stamp) = original {
            let bytes = fs::read(&flat).map_err(|e| Error::io("read", &flat, e))?;
            let sum = bytes
                .get(bytes.len().saturating_sub(H::LEN)..)
                .and_then(fori_core::Id::<H>::from_bytes)
                .ok_or_else(|| Error::corrupt("missing MIDX checksum"))?;
            names.extend_from_slice(sum.hex().as_bytes());
            names.push(b'\n');
            moved.push((flat.clone(), stamp, layers.join(format!("multi-pack-index-{sum}.midx"))));
            for ext in ["bitmap", "rev"] {
                let name = format!("multi-pack-index-{sum}.{ext}");
                let path = dir.join(&name);
                if let Some(stamp) = Stamp::get(&path)? {
                    moved.push((path, stamp, layers.join(name)));
                } else {
                    // A detached sidecar must not become part of the converted base by accident.
                    pinned.push((path, None));
                    pinned.push((layers.join(name), None));
                }
            }
        } else {
            names = fs::read(&chain).map_err(|e| Error::io("read", &chain, e))?;
            for line in names.split_inclusive(|&b| b == b'\n') {
                let raw = line.strip_suffix(b"\n").ok_or_else(|| Error::invalid("invalid MIDX chain"))?;
                capture_layer(&layers, fori_core::Id::<H>::parse(raw)?, &mut pinned, false)?;
                if through == Some(raw) {
                    break;
                }
            }
        }
        if let Some(raw) = through
            && (raw.is_empty() || !names.split(|&b| b == b'\n').any(|id| id == raw))
        {
            return Ok(missing(raw));
        }
        let through = through.map(fori_core::Id::<H>::parse).transpose()?;
        let inputs = pinned.iter().filter_map(|(path, stamp)| stamp.map(|s| (path, s)));
        let external = reverse_files(inputs.chain(moved.iter().map(|(path, stamp, _)| (path, *stamp))));
        let prefix = store.visit_multi_pack_prefix_paths(root, through, options.bitmap, external, |id, _| {
            base.insert(id);
        })?;
        indexed.extend(prefix.paths);
        order = match prefix.order {
            Ok(rows) => options.bitmap.then_some(rows),
            Err(sum) => return Ok(missing_reverse(sum)),
        };
    } else if let Some(raw) = through {
        return Ok(missing(raw));
    }
    // Keep the entire verified prefix in the publication checks.
    select_packs(&mut packs, options.stdin_packs, |path| indexed.contains(path))?;
    let fresh = packs.iter().filter(|pack| !indexed.contains(&pack.path));
    options.preferred = match preferred_pack(ctx, options.preferred, fresh) {
        Ok(name) => name,
        Err(status) => return Ok(status),
    };
    let layer = chain::prepare(ctx, store, &packs, &base, &indexed, order.as_deref(), &options)?;
    let Some(chain::Layer { sum, bytes, bitmap, order }) = layer else { return Ok(ExitStatus::Success) };
    if options.bitmap && bitmap.is_none() {
        return Ok(bitmap_failure());
    }
    let bitmap = layer_bitmap(&layers, sum, bitmap, &order, true)?;
    let reverse = layer_reverse(&layers, sum, order)?;
    match fs::create_dir(&layers) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && layers.symlink_metadata().is_ok_and(|m| m.is_dir()) => (),
        Err(e) => return Err(Error::io("create", &layers, e)),
    }
    let lock = if detached { None } else { Some(Lock::take(&chain, FileMode::Normal)?) };
    let _flat_lock = original.map(|_| Lock::take(&flat, FileMode::Normal)?.close()).transpose()?;
    let mut old = Vec::new();
    let mut linked_files = Vec::new();
    for (src, stamp, dest) in moved {
        let meta = src.symlink_metadata().map_err(|e| Error::io("stat", &src, e))?;
        if Stamp::from_metadata(&meta) != stamp {
            return Err(Error::invalid("MIDX changed before conversion"));
        }
        if let Err(e) = fs::hard_link(&src, &dest)
            && e.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(Error::io("link", &dest, e));
        }
        let linked = Stamp::get(&dest)?
            .filter(|s| s.published_from(&meta) && s.matches(&src))
            .ok_or_else(|| Error::invalid("conflicting MIDX layer"))?;
        old.push((src, linked));
        linked_files.push((dest, Some(linked)));
    }
    let check = || {
        let expected = old.first().map(|(_, stamp)| *stamp);
        if Stamp::get(&chain)? != prior || Stamp::get(&flat)? != expected || !packs.iter().all(|p| p.unchanged()) {
            return Err(Error::invalid("MIDX inputs changed during publication"));
        }
        check_files(&linked_files)?;
        check_files(&pinned)
    };
    check()?;
    let output = publish_layer(&layers, sum, Some(&bytes), bitmap.as_deref(), reverse.as_deref(), sync, check)?;
    if let Some(mut lock) = lock {
        names.extend_from_slice(sum.hex().as_bytes());
        names.push(b'\n');
        lock.write_all(&names).map_err(|e| Error::io("write", &chain, e))?;
        if let Some(method) = sync {
            fori_core::fsync_with(lock.file(), method).map_err(|e| Error::io("sync", &chain, e))?;
        }
        let written = lock.file().metadata().map_err(|e| Error::io("stat", &chain, e))?;
        let lock = lock.close()?;
        check()?;
        check_files(&output)?;
        lock.commit()?;
        if !old.is_empty() {
            let _guard = Lock::take(&chain, FileMode::Normal)?.close()?;
            let installed = Stamp::get(&chain)?
                .filter(|s| s.published_from(&written))
                .ok_or_else(|| Error::invalid("MIDX chain changed after publication"))?;
            retire_index(old, |removed| {
                if !installed.matches(&chain) || !packs.iter().all(|p| p.unchanged()) {
                    return Err(Error::invalid("MIDX chain changed after publication"));
                }
                check_files(&pinned)?;
                // Unlinking the old name changes the corresponding hard link's ctime.
                check_files(linked_files.get(removed..).ok_or_else(|| Error::invalid("missing MIDX link"))?)?;
                check_files(&output)
            })?;
        }
    } else {
        check()?;
        check_files(&output)?;
        ctx.line(sum.hex().as_bytes())?;
    }
    Ok(ExitStatus::Success)
}

pub(super) fn layer_chunks(path: &Path, stamp: Stamp) -> Result<Vec<[u8; 4]>> {
    let mut data = Vec::new();
    open_layer_file(path, stamp)?.take(12 + 256 * 12).read_to_end(&mut data).map_err(|e| Error::io("read", path, e))?;
    let count = *data.get(6).ok_or_else(|| Error::corrupt("truncated MIDX"))?;
    let mut chunks = Vec::with_capacity(usize::from(count));
    for i in 0..usize::from(count) {
        let at = 12 + i * 12;
        chunks.push(
            *data.get(at..).and_then(|row| row.first_chunk::<4>()).ok_or_else(|| Error::corrupt("truncated MIDX"))?,
        );
    }
    Ok(chunks)
}

fn check_chunks(path: &Path, stamp: Stamp, bitmap: bool) -> Result<()> {
    for id in &layer_chunks(path, stamp)? {
        if bitmap && matches!(id, b"RIDX" | b"BTMP") {
            continue;
        }
        if !matches!(id, b"PNAM" | b"OIDF" | b"OIDL" | b"OOFF" | b"LOFF") {
            return Err(Error::unsupported("MIDX with extra chunks"));
        }
    }
    Ok(())
}

fn capture_layer<H: HashKind>(
    dir: &Path,
    sum: fori_core::Id<H>,
    files: &mut Vec<(PathBuf, Option<Stamp>)>,
    require_local: bool,
) -> Result<()> {
    for ext in ["midx", "bitmap", "rev"] {
        let path = dir.join(format!("multi-pack-index-{sum}.{ext}"));
        let stamp = Stamp::get(&path)?;
        if ext == "midx" {
            let prior = stamp.ok_or_else(|| Error::invalid("missing MIDX layer"))?;
            if require_local {
                check_chunks(&path, prior, false)?;
            }
        } else if require_local && stamp.is_some() {
            return Err(Error::unsupported("changing the prefix of a MIDX layer with sidecars"));
        }
        files.push((path, stamp));
    }
    Ok(())
}

fn check_files(files: &[(PathBuf, Option<Stamp>)]) -> Result<()> {
    for (path, stamp) in files {
        if Stamp::get(path)? != *stamp {
            return Err(Error::invalid("MIDX layer changed during publication"));
        }
    }
    Ok(())
}

pub(super) fn layer_bitmap<H: HashKind>(
    dir: &Path,
    sum: fori_core::Id<H>,
    maps: Option<Bitmaps>,
    rows: &[usize],
    cache: bool,
) -> Result<Option<Vec<u8>>> {
    let Some(mut maps) = maps else { return Ok(None) };
    let path = dir.join(format!("multi-pack-index-{sum}.bitmap"));
    use fori_odb::BitmapEncoding::{Full, Layer, SingleBaseLayer};
    let bytes = maps.encode_layer(sum, rows, Layer, cache)?;
    let Some(stamp) = Stamp::get(&path)? else { return Ok(Some(bytes)) };
    if matches_layer_file(&path, stamp, &bytes)? {
        return Ok(Some(bytes));
    }
    // Derive the layout and sample count from our encoding, not the peer header.
    let flags = bytes.get(7).copied().unwrap_or_default();
    drop(bytes);
    if let Some(count) = maps.tied_rows() {
        let tail = H::LEN + if flags & 4 != 0 { rows.len() * 4 } else { 0 };
        let offsets = if flags & 16 != 0 {
            lookup_offsets(&path, stamp, count, tail)?
        } else {
            inline_offsets(&path, stamp, count, 12 + H::LEN, tail)?
        };
        if maps.reorder_ties(&offsets)? {
            let reordered = maps.encode_layer(sum, rows, Layer, cache)?;
            if matches_layer_file(&path, stamp, &reordered)? {
                return Ok(Some(reordered));
            }
        }
    }
    // Only regenerate earlier layouts from the verified graph. Never use
    // the peer's claimed XOR bases or membership as evidence of closure.
    if maps.use_legacy_order() {
        let prior = maps.encode_layer(sum, rows, Layer, cache)?;
        if matches_layer_file(&path, stamp, &prior)? {
            return Ok(Some(prior));
        }
    }
    let single = maps.encode_layer(sum, rows, SingleBaseLayer, cache)?;
    if matches_layer_file(&path, stamp, &single)? {
        return Ok(Some(single));
    }
    drop(single);
    let legacy = maps.encode_layer(sum, rows, Full, true)?;
    verify_layer_file(&path, stamp, &legacy, None)?;
    Ok(Some(legacy))
}

fn write_reverse() -> Result<bool> {
    std::env::var_os("GIT_TEST_MIDX_WRITE_REV")
        .map_or(Ok(false), |value| fori_repo::config_boolean(Some(value.as_bytes())))
}

fn layer_reverse<H: HashKind>(dir: &Path, sum: fori_core::Id<H>, order: Vec<usize>) -> Result<Option<Vec<u8>>> {
    // An earlier detached writer may have installed the optional sidecar.
    if order.is_empty() || !write_reverse()? && Stamp::get(&dir.join(format!("multi-pack-index-{sum}.rev")))?.is_none()
    {
        return Ok(None);
    }
    Ok(Some(reverse_index(sum, &order)?))
}

fn reverse_index<H: HashKind>(checksum: fori_core::Id<H>, order: &[usize]) -> Result<Vec<u8>> {
    // External reverse indexes use local rows even when embedded RIDX includes a prefix.
    let mut rev = b"RIDX\0\0\0\x01".to_vec();
    rev.extend_from_slice(&(if H::LEN == 20 { 1u32 } else { 2 }).to_be_bytes());
    for &row in order {
        let n = u32::try_from(row).map_err(|_| Error::invalid("MIDX row overflow"))?;
        rev.extend_from_slice(&n.to_be_bytes());
    }
    rev.extend_from_slice(checksum.as_bytes());
    let mut digest = H::File::default();
    digest.update(&rev);
    rev.extend_from_slice(digest.finish().as_bytes());
    Ok(rev)
}

// Detached writers do not take the chain lock. Check all destinations before
// linking and bind both adopted and new files before advertising the layer.
fn publish_layer<H: HashKind>(
    dir: &Path,
    sum: fori_core::Id<H>,
    index: Option<&[u8]>,
    bitmap: Option<&[u8]>,
    reverse: Option<&[u8]>,
    sync: Option<fori_core::FsyncMethod>,
    check: impl Fn() -> Result<()>,
) -> Result<Vec<(PathBuf, Option<Stamp>)>> {
    let mut files = Vec::new();
    let mut missing = Vec::new();
    let layer = index.map(|data| ("midx", Some(data)));
    for (ext, content) in layer.into_iter().chain([("rev", reverse), ("bitmap", bitmap)]) {
        let path = dir.join(format!("multi-pack-index-{sum}.{ext}"));
        match (Stamp::get(&path)?, content) {
            (None, Some(data)) => missing.push((path, data)),
            (None, None) => files.push((path, None)),
            (Some(_), None) => return Err(Error::invalid("conflicting MIDX sidecar")),
            (Some(prior), Some(data)) => {
                verify_layer_file(&path, prior, data, sync)?;
                files.push((path, Some(prior)));
            }
        }
    }
    for (path, data) in missing {
        let staged = Sidecar::stage(&path, None, data, sync)?;
        check()?;
        check_files(&files)?;
        staged.publish()?;
        #[cfg(test)]
        pause();
        let installed = Stamp::get(&path)?.ok_or_else(|| Error::invalid("missing published MIDX file"))?;
        verify_layer_file(&path, installed, data, None)?;
        files.push((path, Some(installed)));
    }
    Ok(files)
}

pub(super) fn verify_layer_file(
    path: &Path,
    stamp: Stamp,
    data: &[u8],
    sync: Option<fori_core::FsyncMethod>,
) -> Result<()> {
    if !matches_layer_file(path, stamp, data)? {
        return Err(Error::invalid("existing MIDX layer differs"));
    }
    if let Some(method) = sync {
        let file = open_layer_file(path, stamp)?;
        fori_core::fsync_with(&file, method).map_err(|e| Error::io("sync MIDX layer", path, e))?;
        if !stamp.matches(path) {
            return Err(Error::invalid("MIDX layer changed"));
        }
    }
    Ok(())
}

// Without a lookup table the row order is implicit. Skip the four type
// bitmaps and each compressed row without decoding or trusting its closure.
fn inline_offsets(path: &Path, stamp: Stamp, count: usize, header: usize, tail: usize) -> Result<HashMap<u32, u64>> {
    let mut offsets = HashMap::new();
    let Some(mut left) = stamp.len.checked_sub((header + tail) as u64) else { return Ok(offsets) };
    let io = |e| Error::io("read MIDX bitmap rows", path, e);
    let mut reader = io::BufReader::new(open_layer_file(path, stamp)?);
    reader.seek_relative(header as i64).map_err(io)?;
    for i in 0..4 + count {
        // Commit position, XOR distance and flags precede each non-type EWAH.
        let fixed = if i < 4 { 12 } else { 18 };
        if left < fixed {
            return Ok(HashMap::new());
        }
        if i >= 4 {
            let mut row = [0; 6];
            reader.read_exact(&mut row).map_err(io)?;
            let [a, b, c, d, _, _] = row;
            offsets.insert(u32::from_be_bytes([a, b, c, d]), stamp.len - left);
        }
        let mut ewah = [0; 8];
        reader.read_exact(&mut ewah).map_err(io)?;
        let [_, _, _, _, a, b, c, d] = ewah;
        let size = u64::from(u32::from_be_bytes([a, b, c, d])) * 8;
        if size == 0 || size + fixed > left {
            return Ok(HashMap::new());
        }
        reader.seek_relative(size as i64 + 4).map_err(io)?;
        left -= size + fixed;
    }
    Ok(offsets)
}

fn lookup_offsets(path: &Path, stamp: Stamp, count: usize, tail: usize) -> Result<HashMap<u32, u64>> {
    use std::io::{Seek, SeekFrom};
    let mut offsets = HashMap::new();
    let Some(start) = stamp.len.checked_sub((tail + count * 16) as u64) else { return Ok(offsets) };
    let mut file = open_layer_file(path, stamp)?;
    let io = |e| Error::io("read MIDX bitmap lookup", path, e);
    file.seek(SeekFrom::Start(start)).map_err(io)?;
    let mut reader = io::BufReader::new(file);
    for _ in 0..count {
        let mut row = [0; 4];
        let mut offset = [0; 8];
        reader.read_exact(&mut row).map_err(io)?;
        reader.read_exact(&mut offset).map_err(io)?;
        reader.read_exact(&mut [0; 4]).map_err(io)?;
        offsets.insert(u32::from_be_bytes(row), u64::from_be_bytes(offset));
    }
    Ok(offsets)
}

fn reverse_files<'a, H: HashKind>(
    files: impl Iterator<Item = (&'a PathBuf, Stamp)>,
) -> impl FnMut(fori_core::Id<H>, usize) -> Result<Option<Vec<u8>>> + 'a {
    let reverse = files
        .filter(|(path, _)| path.extension() == Some(OsStr::new("rev")))
        .filter_map(|(path, stamp)| Some((path.file_name()?, (path, stamp))))
        .collect::<HashMap<_, _>>();
    move |sum, len| {
        let name = format!("multi-pack-index-{sum}.rev");
        let Some(&(path, stamp)) = reverse.get(OsStr::new(&name)) else { return Ok(None) };
        read_reverse(path, stamp, len)
    }
}

pub(super) fn read_reverse(path: &Path, stamp: Stamp, len: usize) -> Result<Option<Vec<u8>>> {
    if stamp.len != len as u64 {
        return Ok(None);
    }
    let mut data = Vec::new();
    data.try_reserve_exact(len).map_err(|_| Error::invalid("MIDX reverse index too large"))?;
    data.resize(len, 0);
    open_layer_file(path, stamp)?.read_exact(&mut data).map_err(|e| Error::io("read", path, e))?;
    if !stamp.matches(path) {
        return Err(Error::invalid("MIDX reverse index changed during read"));
    }
    Ok(Some(data))
}

fn open_layer_file(path: &Path, stamp: Stamp) -> Result<fs::File> {
    use rustix::fs::{Mode, OFlags, open};
    let io = |e| Error::io("read MIDX layer", path, e);
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let file = fs::File::from(open(path, flags, Mode::empty()).map_err(|e| io(e.into()))?);
    if Stamp::from_metadata(&file.metadata().map_err(io)?) != stamp {
        return Err(Error::invalid("MIDX layer changed"));
    }
    Ok(file)
}

fn matches_layer_file(path: &Path, stamp: Stamp, data: &[u8]) -> Result<bool> {
    let io = |e| Error::io("read MIDX layer", path, e);
    let mut file = open_layer_file(path, stamp)?;
    let mut buf = [0; 32768];
    if stamp.len != data.len() as u64 {
        return Ok(false);
    }
    for expected in data.chunks(buf.len()) {
        let chunk = buf.get_mut(..expected.len()).ok_or_else(|| Error::invalid("invalid layer block"))?;
        file.read_exact(chunk).map_err(io)?;
        if chunk != expected {
            return Ok(false);
        }
    }
    Ok(true)
}

// Both publication locks are held. Retire the old entry point first, then
// only its captured sidecars. Never sweep detached layers or pack files.
fn retire_index(
    files: impl IntoIterator<Item = (std::path::PathBuf, Stamp)>,
    check_output: impl Fn(usize) -> Result<()>,
) -> Result<()> {
    let mut withdrawn: Option<std::path::PathBuf> = None;
    for (removed, (path, stamp)) in files.into_iter().enumerate() {
        check_output(removed)?;
        if let Some(ref entry) = withdrawn
            && Stamp::get(entry)?.is_some()
        {
            return Err(Error::invalid("MIDX entry point restored during conversion"));
        }
        if !stamp.matches(&path) {
            return Err(Error::invalid("MIDX changed during conversion"));
        }
        fs::remove_file(&path).map_err(|e| Error::io("retire", &path, e))?;
        withdrawn.get_or_insert(path);
    }
    Ok(())
}

fn execute<H: HashKind>(ctx: &Context<'_>, dir: &Path, action: Action<'_>, progress: bool) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    if !store.dirs().any(|root| root == dir) {
        return Err(Error::invalid(format!(
            "object directory is not an alternate of the current repository: '{}'",
            dir.display()
        )));
    }
    if matches!(action, Action::Verify) {
        return verify(&store, dir, progress, |_| Ok(()));
    }
    let Action::Write(WriteOptions { preferred, bitmap, stdin_packs, snapshot }) = action else {
        let writer = Writer::prepare(ctx, dir, false)?;
        if writer.prior.is_none() {
            return Ok(ExitStatus::Success);
        }
        if ctx.repo.layout.precious_objects || store.dirs().next() != Some(dir) {
            return Err(Error::unsupported("maintenance of non-local or precious MIDX"));
        }
        let batch = if let Action::Repack(size) = action { Some(size) } else { None };
        return maintain(ctx, &store, dir, writer, batch, progress);
    };
    // A standalone write can replace a bitmapped MIDX with a plain one.
    // Expiration and repack must not discard a bitmap implicitly.
    let directory = dir.join("pack/multi-pack-index.d");
    let chain = directory.join("multi-pack-index-chain");
    let previous = Stamp::get(&chain)?;
    let mut writer = Writer::prepare_for_chain(ctx, dir, true, previous)?;
    let mut old = Vec::new();
    if let Some(stamp) = previous {
        if writer.prior.is_some() || stdin_packs || !directory.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return Err(Error::unsupported("ambiguous MIDX conversion"));
        }
        store.verify_multi_pack_index(dir)?;
        let names = fs::read(&chain).map_err(|e| Error::io("read", &chain, e))?;
        old.push((chain.clone(), stamp));
        for line in names.split(|&b| b == b'\n').filter(|line| !line.is_empty()) {
            let id = fori_core::Id::<H>::parse(line)?;
            for ext in ["midx", "bitmap", "rev"] {
                let file = directory.join(format!("multi-pack-index-{id}.{ext}"));
                if let Some(identity) = Stamp::get(&file)? {
                    old.push((file, identity));
                }
            }
        }
    }
    let mut packs = index_inputs::<H>(&dir.join("pack"))?;
    select_packs(&mut packs, stdin_packs, |_| false)?;
    if progress {
        let _ = writeln!(io::stderr().lock(), "Adding packfiles to multi-pack-index: {}, done.", packs.len());
    }
    if bitmap && previous.is_none() && writer.capture_bitmap(&store, dir, Some(&packs))? {
        return Ok(ExitStatus::Success);
    }
    let preferred = match preferred_pack(ctx, preferred, packs.iter()) {
        Ok(name) => name,
        Err(status) => return Ok(status),
    };
    if packs.is_empty() {
        if writer.prior.is_some() && !stdin_packs {
            return Err(Error::invalid("could not load pack referenced by multi-pack-index"));
        }
        let _ = writeln!(io::stderr().lock(), "error: no pack files to index.");
        return Ok(ExitStatus::Code(255));
    }
    // Git midx-write.c:1614-1622 distinguishes no packs (error) from
    // packs with no objects (success without touching the MIDX or bitmap).
    if packs.iter().all(|p| p.catalog.count() == 0) {
        return Ok(ExitStatus::Success);
    }
    if bitmap {
        if crate::fsck::has_promisor(ctx)? {
            return Err(Error::unsupported("bitmap settings"));
        }
        let ids = repack::midx_members(&packs, &[])?;
        writer.bitmap = Bitmaps::for_midx(ctx, &store, &ids, &packs, snapshot)?;
        if writer.bitmap.is_none() {
            return Ok(bitmap_failure());
        }
    }
    let prior = writer.prior;
    // A corrupt prior index is not a source of rows. Rebuild independently
    // from the pack indexes; same_index will diagnose checksum damage.
    let inherited = if prior.is_some() && !stdin_packs && !bitmap && packs.len() > 1 {
        Existing::inspect(&store, dir).ok().flatten().filter(|old| Some(old.stamp) == prior)
    } else {
        None
    };
    let obsolete = sidecars(&dir.join("pack"))?;
    let guard = previous.map(|_| Lock::take(&chain, FileMode::Normal)?.close()).transpose()?;
    let installed = writer.publish_index(&packs, preferred, inherited.as_ref().map(|old| &old.members), None)?;
    if guard.is_some() {
        let path = dir.join("pack/multi-pack-index");
        let _flat = Lock::take(&path, FileMode::Normal)?.close()?;
        retire_index(old, |_| {
            if !installed.matches(&path) {
                return Err(Error::invalid("flat MIDX changed after publication"));
            }
            Ok(())
        })?;
    }
    drop(guard);
    if prior != Some(installed) {
        cleanup_sidecars::<H>(&dir.join("pack"), installed, obsolete);
    }
    Ok(ExitStatus::Success)
}

fn sidecars(dir: &Path) -> Result<Vec<(std::path::PathBuf, Stamp)>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| Error::io("list pack directory", dir, e))? {
        let path = entry.map_err(|e| Error::io("list pack directory", dir, e))?.path();
        if matches!(path.extension().map(OsStr::as_bytes), Some(b"rev" | b"bitmap"))
            && let Some(hash) = path.file_stem().and_then(|name| name.as_bytes().strip_prefix(b"multi-pack-index-"))
            && !hash.is_empty()
            && hash.iter().all(u8::is_ascii_hexdigit)
            && let Ok(Some(stamp)) = Stamp::get(&path)
        {
            files.push((path, stamp));
        }
    }
    Ok(files)
}

// Snapshot before writing, then reacquire after publication. A new sidecar,
// a changed MIDX or an incremental writer ends permission to clean up.
pub(super) fn cleanup_sidecars<H: HashKind>(dir: &Path, installed: Stamp, files: Vec<(std::path::PathBuf, Stamp)>) {
    use std::io::{Seek, SeekFrom};
    if files.is_empty() {
        return;
    }
    let path = dir.join("multi-pack-index");
    let Ok(_guard) = Lock::take(&path, FileMode::Normal) else { return };
    let Ok(mut file) = fs::File::open(&path) else { return };
    let mut bytes = H::Bytes::default();
    if file.seek(SeekFrom::End(-(H::LEN as i64))).and_then(|_| file.read_exact(bytes.as_mut())).is_err() {
        return;
    }
    let Some(sum) = fori_core::Id::<H>::from_bytes(bytes.as_ref()) else { return };
    let active = format!("multi-pack-index-{sum}");
    let chain = dir.join("multi-pack-index.d/multi-pack-index-chain");
    for (old, stamp) in files {
        let remove = crate::repack::retirement::sidecar(
            old.file_stem().is_some_and(|stem| stem == OsStr::new(&active)),
            || {
                installed.matches(&path)
                    && matches!(Stamp::get(&chain), Ok(None))
                    && matches!(Stamp::get(&chain.with_extension("lock")), Ok(None))
            },
            || {
                old.file_name().is_some_and(|name| name.as_bytes().starts_with(b"pack-"))
                    && ["keep", "promisor"].iter().any(|ext| !matches!(Stamp::get(&old.with_extension(ext)), Ok(None)))
            },
        );
        match remove {
            None => return,
            Some(true) if stamp.matches(&old) => {
                let _ = fs::remove_file(old);
            }
            Some(_) => {}
        }
    }
}

pub(super) fn verify<H: HashKind>(
    store: &ObjectStore<H>,
    dir: &Path,
    progress: bool,
    bitmap: impl FnOnce(&Path) -> Result<()>,
) -> Result<ExitStatus> {
    match store.verify_multi_pack_entries(dir) {
        Ok((packs, count, tip)) => {
            if let Some(path) = tip {
                bitmap(&path)?;
            }
            if progress && packs != 0 {
                let mut stderr = io::stderr().lock();
                let _ = writeln!(stderr, "Looking for referenced packfiles: {packs}, done.");
                let _ = writeln!(stderr, "Verifying OID order in multi-pack-index: {}, done.", count.saturating_sub(1));
                let _ = writeln!(stderr, "Verifying object offsets: {count}, done.");
            }
            Ok(ExitStatus::Success)
        }
        Err(e) => match e.reason() {
            Reason::Unsupported(_) => Err(e),
            Reason::Corrupt(message)
                if message.starts_with("bad pack-int-id")
                    || message.starts_with("multi-pack-index signature")
                    || message.starts_with("multi-pack-index version")
                    || message.starts_with("multi-pack-index required")
                    || message.starts_with("multi-pack-index pack names") =>
            {
                let _ = writeln!(io::stderr().lock(), "fatal: {message}");
                Ok(ExitStatus::Fatal)
            }
            Reason::Corrupt(message)
                if [
                    "multi-pack-index hash version",
                    "terminating chunk",
                    "final chunk",
                    "improper chunk",
                    "chunk id",
                ]
                .iter()
                .any(|prefix| message.starts_with(prefix)) =>
            {
                let _ = writeln!(
                    io::stderr().lock(),
                    "error: {message}\nerror: multi-pack-index file exists, but failed to parse"
                );
                Ok(ExitStatus::Failure)
            }
            Reason::Corrupt(message) => {
                let _ = writeln!(io::stderr().lock(), "{message}");
                Ok(ExitStatus::Failure)
            }
            _ => {
                let _ = writeln!(io::stderr().lock(), "error: {e}");
                Ok(ExitStatus::Failure)
            }
        },
    }
}

fn preferred_pack<'a, 'p, H: HashKind>(
    ctx: &Context<'_>,
    requested: Option<&'a [u8]>,
    packs: impl Iterator<Item = &'p Pack<H>>,
) -> std::result::Result<Option<&'a [u8]>, ExitStatus> {
    let Some(raw) = requested else { return Ok(None) };
    let name = raw.strip_suffix(b".idx").or_else(|| raw.strip_suffix(b".pack"));
    let mut packs = packs.peekable();
    if packs.peek().is_none() {
        return Ok(None);
    }
    let Some(pack) = packs.find(|p| p.path.file_stem().is_some_and(|s| Some(s.as_bytes()) == name)) else {
        let _ = writeln!(io::stderr().lock(), "warning: unknown preferred pack: '{}'", String::from_utf8_lossy(raw));
        return Ok(None);
    };
    if pack.catalog.count() == 0 {
        let base = ctx.repo.layout.worktree.as_deref().unwrap_or(&ctx.repo.layout.git_dir);
        let path = pack.path.strip_prefix(base).unwrap_or(&pack.path);
        let _ = writeln!(io::stderr().lock(), "error: cannot select preferred pack {} with no objects", path.display());
        return Err(ExitStatus::Code(255));
    }
    Ok(name)
}

fn select_packs<H: HashKind>(
    packs: &mut Vec<Pack<H>>,
    stdin_packs: bool,
    in_base: impl Fn(&Path) -> bool,
) -> Result<()> {
    if stdin_packs {
        let names = requested_packs(packs)?;
        packs.retain(|p| in_base(&p.path) || p.path.file_stem().is_some_and(|s| names.contains(s.as_bytes())));
    }
    // Check the actual pair when the name cannot bind the pack to its index.
    // Do this after selection: unrequested pack data is not an input.
    for pack in packs {
        let suffix = pack.path.file_stem().and_then(|s| s.as_bytes().rsplit(|&b| b == b'-').next());
        if suffix != Some(pack.catalog.checksum().hex().as_str().as_bytes()) {
            pack.verify_source()?;
        }
    }
    Ok(())
}

fn requested_packs<H: HashKind>(packs: &[Pack<H>]) -> Result<HashSet<Vec<u8>>> {
    let mut input = io::stdin().lock();
    let available = packs.iter().filter_map(|p| p.path.file_stem().map(OsStrExt::as_bytes)).collect::<HashSet<_>>();
    let mut names = HashSet::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = input.by_ref().take(4096).read_until(b'\n', &mut line).map_err(|e| Error::io("read", "stdin", e))?;
        if n == 0 {
            break;
        }
        if n == 4096 {
            return Err(Error::invalid("pack name too long"));
        }
        let raw = line.strip_suffix(b"\n").unwrap_or(&line);
        if let Some(stem) = raw.strip_suffix(b".idx")
            && available.contains(stem)
        {
            names.insert(stem.to_vec());
        }
    }
    Ok(names)
}

// One MIDX covers a single pack directory. Compare basenames even when
// the repository was opened through a symlink, never pack checksums.
pub(super) fn pack_name(path: &Path) -> &OsStr {
    path.file_name().unwrap_or(path.as_os_str())
}

// When not writing a new MIDX, invalidate the previous one only if a
// verified replacement actually supersedes one of its indexed packs.
pub(super) struct Existing {
    stamp: Stamp,
    members: HashSet<OsString>,
    sidecars: Vec<(std::path::PathBuf, Stamp)>,
}
impl Existing {
    pub(super) fn inspect<H: HashKind>(store: &ObjectStore<H>, root: &Path) -> Result<Option<Self>> {
        use std::io::{Seek, SeekFrom};
        let dir = root.join("pack");
        if Stamp::get(&dir.join("multi-pack-index.d/multi-pack-index-chain"))?.is_some() {
            return Err(Error::unsupported("incremental multi-pack-index"));
        }
        let path = dir.join("multi-pack-index");
        let Some(stamp) = Stamp::get(&path)? else { return Ok(None) };
        let members =
            store.visit_multi_pack_paths(root, |_, _| ())?.into_iter().map(|p| pack_name(&p).to_owned()).collect();
        let mut sum = [0u8; 32];
        let bytes = sum.get_mut(..H::LEN).ok_or_else(|| Error::invalid("hash size"))?;
        let mut file = fs::File::open(&path).map_err(|e| Error::io("open", &path, e))?;
        file.seek(SeekFrom::End(-(H::LEN as i64)))
            .and_then(|_| file.read_exact(bytes))
            .map_err(|e| Error::io("read", &path, e))?;
        let checksum = fori_core::Id::<H>::from_bytes(bytes).ok_or_else(|| Error::corrupt("missing MIDX checksum"))?;
        let mut sidecars = Vec::new();
        for ext in ["bitmap", "rev"] {
            let side = dir.join(format!("multi-pack-index-{checksum}.{ext}"));
            if let Some(identity) = Stamp::get(&side)? {
                sidecars.push((side, identity));
            }
        }
        if !stamp.matches(&path) {
            return Err(Error::invalid("multi-pack-index changed"));
        }
        Ok(Some(Self { stamp, members, sidecars }))
    }
    pub(super) fn invalidate<H: HashKind>(self, dir: &Path, old: &[repack::Old<H>]) -> Result<Option<Stamp>> {
        if !old.iter().any(|p| self.members.contains(pack_name(&p.pack.path))) {
            return Ok(Some(self.stamp));
        }
        self.remove(dir)?;
        Ok(None)
    }
    /// Removes the index which was read, and no other, with its own sidecars.
    fn remove(self, dir: &Path) -> Result<()> {
        let path = dir.join("multi-pack-index");
        let _lock = Lock::take(&path, FileMode::Normal)?;
        if !self.stamp.matches(&path) || Stamp::get(&dir.join("multi-pack-index.d/multi-pack-index-chain"))?.is_some() {
            return Err(Error::invalid("multi-pack-index changed"));
        }
        fs::remove_file(&path).map_err(|e| Error::io("remove MIDX", &path, e))?;
        for (side, stamp) in self.sidecars {
            if stamp.matches(&side) {
                fs::remove_file(&side).map_err(|e| Error::io("remove MIDX sidecar", &side, e))?;
            }
        }
        Ok(())
    }
}

// Compare against the complete image, not just a trailer which may be stale
// after damage. Keep memory bounded even for a very large previous index.
fn same_index<H: HashKind>(path: &Path, prior: Stamp, bytes: &[u8]) -> Result<bool> {
    let Some(body) = prior.len.checked_sub(H::LEN as u64) else { return Ok(false) };
    let io = |e| Error::io("read multi-pack-index", path, e);
    let mut file = fs::File::open(path).map_err(io)?;
    let mut hash = H::File::default();
    let mut buf = [0; 32768];
    let mut expected = bytes;
    let mut identical = prior.len == bytes.len() as u64;
    let mut remaining = body;
    while remaining != 0 {
        let n = remaining.min(buf.len() as u64) as usize;
        let chunk = buf.get_mut(..n).ok_or_else(|| Error::invalid("invalid MIDX block"))?;
        file.read_exact(chunk).map_err(io)?;
        hash.update(chunk);
        if identical {
            if let Some(tail) = expected.strip_prefix(chunk) {
                expected = tail;
            } else {
                identical = false;
            }
        }
        remaining -= n as u64;
    }
    let mut trailer = H::Bytes::default();
    file.read_exact(trailer.as_mut()).map_err(io)?;
    if hash.finish().as_bytes() != trailer.as_ref() {
        let _ = writeln!(io::stderr().lock(), "warning: ignoring existing multi-pack-index; checksum mismatch");
        return Ok(false);
    }
    Ok(identical && expected == trailer.as_ref())
}

pub(super) struct Writer {
    path: std::path::PathBuf,
    chain: std::path::PathBuf,
    chain_stamp: Option<Stamp>,
    prior: Option<Stamp>,
    pub(super) bitmap: Option<Bitmaps>,
    old_bitmap: Option<(std::path::PathBuf, Stamp)>,
    version: u8,
    sync: Option<fori_core::FsyncMethod>,
}
impl Writer {
    pub(super) fn capture_bitmap<H: HashKind>(
        &mut self,
        store: &ObjectStore<H>,
        dir: &Path,
        packs: Option<&[Pack<H>]>,
    ) -> Result<bool> {
        if let Some(previous) = Existing::inspect(store, dir)? {
            if Some(previous.stamp) != self.prior {
                return Err(Error::invalid("multi-pack-index changed"));
            }
            self.old_bitmap = previous.sidecars.into_iter().find(|(p, _)| p.extension().is_some_and(|s| s == "bitmap"));
            if let Some(packs) = packs
                && let Some((bitmap, stamp)) = &self.old_bitmap
                && previous.members.len() == packs.len()
                && packs.iter().all(|pack| {
                    pack.path.file_name().is_some_and(|name| name.as_bytes().starts_with(b"pack-"))
                        && previous.members.contains(pack_name(&pack.path))
                        && pack.unchanged()
                })
            {
                let mut header = [0u8; 5];
                fs::File::open(&self.path)
                    .and_then(|mut f| f.read_exact(&mut header))
                    .map_err(|e| Error::io("read", &self.path, e))?;
                if header[4] == self.version
                    && fori_odb::verify_bitmap_checksum::<H>(bitmap).is_ok()
                    && stamp.matches(bitmap)
                    && previous.stamp.matches(&self.path)
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
    pub(super) fn prepare(ctx: &Context<'_>, dir: &Path, bitmap: bool) -> Result<Self> {
        Self::prepare_for_chain(ctx, dir, bitmap, None)
    }
    fn prepare_for_chain(ctx: &Context<'_>, dir: &Path, bitmap: bool, chain_stamp: Option<Stamp>) -> Result<Self> {
        let storage = ctx.storage()?;
        if storage.shared_repository != 0 {
            return Err(Error::unsupported("shared MIDX permissions"));
        }
        let version = ctx.repo.config.integer("midx.version", 1)?;
        let version = u8::try_from(version).map_err(|_| Error::invalid("unknown MIDX version"))?;
        let pack = dir.join("pack");
        let path = pack.join("multi-pack-index");
        let chain = pack.join("multi-pack-index.d/multi-pack-index-chain");
        if Stamp::get(&chain)? != chain_stamp {
            return Err(Error::unsupported("incremental multi-pack-index"));
        }
        let prior = Stamp::get(&path)?;
        if let Some(stamp) = prior {
            check_chunks(&path, stamp, bitmap)?;
        }
        if !matches!(version, 1 | 2) {
            return Err(Error::invalid("unknown MIDX version"));
        }
        Ok(Self {
            path,
            chain,
            chain_stamp,
            prior,
            version,
            bitmap: None,
            old_bitmap: None,
            sync: storage.fsync_pack_metadata.then_some(storage.fsync_method),
        })
    }
    pub(super) fn publish<H: HashKind>(self, packs: &[Pack<H>], preferred: Option<&[u8]>) -> Result<Stamp> {
        self.publish_index(packs, preferred, None, None)
    }
    fn publish_index<H: HashKind>(
        self,
        packs: &[Pack<H>],
        preferred: Option<&[u8]>,
        batch: Option<&HashSet<OsString>>,
        counts: Option<&mut Vec<(std::path::PathBuf, usize)>>,
    ) -> Result<Stamp> {
        let Self { path, chain, chain_stamp, prior, version, sync, bitmap, mut old_bitmap } = self;
        let indexes = packs.iter().map(|p| &p.catalog);
        let (bytes, sidecar) = if let Some(bitmaps) = bitmap {
            let oldest = packs
                .iter()
                .filter(|p| p.catalog.count() != 0)
                .min_by_key(|p| p.seconds())
                .ok_or_else(|| Error::invalid("no objects for MIDX bitmap"))?;
            let name = oldest.path.file_stem().ok_or_else(|| Error::invalid("missing pack name"))?;
            let (bytes, order) =
                PackIndex::encode_bitmapped_multi_pack_index(indexes, version, preferred.unwrap_or(name.as_bytes()))?;
            let checksum = bytes
                .len()
                .checked_sub(H::LEN)
                .and_then(|at| bytes.get(at..))
                .and_then(fori_core::Id::<H>::from_bytes)
                .ok_or_else(|| Error::invalid("missing MIDX checksum"))?;
            let file = path.with_file_name(format!("multi-pack-index-{checksum}.bitmap"));
            let reverse = write_reverse()?.then(|| reverse_index(checksum, &order)).transpose()?;
            let data = bitmaps.encode(checksum, order.into_iter())?;
            (bytes, Some((file, data, reverse)))
        } else if let Some(batch) = batch {
            (
                PackIndex::encode_updated_multi_pack_index(indexes, version, preferred, |path| {
                    batch.contains(pack_name(path))
                })?,
                None,
            )
        } else {
            (PackIndex::encode_multi_pack_index(indexes, version, preferred, counts)?, None)
        };
        let mut lock = Lock::take(&path, FileMode::Normal)?;
        if let Some(stamp) = prior
            && sidecar.is_none()
            && same_index::<H>(&path, stamp, &bytes)?
        {
            if !stamp.matches(&path) || Stamp::get(&chain)?.is_some() || !packs.iter().all(|p| p.unchanged()) {
                return Err(Error::invalid("pack directory changed while writing multi-pack-index"));
            }
            return Ok(stamp);
        }
        lock.write_all(&bytes).map_err(|e| Error::io("write", &path, e))?;
        if let Some(method) = sync {
            fori_core::fsync_with(lock.file(), method).map_err(|e| Error::io("sync", &path, e))?;
        }
        if Stamp::get(&path)? != prior || Stamp::get(&chain)? != chain_stamp || !packs.iter().all(|p| p.unchanged()) {
            return Err(Error::invalid("pack directory changed while writing multi-pack-index"));
        }
        if let Some((file, data, reverse)) = sidecar {
            if let Some(reverse) = reverse {
                let rev = file.with_extension("rev");
                Sidecar::stage(&rev, Stamp::get(&rev)?, &reverse, sync)?.publish()?;
            }
            let prior = old_bitmap.take_if(|(old, _)| *old == file).map(|(_, stamp)| stamp);
            Sidecar::stage(&file, prior, &data, sync)?.publish()?;
            if !packs.iter().all(|p| p.unchanged()) {
                return Err(Error::invalid("pack changed while publishing bitmap"));
            }
        }
        let written = lock.file().metadata().map_err(|e| Error::io("stat MIDX", &path, e))?;
        lock.commit()?;
        let installed = Stamp::get(&path)?
            .filter(|s| s.published_from(&written))
            .ok_or_else(|| Error::invalid("MIDX changed after install"))?;
        // Reacquire the lock for cleanup: another writer could have switched
        // back to the old checksum between commit and this point.
        if let Some((old, stamp)) = old_bitmap
            && let Ok(_guard) = Lock::take(&path, FileMode::Normal)
            && installed.matches(&path)
            && stamp.matches(&old)
        {
            let _ = fs::remove_file(old);
        }
        Ok(installed)
    }
}

fn repack_options(ctx: &Context<'_>) -> Result<PackOptions> {
    let storage = ctx.storage()?;
    let cfg = &ctx.repo.config;
    // MIDX repack feeds an explicit list to pack-objects. There is no
    // revision traversal to assign islands, but the boolean must parse.
    cfg.boolean("repack.usedeltaislands", false)?;
    Ok(PackOptions {
        compression: storage.pack_compression,
        threads: storage.pack_threads.unwrap_or(0),
        delta_base_offset: cfg.boolean("repack.usedeltabaseoffset", true)?,
        window: usize::try_from(cfg.integer("pack.window", 10)?).map_err(|_| Error::invalid("pack.window"))?,
        window_memory: usize::try_from(cfg.integer("pack.windowmemory", 0)?)
            .map_err(|_| Error::invalid("pack.windowMemory"))?,
        depth: usize::try_from(cfg.integer("pack.depth", 50)?).map_err(|_| Error::invalid("pack.depth"))?,
        ..Default::default()
    })
}

pub(super) fn incremental<H: HashKind>(ctx: &Context<'_>, run: crate::maintenance::Invocation) -> Result<ExitStatus> {
    if !ctx.repo.config.boolean("core.multipackindex", true)? {
        let _ = writeln!(
            io::stderr().lock(),
            "warning: skipping incremental-repack task because core.multiPackIndex is disabled"
        );
        return Ok(ExitStatus::Success);
    }
    if ctx.repo.layout.precious_objects || ctx.repo.layout.partial_clone.is_some() {
        return Err(Error::unsupported("incremental repack of precious or partial repository"));
    }
    let store = ctx.objects::<H>()?;
    let dir = store.dirs().next().ok_or_else(|| Error::invalid("missing object directory"))?;
    if store.dirs().nth(1).is_some() {
        return Err(Error::unsupported("incremental repack with alternates"));
    }
    let writer = Writer::prepare(ctx, dir, false)?;
    let pack_dir = dir.join("pack");
    let mut packs = catalogs::<H>(&pack_dir)?;
    packs.sort_unstable_by(|a, b| a.path.file_name().cmp(&b.path.file_name()));
    // Keep the combined maintenance preflight ahead of any expiry or writes.
    if ctx.repo.config.boolean("repack.usedeltaislands", false)? {
        return Err(Error::unsupported("delta islands"));
    }
    repack_options(ctx)?;
    ctx.repo.config.boolean("repack.packkeptobjects", false)?;
    let mut count = 0usize;
    for pack in &packs {
        count = count.saturating_add(pack.catalog.count());
        if u32::try_from(count).is_err() || Stamp::get(&pack.path.with_extension("promisor"))?.is_some() {
            return Err(Error::unsupported("incremental repack inventory"));
        }
    }
    let Some(_lock) = run.acquire(ctx)? else { return Ok(ExitStatus::Success) };
    if run.child {
        crate::maintenance::background::release(None)?;
    }
    let _task = fori_core::trace::region("maintenance", "incremental-repack");
    if packs.is_empty() {
        let _ = writeln!(
            io::stderr().lock(),
            "error: no pack files to index.\nerror: failed to write multi-pack-index\nerror: task 'incremental-repack' failed"
        );
        return Ok(ExitStatus::Failure);
    }
    if count == 0 {
        return Ok(ExitStatus::Success);
    }
    // Each step opens the inventory installed by the preceding step. A
    // different layout appearing after preflight is a race, not a refusal.
    let perform = || -> Result<ExitStatus> {
        let path = writer.path.clone();
        let mut usage = Vec::new();
        let written = {
            let _phase = fori_core::trace::region("maintenance", "midx-write");
            writer.publish_index(&packs, None, None, Some(&mut usage))?
        };
        let limit = batch_limit(packs.iter().map(Pack::size));
        // The encoder already counted this generation's rows. When nothing
        // can expire and fewer than two packs fit, neither action can write.
        if usage.len() == packs.len()
            && usage.iter().zip(&packs).all(|((path, used), pack)| *path == pack.path && *used != 0)
            && usage
                .iter()
                .zip(&packs)
                .filter(|((_, used), pack)| {
                    expected_size(*used as u64, pack.catalog.count() as u64, pack.size()) < u128::from(limit)
                })
                .take(2)
                .count()
                < 2
            && written.matches(&path)
            && crate::prune_packed::index_names(&pack_dir)?.collect::<Result<HashSet<_>>>()?
                == packs.iter().map(|pack| pack.path.with_extension("idx")).collect()
            && packs.iter().all(Pack::unchanged)
        {
            if !run.quiet {
                let count = packs.len();
                let _ = writeln!(io::stderr().lock(), "Finding and deleting unreferenced packfiles: {count}, done.");
            }
            return Ok(ExitStatus::Success);
        }
        let status = {
            let _phase = fori_core::trace::region("maintenance", "midx-expire");
            execute::<H>(ctx, dir, Action::Expire, !run.quiet)?
        };
        if status != ExitStatus::Success {
            return Ok(status);
        }
        // Git builtin/gc.c:get_auto_pack_size: admit the second largest
        // pack, while avoiding the cost of rewriting a large initial clone.
        let sizes = catalogs::<H>(&pack_dir)?;
        let limit = batch_limit(sizes.iter().map(Pack::size));
        let _phase = fori_core::trace::region("maintenance", "midx-repack");
        execute::<H>(ctx, dir, Action::Repack(limit), !run.quiet)
    };
    perform().map_err(|error| match error.reason() {
        Reason::Unsupported(_) => Error::invalid("pack layout changed during incremental repack"),
        _ => error,
    })
}

fn batch_limit(sizes: impl Iterator<Item = u64>) -> u64 {
    let (mut largest, mut second) = (0, 0);
    for size in sizes {
        second = second.max(largest.min(size));
        largest = largest.max(size);
    }
    second.saturating_add(1).min(i32::MAX as u64)
}

fn expected_size(used: u64, count: u64, size: u64) -> u128 {
    let fraction = (u128::from(used) << 14) / u128::from(count);
    (fraction * u128::from(size) + (1 << 13)) >> 14
}

fn maintain<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    dir: &Path,
    writer: Writer,
    batch: Option<u64>,
    progress: bool,
) -> Result<ExitStatus> {
    let pack_dir = dir.join("pack");
    let mut packs = catalogs::<H>(&pack_dir)?;
    let Some(limit) = batch else {
        let (count, unused) = store.unused_multi_pack_paths(&pack_dir)?;
        if progress {
            let _ = writeln!(io::stderr().lock(), "Finding and deleting unreferenced packfiles: {count}, done.");
        }
        let mut selected = Vec::new();
        let mut retained = Vec::new();
        for pack in packs {
            if unused.contains(&pack.path)
                && repack::plain(&pack.path)
                && Stamp::get(&pack.path.with_extension("mtimes"))?.is_none()
            {
                selected.push(pack);
            } else {
                retained.push(pack);
            }
        }
        return expire_packs(writer, selected, retained);
    };
    let mut selected = HashSet::new();
    let pack_kept = ctx.repo.config.boolean("repack.packkeptobjects", false)?;
    for pack in &packs {
        let eligible = pack.catalog.count() != 0
            && (pack_kept || Stamp::get(&pack.path.with_extension("keep"))?.is_none())
            && Stamp::get(&pack.path.with_extension("promisor"))?.is_none();
        if eligible && Stamp::get(&pack.path.with_extension("mtimes"))?.is_none() {
            selected.insert(pack_name(&pack.path).to_owned());
        }
    }
    let mut ids = Vec::new();
    let mut counts = HashMap::new();
    if limit != 0 {
        counts.extend(selected.iter().cloned().map(|name| (name, 0u64)));
    }
    let included = store.visit_multi_pack_paths(dir, |id, path| {
        let name = pack_name(path);
        if limit == 0 && selected.contains(name) {
            ids.push(id);
        } else if let Some(count) = counts.get_mut(name) {
            *count += 1;
        }
    })?;
    let slots = included.iter().enumerate().map(|(i, path)| (pack_name(path), i)).collect::<HashMap<_, _>>();
    selected.retain(|name| slots.contains_key(name.as_os_str()));
    if limit != 0 {
        // Match midx-write.c's stable oldest-first order and fixed-point
        // estimate of the part of each pack actually referenced by the MIDX.
        packs.sort_by_key(|p| (p.seconds(), slots.get(pack_name(&p.path)).copied()));
        let mut total = 0u64;
        for pack in &packs {
            let name = pack_name(&pack.path);
            if !selected.contains(name) {
                continue;
            }
            let count = pack.catalog.count() as u64;
            if count == 0 || total >= limit {
                selected.remove(name);
                continue;
            }
            let used = counts.get(name).copied().unwrap_or(0);
            let size = Stamp::get(&pack.path)?.ok_or_else(|| Error::invalid("missing MIDX pack"))?.len;
            let expected = expected_size(used, count, size);
            if expected >= u128::from(limit) {
                selected.remove(name);
            } else {
                total = total.saturating_add(expected as u64);
            }
        }
        if selected.len() > 1 {
            store.visit_multi_pack_paths(dir, |id, path| {
                if selected.contains(pack_name(path)) {
                    ids.push(id);
                }
            })?;
        }
    }
    if selected.len() < 2 || ids.is_empty() {
        return Ok(ExitStatus::Success);
    }
    if u32::try_from(ids.len()).is_err() {
        return Err(Error::unsupported("MIDX repack too large"));
    }
    let options = repack_options(ctx)?;
    if Stamp::get(&writer.path)? != writer.prior || !packs.iter().all(Pack::unchanged) {
        return Err(Error::invalid("pack directory changed before MIDX repack"));
    }
    let installed = repack::install(ctx, store, &ids, &options)?;
    let preferred = format!("pack-{}", installed.checksum);
    packs = catalogs::<H>(&pack_dir)?;
    if progress {
        let _ = writeln!(io::stderr().lock(), "Adding packfiles to multi-pack-index: {}, done.", packs.len());
    }
    // Only rows pointing into the batch were copied. Keep other rows
    // outside the batch so expire can still retire the old packs.
    writer.publish_index(&packs, Some(preferred.as_bytes()), Some(&selected), None)?;
    drop(installed);
    Ok(ExitStatus::Success)
}

fn expire_packs<H: HashKind>(
    writer: Writer,
    mut unused: Vec<Pack<H>>,
    mut retained: Vec<Pack<H>>,
) -> Result<ExitStatus> {
    if unused.is_empty() || retained.is_empty() {
        return Ok(ExitStatus::Success);
    }
    // Never infer redundancy from the MIDX alone: an incomplete index might
    // simply omit the last copy of an object. Prove coverage independently.
    let mut need = HashSet::new();
    for pack in &mut unused {
        pack.verify()?;
        pack.mark(&mut need)?;
    }
    for pack in &mut retained {
        pack.verify()?;
        for pos in 0..pack.catalog.count() {
            need.remove(&pack.catalog.id(pos)?);
        }
    }
    if !need.is_empty() {
        return Err(Error::corrupt("MIDX omits required pack entries"));
    }
    let old = unused.into_iter().map(repack::Old::for_expiry).collect::<Result<Vec<_>>>()?;
    if !retained.iter().all(Pack::verified_unchanged) {
        return Err(Error::invalid("remaining packs changed"));
    }
    let published = writer.publish(&retained, None)?;
    for entry in old {
        entry.retire(repack::ReplacementProof::Retained { packs: &retained, published }, None)?;
    }
    Ok(ExitStatus::Success)
}

#[cfg(test)]
#[test]
fn sidecar_cleanup_keeps_what_is_still_claimed() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("fori-midx-sidecars-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let index = dir.join("multi-pack-index");
    fs::write(&index, [0; 20])?;
    let installed = Stamp::get(&index)?.ok_or("no index")?;
    let file = |name: &str| -> std::result::Result<_, Box<dyn std::error::Error>> {
        let path = dir.join(name);
        fs::write(&path, b"old")?;
        let stamp = Stamp::get(&path)?.ok_or("no file")?;
        Ok((path, stamp))
    };
    let active = file(&format!("multi-pack-index-{}.bitmap", "0".repeat(40)))?;
    let (marked, changed, stale) =
        (file("pack-a.bitmap")?, file("multi-pack-index-a.rev")?, file("multi-pack-index-b.rev")?);
    file("pack-a.keep")?;
    fs::write(&changed.0, b"replaced")?;
    let chain = dir.join("multi-pack-index.d/multi-pack-index-chain");
    fs::create_dir(dir.join("multi-pack-index.d"))?;
    let kept = [active, marked, changed, stale];
    let run = |installed| cleanup_sidecars::<fori_core::Sha1>(&dir, installed, kept.to_vec());

    // A chain, or another index than the one installed, ends the cleanup.
    fs::write(&chain, b"peer")?;
    run(installed);
    assert!(kept.iter().all(|(path, _)| path.exists()));
    fs::remove_file(chain)?;
    run(kept[0].1);
    assert!(kept.iter().all(|(path, _)| path.exists()));

    run(installed);
    assert_eq!(kept.map(|(path, _)| path.exists()), [true, true, true, false]);
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[cfg(test)]
#[test]
fn invalidation_removes_only_what_was_read() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("fori-midx-invalidate-{}", std::process::id()));
    fs::create_dir_all(dir.join("multi-pack-index.d"))?;
    let (index, side) = (dir.join("multi-pack-index"), dir.join("multi-pack-index-a.bitmap"));
    let chain = dir.join("multi-pack-index.d/multi-pack-index-chain");
    let stamp = |path: &Path| Stamp::get(path)?.ok_or_else(|| Error::invalid("no file"));
    let read = || -> Result<Existing> {
        for path in [&index, &side] {
            fs::write(path, b"old").map_err(|e| Error::io("write", path, e))?;
        }
        Ok(Existing {
            stamp: stamp(&index)?,
            members: Default::default(),
            sidecars: vec![(side.clone(), stamp(&side)?)],
        })
    };

    let old = read()?;
    fs::write(&index, b"a peer's index")?;
    assert!(old.remove(&dir).is_err() && index.exists() && side.exists());

    let old = read()?;
    fs::write(&chain, b"peer")?;
    assert!(old.remove(&dir).is_err() && index.exists() && side.exists());
    fs::remove_file(&chain)?;

    let old = read()?;
    fs::write(dir.join("multi-pack-index.lock"), b"")?;
    assert!(old.remove(&dir).is_err() && index.exists() && side.exists());
    fs::remove_file(dir.join("multi-pack-index.lock"))?;

    // A sidecar rewritten since is another writer's.
    let old = read()?;
    fs::write(&side, b"a peer's bitmap")?;
    old.remove(&dir)?;
    assert!(!index.exists() && side.exists());
    read()?.remove(&dir)?;
    assert!(!index.exists() && !side.exists());
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[cfg(test)]
thread_local!(static PEER: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = Default::default());
#[cfg(test)]
fn pause() {
    if let Some(peer) = PEER.take() {
        peer();
    }
}

#[cfg(test)]
#[test]
fn a_layer_file_replaced_after_publication_is_not_advertised() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let root = crate::effects::claim::Claimed::scratch(None)?;
    let sum = fori_core::Id::<fori_core::Sha1>::null();
    let file = root.path().join(format!("multi-pack-index-{sum}.midx"));
    let peer = file.clone();
    PEER.set(Some(Box::new(move || {
        let _ = fs::remove_file(&peer).and_then(|()| fs::write(peer, b"peer"));
    })));
    assert!(publish_layer(root.path(), sum, Some(b"layer"), None, None, None, || Ok(())).is_err());
    assert_eq!(fs::read(file)?, b"peer");
    Ok(())
}
