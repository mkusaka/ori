//! Recorded resolutions. The per-worktree list owns pending paths; the
//! common cache is keyed by canonical conflict content, never by path.
use crate::{Context, ExitStatus, effects::rerere::Locked, prune_packed::Stamp, revision, stage};
use fori_core::{Error, Format, HashKind, Id, RepoPath, Result, Sha1, Sha256};
use fori_diff::text::{
    merge::{Merger, Settings},
    rerere::Normalizer,
};
use fori_refs::LockTimeout;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs,
    io::{ErrorKind, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    match ctx.repo.layout.format {
        Format::Sha1 => execute::<Sha1>(ctx, args),
        Format::Sha256 => execute::<Sha256>(ctx, args),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Key<H: HashKind> {
    id: Id<H>,
    variant: usize,
}
impl<H: HashKind> Key<H> {
    fn stamps(self, cache: &Path) -> Result<[Option<Stamp>; 3]> {
        let stamp = |kind| Stamp::get(&self.file(cache, kind));
        Ok([stamp("preimage")?, stamp("postimage")?, stamp("thisimage")?])
    }

    fn file(self, cache: &Path, kind: &str) -> PathBuf {
        let mut path = cache.join(self.id.hex().as_str());
        if self.variant == 0 {
            path.push(kind);
        } else {
            path.push(format!("{kind}.{}", self.variant));
        }
        path
    }
}
type Pending<H> = BTreeMap<Vec<u8>, Key<H>>;

fn regular(path: &Path, dir: bool) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(m) if if dir { m.is_dir() } else { m.is_file() } => Ok(true),
        Ok(_) => Err(Error::invalid("invalid recorded resolution file type")),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(Error::io("stat", path, e)),
    }
}
fn read(path: &Path) -> Result<Vec<u8>> {
    fs::read(path).map_err(|e| Error::io("read", path, e))
}
fn load<H: HashKind>(path: &Path) -> Result<Pending<H>> {
    let mut entries = Pending::new();
    if !regular(path, false)? {
        return Ok(entries);
    }
    let raw = read(path)?;
    for line in raw.split_inclusive(|b| *b == 0) {
        let record = line.strip_suffix(&[0]).ok_or_else(corrupt)?;
        let mut fields = record.splitn(2, |b| *b == b'\t');
        let mut key = fields.next().ok_or_else(corrupt)?.splitn(2, |b| *b == b'.');
        let id = Id::from_hex(key.next().ok_or_else(corrupt)?).ok_or_else(corrupt)?;
        let variant = key.next().map(revision::number).transpose()?.unwrap_or(0);
        let name = RepoPath::new(fields.next().ok_or_else(corrupt)?)?;
        if entries.insert(name.as_bytes().to_vec(), Key { id, variant }).is_some() {
            return Err(corrupt());
        }
    }
    Ok(entries)
}
fn corrupt() -> Error {
    Error::corrupt("corrupt MERGE_RR")
}
fn save<H: HashKind>(lock: Locked, entries: &Pending<H>) -> Result<()> {
    let mut out = Vec::new();
    for (name, key) in entries {
        out.extend_from_slice(key.id.hex().as_bytes());
        if key.variant != 0 {
            write!(out, ".{}", key.variant).map_err(crate::output_error)?;
        }
        out.push(b'\t');
        out.extend_from_slice(name);
        out.push(0);
    }
    lock.publish(&out)
}

fn conflicts<H: HashKind>(index: &fori_index::Image<H>) -> Result<BTreeMap<&[u8], u8>> {
    let mut paths = BTreeMap::new();
    for slot in index.conflicts() {
        let entry = index.entry(slot)?;
        if entry.stage == 0 {
            continue;
        }
        let mask = paths.entry(entry.path).or_insert(0);
        if entry.mode & 0o170000 == 0o100000 {
            *mask |= match entry.stage {
                2 => 1,
                3 => 2,
                _ => 0,
            };
        }
    }
    Ok(paths)
}

fn timeout(ctx: &Context<'_>) -> Result<LockTimeout> {
    LockTimeout::from_millis(ctx.repo.config.integer("rerere.locktimeout", 1000)?)
}

pub(crate) fn enabled(ctx: &Context<'_>) -> Result<bool> {
    let cache = ctx.repo.layout.common_dir.join("rr-cache");
    let enabled = ctx.repo.config.boolean("rerere.enabled", regular(&cache, true)?)?;
    if enabled {
        timeout(ctx)?;
    }
    if enabled && ctx.repo.config.boolean("rerere.autoupdate", false)? {
        crate::working::check_write_config(ctx)?;
    }
    Ok(enabled)
}
fn execute<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    if let Some((arg, paths)) = args.split_first()
        && arg == "forget"
    {
        if enabled(ctx)? {
            forget::<H>(ctx, paths)?;
        }
        return Ok(ExitStatus::Success);
    }
    let mut skip_locked = false;
    let mut auto = None;
    let mut command = None;
    for arg in args {
        match arg.as_bytes() {
            b"--skip-locked" => skip_locked = true,
            b"--no-skip-locked" => skip_locked = false,
            b"--rerere-autoupdate" => auto = Some(true),
            b"--no-rerere-autoupdate" => auto = Some(false),
            option if option.starts_with(b"--no-no-") => {
                eprintln!("usage: git rerere [clear | forget <pathspec>... | diff | status | remaining | gc]");
                return Ok(ExitStatus::Usage);
            }
            value if command.is_none() => command = Some(value),
            _ => return Err(Error::unsupported("rerere arguments")),
        }
    }
    let command = command.unwrap_or_default();
    if skip_locked && command != b"gc" {
        return Err(Error::invalid("the option '--skip-locked' requires 'gc'"));
    }
    if !matches!(command, b"" | b"status" | b"remaining" | b"clear" | b"gc" | b"diff") {
        return Err(Error::unsupported("rerere command"));
    }
    if !enabled(ctx)? {
        return Ok(ExitStatus::Success);
    }
    let path = ctx.repo.layout.git_dir.join("MERGE_RR");
    let entries = load::<H>(&path)?;
    match command {
        b"status" | b"remaining" => {
            let mut names: BTreeSet<_> = entries.keys().map(Vec::as_slice).collect();
            let image = stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
            if command == b"remaining" {
                let conflicts = conflicts(&image.index)?;
                names.retain(|name| conflicts.contains_key(*name));
                names.extend(conflicts.iter().filter_map(|(&name, &mask)| (mask != 3).then_some(name)));
            }
            for name in names {
                ctx.line(name)?;
            }
        }
        b"diff" => diff(ctx, entries)?,
        b"clear" | b"gc" => prune(ctx, &path, entries, command == b"clear", skip_locked)?,
        _ => {
            if auto == Some(true) {
                crate::working::check_write_config(ctx)?;
            }
            record_inner::<H>(ctx, auto)?;
        }
    }
    Ok(ExitStatus::Success)
}

fn diff<H: HashKind>(ctx: &mut Context<'_>, entries: Pending<H>) -> Result<()> {
    use fori_diff::text::{Options, Unified, Workspace};
    let cache = ctx.repo.layout.common_dir.join("rr-cache");
    let image = stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let mut cleaner = fori_work::Cleaner::new(&ctx.repo, &image.index)?;
    let mut workspace = Workspace::default();
    let options = Unified {
        diff: Options { indent_heuristic: false, ..Default::default() },
        driver: "",
        force_text: true,
        ..Default::default()
    };
    let mut raw = Vec::new();
    let mut output = Vec::new();
    for (name, key) in entries {
        let path = key.file(&cache, "preimage");
        if !regular(&path, false)? || !cleaner.read_raw(&name, &mut raw)? {
            return Err(Error::invalid(format!("unable to generate diff for '{}'", String::from_utf8_lossy(&name))));
        }
        output.clear();
        output.extend_from_slice(b"--- a/");
        output.extend_from_slice(&name);
        output.extend_from_slice(b"\n+++ b/");
        output.extend_from_slice(&name);
        output.push(b'\n');
        workspace.unified(&read(&path)?, &raw, options, &mut output)?;
        ctx.out.write_all(&output).map_err(crate::output_error)?;
    }
    Ok(())
}

/// Recreate the old conflict from the index, even after `add` has moved
/// its stages to REUC. Never overwrite the user's current resolution.
fn forget<H: HashKind>(ctx: &Context<'_>, paths: &[OsString]) -> Result<()> {
    let spec = fori_repo::Pathspec::parse(&ctx.repo.layout.prefix, paths)?;
    if spec.needs_attributes() {
        return Err(Error::unsupported("rerere attribute pathspec"));
    }
    let path = ctx.repo.layout.git_dir.join("MERGE_RR");
    let cache = ctx.repo.layout.common_dir.join("rr-cache");
    let image = stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let mut stages = BTreeMap::new();
    for item in image.index.resolve_undo() {
        let item = item?;
        stages.insert(item.path, item.stages);
    }
    for slot in image.index.conflicts() {
        let entry = image.index.entry(slot)?;
        if let Some(n) = entry.stage.checked_sub(1) {
            let group = stages.entry(entry.path).or_insert([None; 3]);
            *group.get_mut(usize::from(n)).ok_or_else(corrupt)? = Some((entry.mode, entry.id));
        }
    }
    let mut cleaner = fori_work::Cleaner::new(&ctx.repo, &image.index)?;
    let objects = ctx.objects::<H>()?;
    let mut parser = Normalizer::default();
    let mut merger = Merger::default();
    let mut plans = Vec::new();
    let mut blobs = [Vec::new(), Vec::new(), Vec::new()];
    for (name, sides) in stages {
        if !spec.matches(name, None)? {
            continue;
        }
        let [_, Some((left, _)), Some((right, _))] = sides else { continue };
        if [left, right].iter().any(|m| m & 0o170000 != 0o100000) {
            continue;
        }
        let attrs = cleaner.attributes(name, false)?;
        let width = marker(ctx, &attrs)?;
        for (side, blob) in sides.into_iter().zip(&mut blobs) {
            blob.clear();
            if let Some((_, id)) = side
                && objects.read(&id, blob)? != fori_core::ObjectKind::Blob
            {
                return Err(Error::corrupt("expected conflict blob"));
            }
        }
        let [base, ours, theirs] = &blobs;
        let settings = Settings { ours: b"ours", theirs: b"theirs", marker_size: width, ..Settings::low_level() };
        let merged = merger.merge(base, ours, theirs, settings);
        let mut current = Vec::new();
        let Some(id) = parser.image::<H>(&merged.data, width, &mut current)? else { continue };
        let mut selected = None;
        for variant in variants(&cache.join(id.hex().as_str()))? {
            let key = Key { id, variant };
            let pre = key.file(&cache, "preimage");
            let post = key.file(&cache, "postimage");
            if !regular(&pre, false)? || !regular(&post, false)? {
                continue;
            }
            let result = merger.merge(&read(&pre)?, &current, &read(&post)?, Settings::low_level());
            if result.conflicts == 0 && !result.binary {
                selected = Some(key);
                break;
            }
        }
        plans.push((name, selected, current));
    }
    let lock = Locked::take(&path, timeout(ctx)?)?;
    let mut entries = load::<H>(&path)?;
    for (name, selected, current) in plans {
        let display = String::from_utf8_lossy(name);
        let Some(key) = selected else {
            eprintln!("error: no remembered resolution for '{display}'");
            continue;
        };
        lock.store(&key.file(&cache, "thisimage"), &current)?;
        lock.remove(&key.file(&cache, "postimage"))?;
        lock.store(&key.file(&cache, "preimage"), &current)?;
        entries.insert(name.to_vec(), key);
        eprintln!("Updated preimage for '{display}'\nForgot resolution for '{display}'");
    }
    save(lock, &entries)
}

fn variants(dir: &Path) -> Result<BTreeSet<usize>> {
    let mut found = BTreeSet::new();
    if regular(dir, true)? {
        for file in fs::read_dir(dir).map_err(|e| Error::io("read", dir, e))? {
            let file = file.map_err(|e| Error::io("read", dir, e))?;
            let name = file.file_name();
            let mut parts = name.as_bytes().splitn(2, |b| *b == b'.');
            if !matches!(parts.next(), Some(b"preimage" | b"postimage")) {
                continue;
            }
            let variant = parts.next().map(revision::number).transpose()?.unwrap_or(0);
            regular(&file.path(), false)?;
            found.insert(variant);
        }
    }
    Ok(found)
}
fn prune<H: HashKind>(
    ctx: &Context<'_>,
    path: &Path,
    entries: Pending<H>,
    clear: bool,
    skip_locked: bool,
) -> Result<()> {
    let cache = ctx.repo.layout.common_dir.join("rr-cache");
    let wait = if skip_locked { LockTimeout::from_millis(0)? } else { timeout(ctx)? };
    let lock = match Locked::take(path, wait) {
        Err(e) if skip_locked && matches!(e.reason(), fori_core::Reason::Locked(_)) => return Ok(()),
        result => result?,
    };
    if load::<H>(path)? != entries {
        return Err(Error::invalid("MERGE_RR changed"));
    }
    let mut delete = Vec::new();
    if clear {
        for key in entries.into_values() {
            let dir = cache.join(key.id.hex().as_str());
            if regular(&dir, true)? {
                let stamps = key.stamps(&cache)?;
                if stamps[1].is_none() {
                    delete.push((key, stamps));
                }
            }
        }
    } else if regular(&cache, true)? {
        visit_stale(ctx, &cache, false, |key, stamps| {
            delete.push((key, stamps));
            false
        })?;
    }
    for (key, mut stamps) in delete {
        // MERGE_RR.lock does not exclude a recorder in another worktree.
        let pre = key.file(&cache, "preimage");
        if !regular(&cache.join(key.id.hex().as_str()), true)? || key.stamps(&cache)? != stamps {
            continue;
        }
        let saved = if stamps[0].is_some() && stamps[1].is_none() { Some(read(&pre)?) } else { None };
        for (i, kind) in ["preimage", "postimage", "thisimage"].into_iter().enumerate().rev() {
            if stamps[i].is_some() {
                if key.stamps(&cache)? != stamps {
                    break;
                }
                lock.remove(&key.file(&cache, kind))?;
                stamps[i] = None;
            }
        }
        if let Some(saved) = saved
            && regular(&key.file(&cache, "postimage"), false)?
            && !regular(&pre, false)?
        {
            lock.ensure_preimage(&pre, &saved)?;
        }
        lock.remove_empty(&cache.join(key.id.hex().as_str()));
    }
    if clear {
        lock.remove(path)?;
    }
    Ok(())
}

pub(crate) fn gc_needed<H: HashKind>(ctx: &Context<'_>) -> Result<bool> {
    let limit = ctx.repo.config.integer("maintenance.rerere-gc.auto", 512)?;
    if limit <= 0 {
        return Ok(limit < 0);
    }
    let cache = ctx.repo.layout.common_dir.join("rr-cache");
    if !regular(&cache, true)? {
        return Ok(false);
    }
    // Git rerere_gc_needed samples one of 256 prefixes. Count variants,
    // not directories, and stop as soon as the estimate reaches the limit.
    let mut remaining = limit;
    visit_stale::<H>(ctx, &cache, true, |_, _| {
        remaining -= 256;
        remaining <= 0
    })
}

fn visit_stale<H: HashKind>(
    ctx: &Context<'_>,
    cache: &Path,
    sample: bool,
    mut stop: impl FnMut(Key<H>, [Option<Stamp>; 3]) -> bool,
) -> Result<bool> {
    let days = |key: &str, default| {
        let n = match ctx.repo.config.get(key) {
            Some(b"now") => 0,
            Some(b"never") => return Ok(u64::MAX),
            Some(v) if v.ends_with(b".days.ago") || v.ends_with(b".day.ago") => {
                fori_repo::config_integer(v.split(|&b| b == b'.').next().unwrap_or_default())?
            }
            _ => ctx.repo.config.integer(key, default)?,
        };
        u64::try_from(n).map_err(|_| Error::invalid("negative rerere expiry"))
    };
    let resolved = days("gc.rerereresolved", 60)?;
    let unresolved = days("gc.rerereunresolved", 15)?;
    for dir in fs::read_dir(cache).map_err(|e| Error::io("read", cache, e))? {
        let dir = dir.map_err(|e| Error::io("read", cache, e))?;
        if sample && !dir.file_name().as_bytes().starts_with(b"17") {
            continue;
        }
        let Some(id) = Id::<H>::from_hex(dir.file_name().as_bytes()) else { continue };
        for variant in variants(&dir.path())? {
            let key = Key { id, variant };
            let stamps = key.stamps(cache)?;
            let Some(file) = stamps[1].or(stamps[0]) else { continue };
            let age = if stamps[1].is_some() { resolved } else { unresolved };
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
            if now.as_secs().saturating_sub(file.seconds().max(0) as u64) > age.saturating_mul(86400)
                && stop(key, stamps)
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// A successful ordinary commit has no unmerged stages. Only paths
/// already in MERGE_RR can need checkout conversion or autoupdate.
pub(crate) fn preflight_commit<H: HashKind>(ctx: &Context<'_>) -> Result<()> {
    let entries = load::<H>(&ctx.repo.layout.git_dir.join("MERGE_RR"))?;
    if entries.is_empty() {
        return Ok(());
    }
    let image = stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let objects = ctx.objects::<H>()?;
    let auto = ctx.repo.config.boolean("rerere.autoupdate", false)?;
    let mut cleaner =
        fori_work::Cleaner::with_blobs(&ctx.repo, &image.index, |id, buf| objects.read(id, buf).map(|_| ()))?;
    for name in entries.keys() {
        replay_driver(ctx, &cleaner.checkout_attributes(name)?)?;
        if auto && cleaner.stat(name)?.is_some() {
            cleaner.preflight(name)?;
        }
    }
    Ok(())
}
fn replay_driver<'a>(ctx: &'a Context<'_>, attrs: &fori_repo::Resolved<'_>) -> Result<(u16, Option<&'a [u8]>)> {
    use fori_diff::merge::MergeDriver;
    let selection = crate::merge::selection(attrs, &ctx.repo.config, Some(&ctx.repo.config))?;
    let command = match selection.driver {
        MergeDriver::Custom(command) => Some(command),
        MergeDriver::Text => None,
        _ => return Err(Error::unsupported("non-text rerere merge driver")),
    };
    Ok((selection.marker_size, command))
}

fn marker(ctx: &Context<'_>, attrs: &fori_repo::Resolved<'_>) -> Result<u16> {
    let selection = crate::merge::selection(attrs, &ctx.repo.config, None)?;
    if !matches!(selection.driver, fori_diff::merge::MergeDriver::Text) {
        return Err(Error::unsupported("non-text rerere merge driver"));
    }
    Ok(selection.marker_size)
}

pub(crate) fn record<H: HashKind>(ctx: &Context<'_>) -> Result<()> {
    record_with::<H>(ctx, None)
}

pub(crate) fn record_with<H: HashKind>(ctx: &Context<'_>, auto: Option<bool>) -> Result<()> {
    // A hook may have changed attributes after preflight. The command
    // has already published state and cannot be handed off for retry.
    record_inner::<H>(ctx, auto).map_err(|e| match e.reason() {
        fori_core::Reason::Unsupported(reason) => Error::invalid(format!("cannot record resolution: {reason}")),
        _ => e,
    })
}
fn record_inner<H: HashKind>(ctx: &Context<'_>, auto: Option<bool>) -> Result<()> {
    let path = ctx.repo.layout.git_dir.join("MERGE_RR");
    let cache = ctx.repo.layout.common_dir.join("rr-cache");
    let mut entries = load::<H>(&path)?;
    let before = entries.clone();
    let image = stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let auto = auto.unwrap_or(ctx.repo.config.boolean("rerere.autoupdate", false)?);
    let mut resolved = Vec::new();
    let conflicts = conflicts(&image.index)?;
    let mut names: BTreeSet<_> = before.keys().map(Vec::as_slice).collect();
    names.extend(conflicts.iter().filter_map(|(&name, &mask)| (mask == 3).then_some(name)));
    let objects = ctx.objects::<H>()?;
    let mut cleaner =
        fori_work::Cleaner::with_blobs(&ctx.repo, &image.index, |id, buf| objects.read(id, buf).map(|_| ()))?;
    let mut files = Vec::new();
    for name in names {
        let (width, command) = replay_driver(ctx, &cleaner.checkout_attributes(name)?)?;
        if auto && cleaner.stat(name)?.is_some() {
            cleaner.preflight(name)?;
        }
        files.push((RepoPath::new(name)?, width, command));
    }
    let lock = Locked::take(&path, timeout(ctx)?)?;
    if load::<H>(&path)? != before {
        return Err(Error::invalid("MERGE_RR changed"));
    }
    if !regular(&cache, true)? {
        lock.create(&cache)?;
    }
    let mut raw = Vec::new();
    let mut canonical = Vec::new();
    let mut normalizer = Normalizer::default();
    let mut merger = Merger::default();
    for (repo_path, width, command) in files {
        let name = repo_path.as_bytes();
        if !cleaner.read_raw(name, &mut raw)? {
            continue;
        }
        let previous = entries.get(name).copied();
        let Ok(current) = normalizer.image::<H>(&raw, width, &mut canonical) else { continue };
        // A later merge can nest a previously unresolved hunk in a new
        // conflict. The outer conflict has its own cache key; never write
        // its postimage into the old conflict's directory.
        let previous = if let (Some(old), Some(new)) = (previous, current)
            && old.id != new
            && conflicts.get(name) == Some(&3)
        {
            // Discard only an unfinished preimage. A completed variant can
            // be shared by another path or linked worktree.
            if !regular(&old.file(&cache, "postimage"), false)? {
                lock.remove(&old.file(&cache, "preimage"))?;
            }
            None
        } else {
            previous
        };
        let Some(id) = previous.map(|key| key.id).or(current) else { continue };
        let dir = cache.join(id.hex().as_str());
        let used = variants(&dir)?;
        if !regular(&dir, true)? {
            lock.create(&dir)?;
        }
        let display = String::from_utf8_lossy(name);
        if let Some(key) = previous
            && current.is_none()
        {
            let pre = key.file(&cache, "preimage");
            if !regular(&pre, false)? {
                return Err(Error::invalid("missing recorded preimage"));
            }
            lock.resolve(&pre, &key.file(&cache, "postimage"), &raw)?;
            entries.remove(name);
            eprintln!("Recorded resolution for '{display}'.");
            continue;
        }
        let mut reused = false;
        for &variant in &used {
            let key = Key { id, variant };
            let pre = key.file(&cache, "preimage");
            let post = key.file(&cache, "postimage");
            if !regular(&pre, false)? || !regular(&post, false)? {
                continue;
            }
            lock.store(&key.file(&cache, "thisimage"), &canonical)?;
            let base = read(&pre)?;
            let resolution = read(&post)?;
            let outcome = if let Some(script) = command {
                let input = fori_diff::merge::DriverInput {
                    path: name,
                    labels: [b"", b"", b""],
                    data: [&base, &canonical, &resolution],
                    marker_size: width,
                    virtual_base: false,
                };
                match crate::effects::driver::run(ctx.root()?, script, input) {
                    Ok(result) => result,
                    Err(error) => {
                        eprintln!("error: {error}");
                        continue;
                    }
                }
            } else {
                merger.merge(&base, &canonical, &resolution, Settings::low_level())
            };
            if outcome.conflicts != 0 || outcome.binary {
                continue;
            }
            crate::effects::sequence::resolution::replace(ctx.root()?, repo_path, &raw, &outcome.data)?;
            lock.touch(&post)?;
            entries.remove(name);
            if auto {
                resolved.push(name.to_vec());
            } else {
                eprintln!("Resolved '{display}' using previous resolution.");
            }
            reused = true;
            break;
        }
        if !reused {
            let variant = used.iter().copied().enumerate().take_while(|(a, b)| a == b).count();
            let key = previous.unwrap_or(Key { id, variant });
            lock.store(&key.file(&cache, "preimage"), &canonical)?;
            lock.remove(&key.file(&cache, "postimage"))?;
            entries.insert(name.to_vec(), key);
            eprintln!("Recorded preimage for '{display}'");
        }
    }
    if !resolved.is_empty() {
        // Replay has already replaced worktree files. A changed filter or
        // attribute policy now fails the operation, never requests fallback.
        autoupdate(ctx, image, &resolved).map_err(|e| match e.reason() {
            fori_core::Reason::Unsupported(reason) => Error::invalid(format!("cannot stage resolution: {reason}")),
            _ => e,
        })?;
    }
    save(lock, &entries)
}

// These are exact repository paths, not user pathspecs. Stage all reused
// resolutions under one index lock, before publishing the new MERGE_RR.
fn autoupdate<H: HashKind>(ctx: &Context<'_>, image: stage::Snapshot<H>, names: &[Vec<u8>]) -> Result<()> {
    use crate::working::{self, Action, LockedIndex, Updates};
    let objects = ctx.objects::<H>()?;
    let policy = working::policy(ctx)?;
    let lock = LockedIndex::after_preflight(ctx, image)?;
    let base = lock.base();
    let mut updates = Updates::for_image(base);
    let mut cleaner =
        fori_work::Cleaner::with_blobs(&ctx.repo, &base.index, |id, buf| objects.read(id, buf).map(|_| ()))?.for_add();
    let mut data = Vec::new();
    let mut cursor = base.index.cursor();
    for name in names {
        let file = cleaner.stat(name)?.ok_or_else(|| Error::invalid("missing rerere resolution"))?;
        let read = cleaner.read(name, &file, &mut data)?;
        let mode = working::mode(&read.stat, cursor.get(name, 2)?.map(|ours| ours.mode), policy)?;
        let id = objects.write(fori_core::ObjectKind::Blob, &data)?;
        updates.filter_ran |= read.filter_ran;
        updates.push(name, Action::Stage(0, id, mode, read.stat.stat, Default::default()));
        eprintln!("Staged '{}' using previous resolution.", String::from_utf8_lossy(name));
    }
    lock.check(ctx, updates)?.publish(ctx)
}
