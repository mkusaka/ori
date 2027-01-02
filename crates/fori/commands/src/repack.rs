//! Plan against an immutable pack inventory. Retirement is separate from
//! publication: an I/O failure may leave redundant copies, never a gap.
pub(super) mod bitmap;
pub(super) mod cruft;
mod filtered;
pub(super) mod islands;
mod promisor;
pub(crate) mod retirement;
mod rollup;
#[cfg(test)]
pub(crate) mod tests;
use crate::multi_pack_index::{Existing, Writer, pack_name};
use crate::prune_packed::{Pack, Stamp, catalogs};
use crate::{Context, ExitStatus, count_objects, prune, prune_packed, ranges, revision};
use fori_core::{Error, FileMode, Format, HashKind, Id, Reason, Result, Sha1, Sha256, TempFile};
use fori_history::{Peel, peel_with_reader};
use fori_odb::{ObjectStore, PackOptions, ReceiveOptions, ReceivedPack};
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Seek, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Selection {
    #[default]
    Incremental,
    All,
    Keep,
    Loosen,
    Cruft,
    Geometric(usize),
}
#[derive(Default)]
pub(super) enum BasePacks {
    #[default]
    None,
    Named(HashSet<OsString>),
    Largest,
    Threshold {
        bytes: u64,
        auto_limit: Option<usize>,
    },
}

impl BasePacks {
    // Only exclude packs in this plan. Creating .keep on a published pack
    // changes what another collector sees between selection and retirement.
    fn select<H: HashKind>(&self, packs: &[Pack<H>]) -> Result<HashSet<PathBuf>> {
        let mut keep = HashSet::new();
        if matches!(self, Self::None) {
            return Ok(keep);
        }
        let mut largest: Option<&Pack<H>> = None;
        for pack in packs {
            if let Self::Named(names) = self {
                if pack.path.file_name().is_some_and(|name| names.contains(name)) {
                    keep.insert(pack.path.clone());
                }
                continue;
            }
            if fori_odb::temporary_pack(&pack.path) || Stamp::get(&pack.path.with_extension("mtimes"))?.is_some() {
                continue;
            }
            if largest.is_none_or(|prior| prior.size() < pack.size()) {
                largest = Some(pack);
            }
            if let Self::Threshold { bytes, .. } = self
                && pack.size() >= *bytes
            {
                keep.insert(pack.path.clone());
            }
        }
        if matches!(self, Self::Largest)
            || matches!(self, Self::Threshold { auto_limit: Some(limit), .. } if keep.len() >= *limit)
        {
            keep.clear();
            if let Some(pack) = largest {
                keep.insert(pack.path.clone());
            }
        }
        Ok(keep)
    }
}

#[derive(Default)]
struct Options {
    selection: Selection,
    bases: BasePacks,
    delete: bool,
    quiet: bool,
    local: bool,
    server: bool,
    midx: bool,
    rollup: bool,
    bitmap: bool,
    pack: PackOptions,
    filter: Option<Vec<u8>>,
    pack_kept: bool,
    pack_limit: u64,
    filter_to: Option<PathBuf>,
    cruft_limit: u64,
    combine_below: u64,
    cruft_pack: Option<PackOptions>,
    expiry: u64,
    expire_logs: bool,
    incremental_gc: bool,
    full_gc: bool,
    recent_hook: bool,
    shallow: Option<Stamp>,
    islands: Option<bool>,
}

impl Options {
    fn configure_bitmap(&mut self, requested: bool, automatic: bool, pack_kept: Option<bool>) {
        // Bare repositories default to a bitmap only for a full per-pack write.
        let full = !matches!(self.selection, Selection::Incremental | Selection::Geometric(_));
        self.bitmap = requested && (!automatic || (full && !self.midx));
        self.pack_kept = self.selection != Selection::Incremental
            && pack_kept.unwrap_or(self.bitmap && !automatic && full && !self.midx);
    }

    fn configure_limits(&mut self, ctx: &Context<'_>) -> Result<()> {
        if let Some(value) = ctx.repo.config.raw("pack.packsizelimit") {
            let configured = pack_size(value).ok_or_else(|| Error::invalid("invalid pack.packSizeLimit"))?;
            if self.pack_limit == 0 {
                self.pack_limit = pack_limit(configured);
            }
        }
        if self.cruft_limit == 0 {
            self.cruft_limit = self.pack_limit;
        }
        Ok(())
    }

    fn defaults(ctx: &Context<'_>) -> Result<Self> {
        let cfg = &ctx.repo.config;
        let storage = ctx.storage()?;
        Ok(Options {
            server: cfg.boolean("repack.updateserverinfo", true)?,
            pack: PackOptions {
                compression: storage.pack_compression,
                threads: storage.pack_threads.unwrap_or(0),
                window: usize::try_from(cfg.integer("pack.window", 10)?).map_err(|_| Error::invalid("pack.window"))?,
                window_memory: usize::try_from(cfg.integer("pack.windowmemory", 0)?)
                    .map_err(|_| Error::invalid("pack.windowMemory"))?,
                depth: usize::try_from(cfg.integer("pack.depth", 50)?).map_err(|_| Error::invalid("pack.depth"))?,
                delta_base_offset: cfg.boolean("repack.usedeltabaseoffset", true)?,
                ..Default::default()
            },
            ..Self::default()
        })
    }
}

#[derive(Default)]
struct BitmapConfig {
    write: Option<bool>,
    pack_kept: Option<bool>,
}

impl BitmapConfig {
    fn read(ctx: &Context<'_>) -> Result<Self> {
        let mut config = Self::default();
        // Both bitmap spellings set the same option, in configuration order.
        for (_, key, value) in ctx.repo.config.entries() {
            match key {
                b"repack.writebitmaps" | b"pack.writebitmaps" => config.write = Some(fori_repo::config_boolean(value)?),
                b"repack.packkeptobjects" => config.pack_kept = Some(fori_repo::config_boolean(value)?),
                _ => (),
            }
        }
        Ok(config)
    }

    fn enabled(&self, ctx: &Context<'_>) -> bool {
        self.write.unwrap_or(ctx.repo.layout.worktree.is_none())
    }
}

pub(super) fn pack_size(value: Option<&[u8]>) -> Option<u64> {
    let size = value.and_then(|v| fori_repo::config_unsigned(v).ok());
    if size.is_none() {
        let _ = writeln!(io::stderr().lock(), "error: pack size requires an unsigned integer");
    }
    size
}

pub(super) fn pack_limit(size: u64) -> u64 {
    if size != 0 && size < 1 << 20 {
        let _ = writeln!(io::stderr().lock(), "warning: minimum pack size limit is 1 MiB");
        return 1 << 20;
    }
    size
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let cfg = &ctx.repo.config;
    let mut opts = Options::defaults(ctx)?;
    let config = BitmapConfig::read(ctx)?;
    let mut bitmap = config.enabled(ctx);
    let mut pack_kept = config.pack_kept;
    let mut cruft = false;
    let mut explicit_expiration = false;
    let mut keep = false;
    let mut keep_names = HashSet::new();
    let mut geometry = None;
    let mut filters = Vec::new();
    let mut external = None;
    let mut dropping = false;
    let mut dry = false;
    let mut explicit_bitmap = false;
    let mut path_walk = None;
    let mut incremental = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            b"--quiet" => opts.quiet = true,
            b"--no-quiet" => opts.quiet = false,
            b"--local" | b"--no-local" => opts.local = arg == "--local",
            b"--no-write-bitmap-index" => bitmap = false,
            b"--write-bitmap-index" => {
                bitmap = true;
                explicit_bitmap = true;
            }
            b"--delta-islands" | b"--no-delta-islands" => opts.islands = Some(arg == "--delta-islands"),
            b"--drop-filtered" => dropping = true,
            b"--dry-run" => dry = true,
            raw if let Some(value) = raw.strip_prefix(b"--filter-to=") => external = Some(value),
            raw if let Some(value) = raw.strip_prefix(b"--filter=") => filters.push(value),
            b"--pack-kept-objects" | b"--no-pack-kept-objects" => pack_kept = Some(arg == "--pack-kept-objects"),
            b"--path-walk" | b"--no-path-walk" => path_walk = Some(arg == "--path-walk"),
            raw if let Some(value) = raw.strip_prefix(b"--max-pack-size=") => {
                let Some(size) = pack_size(Some(value)) else { return Ok(ExitStatus::Usage) };
                opts.pack_limit = pack_limit(size);
            }
            raw if let Some(value) = raw.strip_prefix(b"--window=") => opts.pack.window = revision::number(value)?,
            raw if let Some(value) = raw.strip_prefix(b"--window-memory=") => {
                opts.pack.window_memory =
                    usize::try_from(fori_repo::config_integer(value)?).map_err(|_| Error::invalid("window memory"))?;
            }
            raw if let Some(value) = raw.strip_prefix(b"--depth=") => opts.pack.depth = revision::number(value)?,
            b"--keep-pack" => {
                let Some(name) = args.next() else { return Ok(ExitStatus::Usage) };
                keep_names.insert(name.clone());
            }
            b"--no-keep-pack" => keep_names.clear(),
            raw if raw.starts_with(b"--keep-pack=") => {
                let name = raw.strip_prefix(b"--keep-pack=").unwrap_or_default();
                keep_names.insert(std::ffi::OsStr::from_bytes(name).to_owned());
            }
            b"--keep-unreachable" => keep = true,
            b"--no-keep-unreachable" => keep = false,
            b"--cruft" => cruft = true,
            raw if let Some(value) = raw.strip_prefix(b"--max-cruft-size=") => {
                let Some(size) = pack_size(Some(value)) else { return Ok(ExitStatus::Usage) };
                opts.cruft_limit = pack_limit(size);
            }
            b"--no-combine-cruft-below-size" => opts.combine_below = 0,
            raw if raw == b"--combine-cruft-below-size" || raw.starts_with(b"--combine-cruft-below-size=") => {
                let Some(value) =
                    raw.strip_prefix(b"--combine-cruft-below-size=").or_else(|| args.next().map(|s| s.as_bytes()))
                else {
                    return Ok(ExitStatus::Usage);
                };
                // This selects inputs by actual bytes, not the 1 MiB output-size floor.
                let Some(size) = fori_repo::config_integer(value).ok().and_then(|n| u64::try_from(n).ok()) else {
                    return Ok(ExitStatus::Usage);
                };
                opts.combine_below = size;
            }
            b"--no-cruft" => cruft = false,
            b"--cruft-expiration" => {
                let Some(value) = args.next() else { return Ok(ExitStatus::Usage) };
                explicit_expiration = true;
                opts.expiry = prune::expiry(value.as_bytes())?;
            }
            value if value.starts_with(b"--cruft-expiration=") => {
                explicit_expiration = true;
                opts.expiry = prune::expiry(value.strip_prefix(b"--cruft-expiration=").unwrap_or_default())?;
            }
            b"--no-write-midx" | b"--write-midx" | b"--write-midx=" | b"--write-midx=incremental" => {
                opts.midx = arg != "--no-write-midx";
                incremental = arg == "--write-midx=incremental";
            }
            b"-g" | b"--geometric" => {
                let Some(value) = args.next() else { return Ok(ExitStatus::Usage) };
                geometry = Some(revision::number(value.as_bytes())?);
            }
            value if value.starts_with(b"--geometric=") || value.starts_with(b"-g") => {
                let value =
                    value.strip_prefix(b"--geometric=").or_else(|| value.strip_prefix(b"-g")).unwrap_or_default();
                geometry = Some(revision::number(value)?);
            }
            [b'-', flags @ ..] if !flags.is_empty() && !flags.starts_with(b"-") => {
                for flag in flags {
                    match flag {
                        b'a' => opts.selection = Selection::All,
                        b'A' => opts.selection = Selection::Loosen,
                        b'd' => opts.delete = true,
                        b'k' => keep = true,
                        b'q' => opts.quiet = true,
                        b'l' => opts.local = true,
                        b'n' => opts.server = false,
                        b'm' => {
                            incremental = false;
                            opts.midx = true;
                        }
                        b'i' => opts.islands = Some(true),
                        b'f' => opts.pack.reuse_deltas = false,
                        b'F' => {
                            opts.pack.reuse_objects = false;
                            opts.pack.reuse_deltas = false;
                        }
                        b'b' => {
                            bitmap = true;
                            explicit_bitmap = true;
                        }
                        _ => return Err(Error::unsupported("repack option")),
                    }
                }
            }
            _ => return Err(Error::unsupported("repack option")),
        }
    }
    opts.configure_limits(ctx)?;
    if opts.pack_limit != 0 && !dropping && external.is_none() && geometry.is_none() && crate::fsck::has_promisor(ctx)?
    {
        return Err(Error::unsupported("pack size limit with special repack layout"));
    }
    let kept_geometry = geometry.is_some() && !incremental && !cruft && !opts.local;
    let ordinary = geometry.is_none();
    if pack_kept == Some(true) && (dropping || (filters.is_empty() && !kept_geometry && !ordinary)) {
        return Err(Error::unsupported("pack-kept-objects with special repack layout"));
    }
    if dropping && external.is_some() {
        return Err(Error::invalid("options '--drop-filtered' and '--filter-to' cannot be used together"));
    }
    if dry && !dropping {
        return Err(Error::invalid("--dry-run only takes effect with --drop-filtered"));
    }
    if let Some(raw) = external {
        if filters.is_empty() {
            return Err(Error::invalid("option '--filter-to' can only be used along with '--filter'"));
        }
        opts.filter_to = Some(filtered::destination(ctx, raw)?);
    }
    if opts.islands == Some(true)
        && cfg.raw("pack.island").is_some()
        && (incremental || !filters.is_empty() || dropping)
    {
        return Err(Error::unsupported("filtered or incremental delta islands"));
    }
    if dropping {
        let [raw] = filters.as_slice() else {
            return Err(Error::invalid("--drop-filtered requires --filter"));
        };
        if opts.selection != Selection::All {
            return Err(Error::invalid("--drop-filtered requires -a"));
        }
        if !raw.starts_with(b"blob:limit=") {
            return Err(Error::invalid("--drop-filtered only supports --filter=blob:limit=<n> for now"));
        }
        if explicit_bitmap && bitmap {
            return Err(Error::invalid("options '--drop-filtered' and '--write-bitmap-index' cannot be used together"));
        }
        if !crate::fsck::has_promisor(ctx)? {
            return Err(Error::invalid("--drop-filtered requires a promisor remote"));
        }
        if !dry || geometry.is_some() || cruft || keep || opts.midx || !keep_names.is_empty() {
            return Err(Error::unsupported("dropping filtered objects"));
        }
        let limit = filtered::limit(raw)?;
        return match ctx.repo.layout.format {
            Format::Sha1 => filtered::preview::<Sha1>(ctx, limit),
            Format::Sha256 => filtered::preview::<Sha256>(ctx, limit),
        };
    }
    if incremental {
        for (key, option, min) in
            [("midxsplitfactor", "split-factor", 2), ("midxnewlayerthreshold", "new-layer-threshold", 1)]
        {
            let value = cfg.integer(&format!("repack.{key}"), min)?;
            if value < min {
                return Err(Error::invalid(format!("invalid value for --midx-{option}: {value}")));
            }
        }
        opts.rollup = opts.delete && geometry.is_some();
        if opts.delete != geometry.is_some() || opts.selection != Selection::Incremental || cruft {
            return Err(Error::unsupported("incremental multi-pack-index retirement"));
        }
    }
    if !filters.is_empty() {
        if explicit_bitmap && bitmap {
            return Err(Error::invalid("options '--filter' and '--write-bitmap-index' cannot be used together"));
        }
        if opts.selection != Selection::All
            || !opts.delete
            || opts.local
            || opts.midx
            || bitmap
            || cruft
            || keep
            || !keep_names.is_empty()
        {
            return Err(Error::unsupported("filtered repack layout"));
        }
        opts.filter = Some(filtered::spec(&filters)?);
    }
    // Even an explicit 'never' selects a full cruft rewrite.
    if explicit_expiration {
        opts.combine_below = 0;
    }
    if opts.expiry != 0 {
        if !cruft {
            return Err(Error::unsupported("cruft expiration without --cruft"));
        }
        prune::check_repack_layout(ctx, true)?;
        opts.recent_hook = ctx.repo.config.raw("gc.recentobjectshook").is_some();
        // Cruft uses a timestamp cutoff, not prune's unconditional expiry sentinel.
        if opts.expiry == u64::MAX {
            opts.expiry = std::time::UNIX_EPOCH.elapsed().map_err(|_| Error::invalid("system time"))?.as_secs();
        }
    }
    if cruft {
        if opts.selection == Selection::Loosen {
            return Err(Error::invalid("--cruft and -A are incompatible"));
        }
        opts.selection = Selection::Cruft;
    }
    if keep {
        if matches!(opts.selection, Selection::Loosen | Selection::Cruft) {
            return Err(Error::invalid("-k/--keep-unreachable is incompatible with -A or --cruft"));
        }
        if opts.selection == Selection::All && opts.delete {
            opts.selection = Selection::Keep;
        } else if opts.selection != Selection::All {
            return Err(Error::unsupported("--keep-unreachable without -a"));
        }
    }
    // Only explicit -ad expires unselected packed objects regardless of
    // age. GC and geometric maintenance never select this mode.
    if opts.selection == Selection::All && opts.delete {
        opts.recent_hook = cfg.raw("gc.recentobjectshook").is_some();
        if ctx.repo.layout.worktree.is_none()
            && crate::fsck::has_promisor(ctx)?
            && !bitmap
            && !opts.midx
            && keep_names.is_empty()
            && !opts.local
            && cfg.raw("gc.recentobjectshook").is_none()
            && (filters.is_empty() || opts.filter_to.is_some())
        {
            // A hydrated server may keep its marked packs, then split the
            // complete store after the caller explicitly removes the markers.
            prune::standalone_layout(ctx)?;
            if filters.is_empty() {
                return match ctx.repo.layout.format {
                    Format::Sha1 => filtered::marked::<Sha1>(ctx),
                    Format::Sha256 => filtered::marked::<Sha256>(ctx),
                };
            }
        } else if !opts.midx
            && filters.is_empty()
            && !incremental
            && !crate::fsck::has_promisor(ctx)?
            && let Some(stamp) = Stamp::get(&ctx.repo.layout.common_dir.join("shallow"))?
        {
            prune::standalone_layout(ctx)?;
            opts.shallow = Some(stamp);
        } else {
            prune::check_repack_layout(ctx, true)?;
        }
        opts.expiry = u64::MAX;
    }
    if let Some(factor) = geometry {
        if opts.selection != Selection::Incremental || factor < 2 {
            return Err(Error::invalid("incompatible geometric repack"));
        }
        opts.selection = Selection::Geometric(factor);
    }
    let by_path = opts.selection == Selection::All && opts.shallow.is_none() && opts.filter.is_none() && !incremental;
    if path_walk == Some(true) && !by_path {
        return Err(Error::unsupported("path walk repack layout"));
    }
    opts.pack.preserve_order = by_path && path_walk.unwrap_or(cfg.boolean("pack.usepathwalk", false)?);
    if !keep_names.is_empty() {
        opts.bases = BasePacks::Named(keep_names);
    }
    opts.configure_bitmap(bitmap, !explicit_bitmap && config.write.is_none(), pack_kept);
    if incremental {
        // The layer writer, not the ordinary pack installer, owns the bitmap.
        opts.midx = false;
        let layer_bitmap = std::mem::take(&mut opts.bitmap);
        return match ctx.repo.layout.format {
            Format::Sha1 => append_midx::<Sha1>(ctx, opts, layer_bitmap),
            Format::Sha256 => append_midx::<Sha256>(ctx, opts, layer_bitmap),
        };
    }
    match ctx.repo.layout.format {
        Format::Sha1 => prepare::<Sha1>(ctx, opts)?.run(ctx, None),
        Format::Sha256 => prepare::<Sha256>(ctx, opts)?.run(ctx, None),
    }
}

fn append_midx<H: HashKind>(ctx: &mut Context<'_>, mut opts: Options, bitmap: bool) -> Result<ExitStatus> {
    let root = &ctx.repo.layout.objects_dir;
    let dir = root.join("pack");
    let layers = dir.join("multi-pack-index.d");
    let chain = layers.join("multi-pack-index-chain");
    if ctx.storage()?.shared_repository != 0 || Stamp::get(&dir.join("multi-pack-index"))?.is_some() {
        return Err(Error::unsupported("shared or monolithic MIDX conversion"));
    }
    if !matches!(ctx.repo.config.integer("midx.version", 1)?, 1 | 2) {
        return Err(Error::invalid("unknown MIDX version"));
    }
    if layers.try_exists().map_err(|e| Error::io("stat", &layers, e))?
        && !layers.symlink_metadata().is_ok_and(|m| m.is_dir())
    {
        return Err(Error::unsupported("non-directory MIDX layers"));
    }
    if Stamp::get(&chain.with_extension("lock"))?.is_some() {
        return Err(Error::invalid("MIDX chain locked"));
    }
    // A first layer or an untouched tip can use the ordinary append writer.
    // Only the compaction path may replace a chain while retiring donors.
    let geometric = opts.rollup;
    let prior = Stamp::get(&chain)?;
    opts.rollup = geometric && prior.is_some();
    opts.bitmap = opts.rollup && bitmap;
    let prepared = prepare::<H>(ctx, opts)?;
    if let Some(tip) = &prepared.plan.tip
        && !tip.append_only
    {
        if tip.missing_preference {
            let _ = writeln!(io::stderr().lock(), "error: could not find preferred pack for MIDX base");
            return Ok(ExitStatus::Code(255));
        }
        return prepared.run(ctx, None);
    }
    if geometric
        && (!prepared.plan.old.is_empty()
            || prepared.plan.promisor.is_some()
            || prepared.plan.existing.is_some()
            || prepared.store.dirs().nth(1).is_some()
            || crate::fsck::has_promisor(ctx)?)
    {
        return Err(Error::unsupported("incremental MIDX append with special geometry"));
    }
    if Stamp::get(&chain)? != prior {
        return Err(Error::invalid("MIDX chain changed during repack"));
    }
    if prior.is_some() {
        if bitmap {
            let mut count = 0;
            let prefix = prepared.store.visit_multi_pack_prefix_paths(
                root,
                None,
                true,
                |sum, len| {
                    let path = layers.join(format!("multi-pack-index-{sum}.rev"));
                    let Some(stamp) = Stamp::get(&path)? else { return Ok(None) };
                    crate::multi_pack_index::read_reverse(&path, stamp, len)
                },
                |_, _| count += 1,
            )?;
            match prefix.order {
                Err(sum) => {
                    if prepared.plan.ids.is_empty() {
                        // Git copies the chain without a bitmap step only when
                        // every physical pack is indexed, including aliases.
                        let indexed = prefix.paths.into_iter().collect::<HashSet<_>>();
                        let packs = prune_packed::index_inputs::<H>(&dir)?;
                        if !packs.is_empty()
                            && packs.len() == indexed.len()
                            && packs.iter().all(|p| indexed.contains(&p.path))
                        {
                            return prepared.run(ctx, None);
                        }
                        nothing_new(ctx, prepared.options.quiet)?;
                    }
                    return Ok(crate::multi_pack_index::missing_reverse(sum));
                }
                Ok(rows) if rows.len() != count => return Err(Error::unsupported("incomplete MIDX bitmap base")),
                Ok(_) => (),
            }
        } else {
            prepared.store.verify_multi_pack_index(root)?;
        }
    }
    if prepared.plan.ids.is_empty() && prune_packed::midx_catalogs::<H>(&dir)?.is_empty() {
        return Err(Error::unsupported("empty MIDX chain"));
    }
    let status = prepared.run(ctx, None)?;
    if status != ExitStatus::Success {
        return Ok(status);
    }
    // Reopen after installing the pack; the layer writer locks and rechecks
    // the chain and the fresh pack inventory before publishing the new tip.
    let flag = if bitmap { "--bitmap" } else { "--no-bitmap" };
    crate::multi_pack_index::run(ctx, &["write".into(), "--incremental".into(), flag.into()])
}

fn nothing_new(ctx: &mut Context<'_>, quiet: bool) -> Result<()> {
    if !quiet {
        ctx.line(b"Nothing new to pack.")?;
    }
    Ok(())
}

const SOURCE_CHANGED: &str = "source pack changed before repack";

pub(super) fn source_changed(error: &Error) -> bool {
    matches!(error.reason(), fori_core::Reason::Invalid(text) if text == SOURCE_CHANGED)
}

// These failures invalidate an inventory, not the data or the replacement proof.
// A collector can replan using the full proof; it cannot continue the old retirement.
pub(super) fn inventory_changed(error: &Error) -> bool {
    source_changed(error)
        || matches!(error.reason(),
            Reason::Io { action: "verify pack" | "mark for repack", source, .. } if source.kind() == io::ErrorKind::Interrupted)
        || matches!(error.reason(), Reason::Invalid(text) if matches!(text.as_str(),
            "missing replacement pack" | "replacement changed during repack" | "replacement pack changed"
            | "pack inventory changed during retention walk"))
}

pub(super) struct Prepared<H: HashKind> {
    store: ObjectStore<H>,
    options: Options,
    plan: Plan<H>,
}
impl<H: HashKind> Prepared<H> {
    pub(super) fn retires(&self) -> bool {
        self.options.delete
    }

    pub(super) fn check_sources(&self) -> Result<()> {
        if let Some(batch) = &self.plan.promisor {
            batch.check()?;
        }
        if self.plan.old.iter().any(|old| !unmarked(&old.pack.path)) {
            return Err(Error::invalid("source pack changed before repack (protection marker)"));
        }
        if self.plan.old.iter().any(|old| !old.pack.planned_unchanged()) {
            return Err(Error::invalid(SOURCE_CHANGED));
        }
        Ok(())
    }

    pub(super) fn run(
        mut self,
        ctx: &mut Context<'_>,
        mut horizon: Option<&mut prune::Horizon<H>>,
    ) -> Result<ExitStatus> {
        #[cfg(test)]
        tests::pause(tests::Phase::Planned, ctx.repo.layout.worktree.as_deref());
        self.check_sources()?;
        if let Some(horizon) = horizon.as_deref_mut() {
            horizon.pack = self.plan.expiry_pack.take();
        }
        // Unlike GC, repack has no mandate to expire pre-existing loose
        // objects. Only consider copies created by this repack itself.
        let expiry = self.options.expiry;
        if horizon.is_none() && expiry != 0 && !self.plan.loose.is_empty() {
            // Operation-only objects may be named with abbreviated IDs.
            // Only repack through this state when nothing needs expiration.
            if prune::sequencing(ctx)? {
                return Err(Error::unsupported("repack expiration with special reachability"));
            }
            let mut created = prune::Horizon::empty();
            created.shallow = self.options.shallow;
            let status = apply(ctx, &self.store, self.options, self.plan, Some(&mut created))?;
            if status != ExitStatus::Success {
                return Ok(status);
            }
            return created.prune(ctx, expiry);
        }
        apply(ctx, &self.store, self.options, self.plan, horizon)
    }
}

pub(super) fn gc<H: HashKind>(
    ctx: &Context<'_>,
    full: bool,
    cruft_limit: Option<u64>,
    aggressive: bool,
    expiry: u64,
    expire_logs: bool,
    bases: BasePacks,
) -> Result<Prepared<H>> {
    let mut opts = Options::defaults(ctx)?;
    let cfg = &ctx.repo.config;
    let config = BitmapConfig::read(ctx)?;
    opts.quiet = true;
    opts.delete = true;
    opts.local = true;
    opts.expiry = expiry;
    opts.expire_logs = expire_logs;
    opts.incremental_gc = !full;
    opts.full_gc = full;
    if let Some(raw) = cfg.get("gc.repackfilter") {
        opts.filter = Some(filtered::spec(&[raw])?);
        opts.filter_to = cfg.get("gc.repackfilterto").map(|path| filtered::destination(ctx, path)).transpose()?;
    }
    if full {
        opts.bases = bases;
        opts.selection = if let Some(limit) = cruft_limit.filter(|_| expiry != u64::MAX) {
            opts.cruft_limit = limit;
            Selection::Cruft
        } else {
            Selection::Loosen
        };
        opts.configure_bitmap(config.enabled(ctx), config.write.is_none(), config.pack_kept);
    }
    if opts.filter.is_some() && opts.bitmap {
        return Err(Error::unsupported("filtered gc repack with bitmaps"));
    }
    if aggressive {
        opts.pack.reuse_deltas = false;
        if let Ok(window @ 1..) = usize::try_from(cfg.integer("gc.aggressivewindow", 250)?) {
            opts.pack.window = window;
        }
        if let Ok(depth @ 1..) = usize::try_from(cfg.integer("gc.aggressivedepth", 50)?) {
            opts.pack.depth = depth;
        }
    }
    prepare_collection(ctx, opts)
}

pub(super) const GEOMETRIC_BITMAP_CONFLICT: &str = "Incremental repacks are incompatible with bitmap indexes.  Use\n\
    --no-write-bitmap-index or disable the pack.writeBitmaps configuration.";

pub(super) fn geometric_task<H: HashKind>(
    ctx: &Context<'_>,
    auto: bool,
    expire_logs: bool,
) -> Result<Option<Prepared<H>>> {
    let cfg = &ctx.repo.config;
    if ctx.repo.layout.precious_objects {
        return Ok(None);
    }
    let Some((factor, full)) = geometric_due::<H>(ctx, auto)? else { return Ok(None) };
    let mut opts = Options::defaults(ctx)?;
    opts.local = true;
    opts.delete = true;
    opts.quiet = true;
    opts.midx = cfg.boolean("core.multipackindex", true)?;
    opts.expire_logs = expire_logs;
    // If the entire geometry collapses, use the same protected full repack
    // as GC, but leave loose expiration to GC's own prune pass.
    opts.selection = if !full {
        Selection::Geometric(factor)
    } else {
        opts.expiry = prune::cutoff(cfg.get("gc.pruneexpire").unwrap_or(b"2.weeks.ago"))?;
        if opts.expiry != 0 {
            prune::check_layout(ctx, false)?;
        }
        if opts.expiry == u64::MAX {
            Selection::All
        } else if cfg.boolean("gc.cruftpacks", true)? {
            Selection::Cruft
        } else {
            Selection::Loosen
        }
    };
    let config = BitmapConfig::read(ctx)?;
    if let Some(value) = cfg.raw("gc.maxcruftsize") {
        let size = pack_size(value).ok_or_else(|| Error::invalid("invalid gc.maxCruftSize"))?;
        if opts.selection == Selection::Cruft {
            opts.cruft_limit = pack_limit(size);
        }
    }
    // The maintenance threshold ignores kept packs; the selected repack reads the policy.
    opts.configure_bitmap(config.enabled(ctx), config.write.is_none(), config.pack_kept);
    prepare_collection(ctx, opts).map(Some)
}

fn prepare_collection<H: HashKind>(ctx: &Context<'_>, mut opts: Options) -> Result<Prepared<H>> {
    opts.configure_limits(ctx)?;
    // A partial per-pack bitmap is invalid even if alternates would later disable it.
    if opts.bitmap && !opts.midx && matches!(opts.selection, Selection::Geometric(_)) {
        return Err(Error::invalid(GEOMETRIC_BITMAP_CONFLICT));
    }
    let mut prepared = prepare(ctx, opts)?;
    let plan = &mut prepared.plan;
    let opts = &prepared.options;
    // GC can update refs and expire logs before running the repack. Check
    // the output pin budget now, not after those changes have committed.
    if opts.pack_limit != 0 {
        let sources = plan.old.iter().map(|old| &old.pack.catalog).collect::<Vec<_>>();
        if !plan.ids.is_empty() {
            let parts = prepared.store.indexed_parts(
                &plan.ids,
                &opts.pack,
                (&sources, None, plan.names.as_ref()),
                opts.pack_limit,
            )?;
            plan.parts = partition_ranges(&plan.ids, parts)?;
        }
        if let Some(ids) = &plan.filtered {
            // External packs are written without the local reuse catalog. Even
            // an empty complement needs a zero-row receipt.
            let prior = opts.filter_to.is_none().then_some(sources.as_slice());
            let parts = prepared.store.filtered_parts(ids, &opts.pack, prior, opts.pack_limit)?;
            plan.filtered_parts = partition_ranges(ids, parts)?;
        }
    }
    Ok(prepared)
}

fn partition_ranges<T>(ids: &[T], parts: Vec<&[T]>) -> Result<Vec<std::ops::Range<usize>>> {
    let mut ranges = Vec::with_capacity(parts.len());
    let mut start = 0;
    for part in parts {
        let end = start + part.len();
        ranges.push(start..end);
        start = end;
    }
    if ranges.is_empty() || start != ids.len() {
        return Err(Error::invalid("incomplete repack partition"));
    }
    Ok(ranges)
}

fn planned_parts<T>(ids: &[T], ranges: Vec<std::ops::Range<usize>>) -> Result<Vec<&[T]>> {
    ranges.into_iter().map(|range| ids.get(range).ok_or_else(|| Error::invalid("invalid repack partition"))).collect()
}

pub(super) fn geometric_due<H: HashKind>(ctx: &Context<'_>, auto: bool) -> Result<Option<(usize, bool)>> {
    let limit = if auto { crate::gc::number(ctx, "maintenance.geometric-repack.auto", 6700)? } else { -1 };
    if limit == 0 {
        return Ok(None);
    }
    let factor = usize::try_from(crate::gc::number(ctx, "maintenance.geometric-repack.splitfactor", 2)?)
        .ok()
        .filter(|n| *n >= 2)
        .ok_or_else(|| Error::invalid("invalid geometric split factor"))?;
    let root = &ctx.repo.layout.objects_dir;
    let mut weights = Vec::new();
    for pack in catalogs::<H>(&root.join("pack"))? {
        if plain(&pack.path) && Stamp::get(&pack.path.with_extension("mtimes"))?.is_none() {
            weights.push(pack.catalog.count());
        }
    }
    weights.sort_unstable();
    let cut = split(&weights, factor)?;
    if cut == 0 && limit > 0 && !crate::gc::too_many_loose::<H>(root, limit as usize) {
        return Ok(None);
    }
    Ok(Some((factor, cut == weights.len())))
}

fn prepare<H: HashKind>(ctx: &Context<'_>, mut opts: Options) -> Result<Prepared<H>> {
    let cfg = &ctx.repo.config;
    let storage = ctx.storage()?;
    let mut store = ctx.objects::<H>()?;
    if opts.selection == Selection::Cruft {
        let mut cruft = opts.pack.clone();
        if let Some(raw) = cfg.get("repack.cruftwindowmemory") {
            cruft.window_memory = usize::try_from(fori_repo::config_integer(raw)?)
                .map_err(|_| Error::invalid("repack.cruftWindowMemory"))?;
        }
        for (key, value) in [
            ("repack.cruftwindow", &mut cruft.window),
            ("repack.cruftdepth", &mut cruft.depth),
            ("repack.cruftthreads", &mut cruft.threads),
        ] {
            if let Some(raw) = cfg.get(key) {
                *value = revision::number(raw).map_err(|_| Error::invalid(format!("invalid value for {key}")))?;
            }
        }
        opts.cruft_pack = Some(cruft);
    }
    if opts.islands.unwrap_or(cfg.boolean("repack.usedeltaislands", false)?) && cfg.raw("pack.island").is_some() {
        if opts.selection != Selection::All || opts.shallow.is_some() || opts.filter.is_some() {
            return Err(Error::unsupported("delta island repack layout"));
        }
        islands::configure(ctx, &store, &mut opts.pack)?;
    }
    // A local pack cannot promise full closure through an alternate.
    if opts.bitmap && opts.local && !opts.rollup && store.dirs().nth(1).is_some() {
        let _ =
            writeln!(io::stderr().lock(), "warning: disabling bitmap writing, as some objects are not being packed");
        // Git resolves kept-object selection before disabling local bitmaps.
        opts.bitmap = false;
    }
    if opts.bitmap
        && !opts.rollup
        && !opts.midx
        && matches!(opts.selection, Selection::Incremental | Selection::Geometric(_))
    {
        return Err(Error::unsupported("bitmap layout"));
    }
    // Plain incremental repacks publish only through install_rows and
    // write_info, both of which apply the repository's shared mode.
    if storage.shared_repository != 0 && (opts.selection != Selection::Incremental || opts.delete || opts.midx) {
        return Err(Error::unsupported("shared repack layout"));
    }
    let partial = crate::fsck::has_promisor(ctx)?;
    let marked_geometry = partial
        && matches!(opts.selection, Selection::Geometric(_))
        && opts.delete
        && !opts.midx
        && !opts.rollup
        && !opts.pack_kept
        && matches!(opts.bases, BasePacks::None)
        && store.dirs().nth(1).is_none()
        && promisor::standalone(&ctx.repo.layout.objects_dir.join("pack"))?;
    if ctx.repo.layout.precious_objects && opts.delete || (partial && opts.filter_to.is_none() && !marked_geometry) {
        return Err(Error::unsupported("protected object store"));
    }
    // An overlapping repack can replace the inventory during verification.
    // Retry once, only while planning is read-only, with no stale handles.
    let mut plan = match plan(ctx, &store, &opts) {
        Err(err) if matches!(err.reason(), Reason::Io { source, .. } if matches!(source.kind(), io::ErrorKind::Interrupted | io::ErrorKind::NotFound)) =>
        {
            store = ctx.objects::<H>()?;
            plan(ctx, &store, &opts)?
        }
        result => result?,
    };
    if let Some(batch) = &mut plan.promisor {
        batch.partition(&store, &opts.pack, opts.pack_limit)?;
    }
    Ok(Prepared { store, options: opts, plan })
}

pub(super) fn plain(path: &Path) -> bool {
    unmarked(path) && Stamp::get(&path.with_extension("bitmap")).is_ok_and(|s| s.is_none())
}

fn unmarked(path: &Path) -> bool {
    ["keep", "promisor"].iter().all(|suffix| Stamp::get(&path.with_extension(suffix)).is_ok_and(|s| s.is_none()))
}

pub(super) struct Old<H: HashKind> {
    pub(super) pack: Pack<H>,
    /// What the plan does not reach and so ages by this pack's time. Unknown
    /// where nothing was walked: then a refreshed pack is not retired.
    unreached: Option<Vec<Id<H>>>,
    reverse: Option<Stamp>,
    ages: Option<Stamp>,
    bitmap: Option<Stamp>,
}
#[derive(Default)]
struct Plan<H: HashKind> {
    ids: Vec<Id<H>>,
    names: Option<HashMap<Id<H>, u32>>,
    parts: Vec<std::ops::Range<usize>>,
    filtered: Option<Vec<Id<H>>>,
    filtered_parts: Vec<std::ops::Range<usize>>,
    loose: HashMap<Id<H>, Option<u32>>,
    old: Vec<Old<H>>,
    cruft: Vec<cruft::Cruft<H>>,
    blobs: Option<fori_odb::RepackBlobs<H>>,
    expiry_pack: Option<fori_odb::ReadPack<H>>,
    duplicate_roots: Option<prune::CheckedRoots<H>>,
    midx: Option<Writer>,
    midx_ids: Option<(Vec<Id<H>>, bool)>,
    tip: Option<rollup::Tip<H>>,
    existing: Option<Existing>,
    bitmap: Option<bitmap::Bitmaps>,
    stale_bitmaps: Vec<(PathBuf, Stamp)>,
    server_before: Option<[Option<Stamp>; 2]>,
    promisor: Option<promisor::Batch<H>>,
}

fn omit_cruft<H: HashKind>(packs: &mut Vec<Pack<H>>) -> Result<()> {
    for i in (0..packs.len()).rev() {
        if Stamp::get(&packs[i].path.with_extension("mtimes"))?.is_some() {
            packs.swap_remove(i);
        }
    }
    Ok(())
}

pub(super) fn midx_members<H: HashKind>(packs: &[Pack<H>], additions: &[Id<H>]) -> Result<Vec<Id<H>>> {
    let mut ids = additions.to_vec();
    for pack in packs {
        for row in 0..pack.catalog.count() {
            ids.push(pack.catalog.id(row)?);
        }
    }
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}

// Geometric and incremental outputs do not themselves cover the whole MIDX.
fn partial_bitmap<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    writer: &mut Writer,
    ids: &mut Vec<Id<H>>,
    exclude_cruft: bool,
    retiring: &[Old<H>],
    mut stale: Option<&mut Vec<(PathBuf, Stamp)>>,
) -> Result<(Vec<Id<H>>, bool)> {
    // Caller-named packs may supply bitmap edges, never retirement authority.
    let mut packs = prune_packed::midx_catalogs::<H>(&ctx.repo.layout.objects_dir.join("pack"))?;
    if !retiring.is_empty() {
        let removed = retiring.iter().map(|old| old.pack.path.as_path()).collect::<HashSet<_>>();
        packs.retain(|p| !removed.contains(p.path.as_path()));
    }
    for pack in &mut packs {
        if Stamp::get(&pack.path.with_extension("promisor"))?.is_some() {
            return Err(Error::unsupported("partial MIDX bitmap sidecars"));
        }
        pack.verify_source()?;
        let path = pack.path.with_extension("bitmap");
        if let Some(stamp) = Stamp::get(&path)? {
            use std::io::Read;
            let Some(files) = stale.as_deref_mut() else {
                return Err(Error::unsupported("partial MIDX bitmap sidecars"));
            };
            let sum = pack.catalog.checksum();
            if !unmarked(&pack.path) || path.file_name() != Some(OsStr::new(&format!("pack-{sum}.bitmap"))) {
                return Err(Error::unsupported("protected pack bitmap"));
            }
            fori_odb::verify_bitmap_checksum::<H>(&path)?;
            let mut header = vec![0; 12 + H::LEN];
            fori_core::open_regular(&path)
                .and_then(|(mut f, _)| f.read_exact(&mut header))
                .map_err(|e| Error::io("read bitmap", &path, e))?;
            if !header.starts_with(b"BITM\0\x01") || header.get(12..) != Some(sum.as_bytes()) || !stamp.matches(&path) {
                return Err(Error::corrupt("mismatched pack bitmap"));
            }
            files.push((path, stamp));
        }
    }
    if exclude_cruft {
        omit_cruft(&mut packs)?;
        // Kept and surviving packs and even loose trees can point into cruft.
        let roots = midx_members(&packs, ids)?;
        let closure = prune::mark(store, roots.clone(), &mut HashSet::new())?;
        ids.extend(closure.into_iter().filter(|id| roots.binary_search(id).is_err()));
        ids.sort_unstable();
    }
    let members = midx_members(&packs, ids)?;
    writer.bitmap = bitmap::Bitmaps::for_plan(ctx, store, &members, &packs)?;
    if writer.bitmap.is_none() {
        return Err(Error::unsupported("incomplete MIDX bitmap closure"));
    }
    Ok((members, exclude_cruft))
}

fn plan<H: HashKind>(ctx: &Context<'_>, store: &ObjectStore<H>, opts: &Options) -> Result<Plan<H>> {
    let root = &ctx.repo.layout.objects_dir;
    let dir = root.join("pack");
    if Stamp::get(&ctx.repo.layout.common_dir.join("shallow"))? != opts.shallow {
        return Err(Error::unsupported("shallow repack"));
    }
    if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Err(Error::unsupported("non-directory pack store"));
    }
    let retire = opts.delete && opts.selection != Selection::Incremental;
    // Waiting for the final prune would already have retired packs and left loose copies.
    if retire
        && (opts.selection == Selection::All
            || opts.selection == Selection::Keep
                && std::env::var_os("GIT_REF_PARANOIA").as_deref() != Some(OsStr::new("0")))
    {
        crate::refs::verify_stores::<H>(ctx, false)?;
    }
    // Collect hook roots before the pack inventory: the hook can write objects.
    let recent =
        if opts.selection == Selection::All && opts.recent_hook { prune::recent(ctx, store)? } else { Vec::new() };
    let replace_bitmap = opts.bitmap || retire;
    let mut midx = opts.midx.then(|| Writer::prepare(ctx, root, replace_bitmap)).transpose()?;
    if replace_bitmap && let Some(writer) = &mut midx {
        writer.capture_bitmap(store, root, None)?;
    }
    let existing = if retire && !opts.midx && !opts.rollup { Existing::inspect(store, root)? } else { None };
    if opts.server {
        // Check support now, but never publish this pre-repack snapshot.
        visit_server_refs(ctx, store, |_, _, _| ())?;
    }
    if let Selection::Geometric(factor) = opts.selection {
        if opts.rollup && !opts.local && store.dirs().nth(1).is_some() {
            return Err(Error::unsupported("geometric repack with borrowed packs"));
        }
        let mut tip = opts.rollup.then(|| rollup::Tip::capture(ctx, store)).transpose()?;
        let bases = tip.as_ref().map(rollup::Tip::bases);
        let exclude_cruft = opts.bitmap
            && opts.midx
            && !ctx.repo.config.boolean("repack.midxmustcontaincruft", true)?
            && Stamp::get(&dir.join("multi-pack-index"))?.is_none();
        let dirs = store.dirs().take(if opts.local { 1 } else { usize::MAX });
        let (mut ids, old, promisor) =
            geometry::<H>(dirs, factor, opts, bases, exclude_cruft, crate::fsck::has_promisor(ctx)?)?;
        if let Some(tip) = &mut tip {
            tip.plan(ctx, store, &old, &ids, opts.bitmap)?;
        }
        // An intact progression can index cruft in place. Explicit bases may
        // still need a new pack for dependencies excluded by --keep-pack.
        let exclude_cruft = exclude_cruft && (!ids.is_empty() || matches!(opts.bases, BasePacks::Named(_)));
        if ids.is_empty()
            && old.is_empty()
            && opts.bitmap
            && let Some(writer) = &mut midx
            && writer.capture_bitmap(store, root, Some(&prune_packed::midx_catalogs::<H>(&dir)?))?
        {
            midx = None;
        }
        let midx_ids = if opts.bitmap
            && let Some(writer) = &mut midx
        {
            Some(partial_bitmap(ctx, store, writer, &mut ids, exclude_cruft, &[], None)?)
        } else {
            None
        };
        return Ok(Plan { ids, old, promisor, midx, midx_ids, tip, existing, ..Plan::default() });
    }
    let mut old = Vec::new();
    let mut skip = HashSet::new();
    // Duplicating .keep members never overrides --keep-pack or --local.
    // Keep the complete skip set for retirement and filtered complements.
    let mut excluded = HashSet::new();
    let mut ages = cruft::Ages::<H>::default();
    let mut packs = if retire && opts.selection == Selection::All {
        prune_packed::repack_catalogs::<H>(&dir)?
    } else if opts.selection == Selection::Incremental {
        // Caller-named packs also exclude objects and may carry cruft ages.
        prune_packed::midx_catalogs::<H>(&dir)?
    } else {
        catalogs::<H>(&dir)?
    };
    let bases = opts.bases.select(&packs)?;
    let mut seen = HashSet::new();
    let mut expiry_pack = None;
    let mut duplicate_roots = None;
    let mut names = (!opts.pack.preserve_order
        && !opts.pack.reuse_deltas
        && opts.pack.window != 0
        && opts.pack.depth != 0
        && opts.shallow.is_none()
        && ctx.repo.layout.partial_clone.is_none())
    .then(HashMap::new);
    // Reserve the largest retiring source early for the pack producer.
    let single = packs.len() == 1;
    let aged = packs.iter().any(|p| p.path.with_extension("mtimes").exists());
    let candidate = if retire {
        packs.iter_mut().filter(|p| !bases.contains(&p.path) && unmarked(&p.path)).max_by_key(|p| p.catalog.count())
    } else {
        None
    };
    let incremental_walk = opts.shallow.is_none()
        && opts.selection == Selection::Incremental
        && !opts.bitmap
        && !opts.midx
        && opts.filter.is_none()
        && !aged;
    let mut ids = if let Some(stamp) = opts.shallow {
        prune::mark_shallow(store, ctx, &mut seen, stamp, &recent, &mut duplicate_roots)?
    } else if incremental_walk {
        prune::mark_unpacked(store, ctx, opts.expire_logs, &mut seen)?
    } else if let Some(pack) = candidate {
        if single && opts.selection == Selection::All && !opts.bitmap && opts.filter.is_none() {
            pack.prepare_source()?;
        } else {
            pack.verify_source()?;
        }
        let ids = prune::mark_for_pack(
            store,
            ctx,
            opts.expire_logs,
            &mut seen,
            retire,
            &recent,
            Some(prune::RepackCheck {
                roots: Some(&mut duplicate_roots),
                pack: (opts.full_gc && opts.expiry != 0 && single).then_some(&mut expiry_pack),
                names: names.as_mut(),
            }),
        )?;
        if !pack.planned_unchanged() {
            let stale = io::Error::new(io::ErrorKind::Interrupted, "source pack changed during walk");
            return Err(Error::io("mark for repack", &pack.path, stale));
        }
        ids
    } else {
        let proof = names.as_mut().map(|names| prune::RepackCheck { roots: None, pack: None, names: Some(names) });
        prune::mark_for_pack(store, ctx, opts.expire_logs, &mut seen, retire, &recent, proof)?
    };
    let replace_pack_bitmaps = opts.selection == Selection::Incremental && opts.bitmap && opts.midx && !opts.delete;
    for mut pack in packs {
        let times = Stamp::get(&pack.path.with_extension("mtimes"))?;
        let bitmap = Stamp::get(&pack.path.with_extension("bitmap"))?;
        if Stamp::get(&pack.path.with_extension("promisor"))?.is_some()
            || (bitmap.is_some() && !retire && opts.bitmap && !replace_pack_bitmaps)
        {
            return Err(Error::unsupported("special pack sidecars"));
        }
        if opts.selection == Selection::Cruft
            && opts.combine_below != 0
            && pack.size() >= opts.combine_below
            && let Some(stamp) = times
            && !bases.contains(&pack.path)
            && unmarked(&pack.path)
        {
            cruft::Ages::check(&pack, stamp)?;
            pack.verify_source()?;
            // Exclude these objects only from the cruft output. A resurrected
            // object still belongs in the new ordinary pack.
            for row in 0..pack.catalog.count() {
                let id = pack.catalog.id(row)?;
                if !seen.contains(&id) {
                    skip.insert(id);
                }
            }
            continue;
        }
        if opts.selection == Selection::Incremental
            && let Some(stamp) = times
        {
            // The incremental writer leaves an existing cruft pack intact.
            // Don't discard a newer loose age on the strength of that pack.
            if opts.delete && !opts.incremental_gc && !(opts.bitmap && opts.midx) {
                let mut prior = cruft::Ages::default();
                prior.packed(&pack, Some(stamp), &HashSet::new())?;
                // A resurrected object is already marked. Duplicate cleanup
                // still cannot unlink its loose name on cruft coverage alone.
                count_objects::loose_files::<H>(root, |path, id| {
                    if let Some(age) = id.filter(|id| !seen.contains(id)).and_then(|id| prior.age(&id))
                        && let Some(copy) = Stamp::get(path)?
                        && copy.seconds() > i64::from(age)
                    {
                        return Err(Error::unsupported("loose copy of cruft object"));
                    }
                    Ok(())
                })?;
            } else {
                cruft::Ages::check(&pack, stamp)?;
            }
            pack.verify_source()?;
        }
        if opts.selection == Selection::Incremental || bases.contains(&pack.path) || !unmarked(&pack.path) {
            // A marker or --keep-pack protects the pair, but cannot make a
            // temporary basename a durable source of replacement coverage.
            if fori_odb::temporary_pack(&pack.path) {
                continue;
            }
            if opts.pack_kept && bases.contains(&pack.path) {
                pack.mark(&mut excluded)?;
            } else {
                // In an ordinary incremental run only walked IDs can be
                // selected. The omit set proves no retirement or coverage.
                pack.mark_within(&mut skip, incremental_walk.then_some(&seen))?;
            }
        } else {
            if opts.selection == Selection::Cruft || times.is_some() || retire && opts.selection == Selection::Loosen {
                // Preserve ages when loosening, even without an expiry cutoff.
                ages.packed(&pack, times, &seen)?;
            }
            if retire {
                let reverse = Stamp::get(&pack.path.with_extension("rev"))?;
                if !pack.prepared() {
                    pack.verify_source()?;
                }
                // A cruft pack records its ages itself and writers do not refresh it.
                let mut unreached = Vec::new();
                for row in 0..pack.catalog.count() {
                    let id = pack.catalog.id(row)?;
                    if times.is_none() && !seen.contains(&id) {
                        unreached.push(id);
                    }
                }
                old.push(Old { pack, unreached: Some(unreached), reverse, ages: times, bitmap });
            }
        }
    }
    if opts.selection == Selection::Cruft {
        let loose_only = opts.expiry != 0 && ages.ids().next().is_none() && store.dirs().nth(1).is_none();
        ages.loose(root, &seen, &skip)?;
        if loose_only {
            ages.remember_loose(store, opts.expiry)?;
        }
    }
    // Traversal must continue through borrowed commits even for --local:
    // some of their dependencies may only exist here.
    let omit = if opts.pack_kept { &mut excluded } else { &mut skip };
    for alternate in store.dirs().skip(1) {
        if opts.local {
            count_objects::loose_files::<H>(alternate, |_, id| {
                if let Some(id) = id
                    && (seen.contains(&id) || opts.selection == Selection::Cruft && ages.age(&id).is_some())
                {
                    omit.insert(id);
                }
                Ok(())
            })?;
        }
        if opts.local || opts.selection == Selection::Incremental {
            for pack in catalogs::<H>(&alternate.join("pack"))? {
                for id in ids.iter().chain(ages.ids().filter(|_| opts.selection == Selection::Cruft)) {
                    if pack.catalog.find(id)?.is_some() {
                        omit.insert(*id);
                    }
                }
            }
        }
    }
    if opts.selection == Selection::Keep {
        for prior in &old {
            for pos in 0..prior.pack.catalog.count() {
                let id = prior.pack.catalog.id(pos)?;
                if seen.insert(id) {
                    ids.push(id);
                }
            }
        }
        count_objects::loose_files::<H>(root, |_, id| {
            if let Some(id) = id
                && seen.insert(id)
            {
                ids.push(id);
            }
            Ok(())
        })?;
    }
    let marked_count = ids.len();
    if !omit.is_empty() {
        ids.retain(|id| !omit.contains(id));
    }
    // The duplicate proof applies only to the exact ordinary closure,
    // not packs augmented by keep-unreachable, filtering, or a MIDX bitmap.
    if ids.len() != marked_count
        || opts.selection == Selection::Keep
        || opts.filter.is_some()
        || opts.midx
        || store.dirs().nth(1).is_some()
    {
        duplicate_roots = None;
    }
    // A kept pack outside the walk does not make its bitmap incomplete.
    let write_bitmap = opts.bitmap && (opts.midx || ids.len() == marked_count);
    if skip.is_empty() {
        skip = excluded;
    } else {
        skip.extend(excluded);
    }
    if retire && !skip.is_empty() {
        prune::check_kept(ctx, store, &skip, &mut seen, opts.shallow)?;
    }
    if u32::try_from(ids.len()).is_err() {
        return Err(Error::unsupported("too many objects for one pack"));
    }
    let cruft = if opts.selection == Selection::Cruft {
        let recent = if opts.recent_hook { prune::recent(ctx, store)? } else { Vec::new() };
        Some(ages.collect(store, &mut seen, &skip, opts.expiry, recent)?)
    } else {
        None
    };
    let filtered = if let Some(spec) = &opts.filter {
        if store.dirs().nth(1).is_some() || old.iter().any(|p| p.ages.is_some()) {
            return Err(Error::unsupported("filtered repack with alternates or cruft"));
        }
        let rest = filtered::partition(ctx, store, spec, &mut ids, &old, &skip, opts.pack_kept)?;
        seen.extend(rest.iter().copied());
        Some(rest)
    } else {
        None
    };
    let mut loose = HashMap::new();
    for prior in &mut old {
        let mut loosening = false;
        for i in 0..prior.pack.catalog.count() {
            let id = prior.pack.catalog.id(i)?;
            if skip.contains(&id) || (!seen.contains(&id) && (cruft.is_none() || opts.expiry != 0)) {
                // Even expired objects get a durable replacement first.
                // Only a fresh mark after retirement may remove that copy.
                loose.insert(id, ages.age(&id));
                loosening = true;
            }
        }
        // A loose replacement has no producer receipt. Preserve the full
        // source proof as well as verification of the published loose file.
        if loosening {
            prior.pack.verify()?;
        } else if prior.pack.prepared() && (ids.is_empty() || prior.ages.is_some()) {
            prior.pack.verify_source()?;
        }
    }
    let partial = opts.bitmap && opts.midx && (!retire || !skip.is_empty() || cruft.is_some());
    // The bitmap builder has its own OID lookup and edge storage. Release
    // the marking sets before allocating either of them.
    drop(seen);
    drop(skip);
    if opts.pack.preserve_order {
        // Only change placement. The retention walk also includes index and operation roots.
        let _phase = fori_core::trace::region("pack-objects", "path-walk");
        let mut roots = Vec::new();
        crate::fsck::reference_roots(ctx, &crate::fsck::worktrees(&ctx.repo.layout)?, true, |id, _| roots.push(id))?;
        let mut hints = crate::pack_objects::Hints::by_path();
        let mut history = fori_history::History::new(store, Default::default());
        crate::pack_objects::closure_with_hints(store, &mut history, &roots, &mut HashSet::new(), Some(&mut hints))?;
        ids.sort_by_cached_key(|id| hints.names.get(id).copied().unwrap_or_default());
    }
    let mut bitmap =
        (write_bitmap && !partial).then(|| bitmap::Bitmaps::prepare(ctx, store, &ids, &old)).transpose()?;
    let mut midx_ids = None;
    let mut stale_bitmaps = Vec::new();
    if let Some(writer) = &mut midx {
        if partial {
            if store.dirs().nth(1).is_some() {
                return Err(Error::unsupported("partial MIDX bitmap exclusions"));
            }
            // The MIDX covers both groups, but the ordinary installer must
            // never receive the age-bearing rows as part of its selection.
            let mut combined;
            let members = if let Some(cruft) = &cruft {
                combined = [ids.as_slice(), cruft.ids.as_slice()].concat();
                &mut combined
            } else {
                &mut ids
            };
            midx_ids = Some(partial_bitmap(
                ctx,
                store,
                writer,
                members,
                false,
                &old,
                replace_pack_bitmaps.then_some(&mut stale_bitmaps),
            )?);
        } else {
            writer.bitmap = bitmap.take();
        }
    }
    let mut pending = Vec::new();
    if let Some(cruft) = cruft.filter(|c| !c.ids.is_empty()) {
        if opts.pack_limit == 0 {
            // Standalone --max-cruft-size retains its streaming splitter.
            pending.push(cruft);
        } else {
            let sources = old.iter().map(|old| &old.pack.catalog).collect::<Vec<_>>();
            let tuning = opts.cruft_pack.as_ref().unwrap_or(&opts.pack);
            let parts =
                store.indexed_parts(&cruft.ids, tuning, (&sources, ages.blobs.as_ref(), None), opts.cruft_limit)?;
            let mut start = 0;
            for ids in parts {
                let mut part = cruft.part(start, ids.len())?;
                part.ids.extend_from_slice(ids);
                pending.push(part);
                start += ids.len();
            }
            pending.reverse();
        }
    }
    Ok(Plan {
        ids,
        names: names.filter(|hints| !hints.is_empty()),
        parts: Vec::new(),
        filtered_parts: Vec::new(),
        loose,
        old,
        cruft: pending,
        blobs: ages.blobs,
        filtered,
        midx,
        midx_ids,
        existing,
        bitmap,
        stale_bitmaps,
        expiry_pack,
        duplicate_roots,
        server_before: None,
        promisor: None,
        tip: None,
    })
}

// Keep the longest geometric suffix. A rolled-up prefix can itself be too
// heavy for the first survivor; absorb more packs until it fits.
fn split(weights: &[usize], factor: usize) -> Result<usize> {
    let overflow = || Error::invalid("geometric pack weight overflow");
    let mut cut = 0;
    for (i, pair) in weights.array_windows::<2>().enumerate().rev() {
        let &[smaller, larger] = pair;
        if smaller.checked_mul(factor).ok_or_else(overflow)? > larger {
            cut = i + 2;
            break;
        }
    }
    let mut sum = 0usize;
    for (i, &weight) in weights.iter().enumerate() {
        if i >= cut && weight >= sum.checked_mul(factor).ok_or_else(overflow)? {
            break;
        }
        sum = sum.checked_add(weight).ok_or_else(overflow)?;
        cut = cut.max(i + 1);
    }
    Ok(cut)
}

type Rollup<H> = (Vec<Id<H>>, Vec<Old<H>>, Option<promisor::Batch<H>>);
fn geometry<'a, H: HashKind>(
    mut dirs: impl Iterator<Item = &'a Path>,
    factor: usize,
    opts: &Options,
    bases: Option<&HashSet<OsString>>,
    exclude_cruft: bool,
    promises: bool,
) -> Result<Rollup<H>> {
    let mut packs = Vec::new();
    let mut promised = Vec::new();
    let mut retained = HashSet::new();
    let root = dirs.next().ok_or_else(|| Error::invalid("missing object directory"))?;
    let mut inventory = catalogs::<H>(&root.join("pack"))?;
    let kept = opts.bases.select(&inventory)?;
    let local = inventory.len();
    for dir in dirs {
        inventory.extend(catalogs::<H>(&dir.join("pack"))?);
    }
    for (slot, mut pack) in inventory.into_iter().enumerate() {
        let borrowed = retirement::borrowed(slot, local);
        if borrowed {
            pack.verify()?;
        }
        if Stamp::get(&pack.path.with_extension("promisor"))?.is_some() {
            if !promises || borrowed {
                return Err(Error::unsupported("geometric promisor repack"));
            }
            // Only ordinary retained packs exclude loose copies from the ordinary rollup.
            promised.push(pack);
            continue;
        }
        if let Some(stamp) = Stamp::get(&pack.path.with_extension("mtimes"))? {
            cruft::Ages::check(&pack, stamp)?;
            // Only the closure-aware bitmap path can omit retained loose duplicates.
            if exclude_cruft {
                pack.mark(&mut retained)?;
            }
            continue;
        }
        let marked = Stamp::get(&pack.path.with_extension("keep"))?.is_some();
        if (!borrowed && bases.is_some_and(|names| names.contains(pack_name(&pack.path))))
            || kept.contains(&pack.path)
            || (marked && !opts.pack_kept)
            || Stamp::get(&pack.path.with_extension("bitmap"))?.is_some()
        {
            pack.mark(&mut retained)?;
        } else {
            // Borrowed and kept inputs contribute weight, never retirement authority.
            packs.push((pack, retirement::protected(marked, borrowed)));
        }
    }
    packs.sort_by_key(|(pack, _)| pack.catalog.count());
    let weights = packs.iter().map(|(p, _)| p.catalog.count()).collect::<Vec<_>>();
    let cut = split(&weights, factor)?;
    let mut selected = HashSet::new();
    let mut old = Vec::new();
    for (i, (mut pack, protected)) in packs.into_iter().enumerate() {
        let (copy, remove) = retirement::geometric(i, cut, opts.delete, protected);
        pack.mark(if copy { &mut selected } else { &mut retained })?;
        if remove {
            pack.verify_source()?;
            old.push(Old::for_expiry(pack)?);
        }
    }
    // An overlap still goes into the new pack. Otherwise the safety of
    // retiring the prefix would depend on a separate, unpinned pack.
    count_objects::loose_files::<H>(root, |_, id| {
        if let Some(id) = id
            && !retained.contains(&id)
        {
            selected.insert(id);
        }
        Ok(())
    })?;
    if u32::try_from(selected.len()).is_err() {
        return Err(Error::unsupported("too many objects for one pack"));
    }
    let mut ids = selected.into_iter().collect::<Vec<_>>();
    ids.sort_unstable();
    Ok((ids, old, promisor::Batch::plan(promised, Some(factor))?))
}

pub(super) fn install<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    ids: &[Id<H>],
    pack: &PackOptions,
) -> Result<ReceivedPack<H>> {
    store.install_repack(ids, pack, &receive_options(ctx)?)
}

const PIN: &str = "fori repack in progress";

// A dead local PID is diagnostic only: a shared store can have remote writers.
pub(super) fn warn_pins(root: &Path) {
    use rustix::fs::{Mode, OFlags, open};
    use rustix::process::{Pid, test_kill_process};
    use std::io::Read;
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let Ok(entries) = fs::read_dir(root.join("pack")) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "keep") || !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let mut message = String::new();
        let Ok(fd) = open(&path, flags, Mode::empty()) else { continue };
        let file = fs::File::from(fd);
        if !file.metadata().is_ok_and(|m| m.is_file() && m.len() < 80)
            || file.take(80).read_to_string(&mut message).is_err()
        {
            continue;
        }
        let Some(raw) = message.trim_end().strip_prefix(PIN).and_then(|s| s.strip_prefix(" pid ")) else { continue };
        if let Ok(n) = raw.parse::<i32>()
            && n > 0
            && let Some(pid) = Pid::from_raw(n)
            && test_kill_process(pid) == Err(rustix::io::Errno::SRCH)
        {
            let _ = writeln!(
                io::stderr().lock(),
                "warning: retained fori repack pin '{}' (pid {n} not running locally)",
                path.display()
            );
        }
    }
}

fn receive_options(ctx: &Context<'_>) -> Result<ReceiveOptions> {
    let storage = ctx.storage()?;
    Ok(ReceiveOptions {
        keep: Some(format!("{PIN} pid {}", std::process::id()).into_bytes()),
        fsync_method: storage.fsync_method,
        fsync_pack: storage.fsync_pack,
        fsync_index: storage.fsync_pack_metadata,
        fsync_adopted: true,
        no_reverse_index: !storage.write_reverse_index,
        ..Default::default()
    })
}

pub(super) fn archive<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    dir: &Path,
    victims: &[(Id<H>, Stamp, fori_core::ObjectKind)],
) -> Result<(ReceivedPack<H>, Pack<H>, Stamp)> {
    let mut ages = cruft::Ages::default();
    for &(id, stamp, _) in victims {
        ages.record(id, u32::try_from(stamp.seconds()).map_err(|_| Error::invalid("mtime outside cruft format"))?);
    }
    let mut cruft = ages.collect(store, &mut HashSet::new(), &HashSet::new(), 0, Vec::new())?;
    let receipt =
        install_loose_batch(ctx, store, &cruft.ids, &Options::defaults(ctx)?.pack, Some(&dir.join("pack")), None)?
            .ok_or_else(|| Error::invalid("unexpected archive pack limit"))?;
    let path = dir.join(format!("pack-{}.pack", receipt.checksum));
    let mut pack = catalogs::<H>(dir)?
        .into_iter()
        .find(|p| p.path == path)
        .ok_or_else(|| Error::invalid("missing archive pack"))?;
    pack.verify()?;
    for id in &cruft.ids {
        if pack.catalog.find(id)?.is_none() {
            return Err(Error::corrupt("archive missing object"));
        }
    }
    let storage = ctx.storage()?;
    let sync = storage.fsync_pack_metadata.then_some(storage.fsync_method);
    let stamp = cruft.publish(&path.with_extension("mtimes"), receipt.checksum, sync)?;
    #[cfg(test)]
    tests::pause(tests::Phase::Archived, ctx.repo.layout.worktree.as_deref());
    Ok((receipt, pack, stamp))
}

fn install_loose_batch<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    ids: &[Id<H>],
    pack: &PackOptions,
    archive: Option<&Path>,
    filter_limit: Option<u64>,
) -> Result<Option<ReceivedPack<H>>> {
    let mut options = receive_options(ctx)?;
    let dir = ctx.repo.layout.objects_dir.join("pack");
    let mut file = TempFile::new(&dir, FileMode::ReadOnly)?;
    let checksum = {
        let mut out = fori_odb::DraftWriter::new(&mut file);
        let sum = store.write_pack(ids, &[], pack, &mut out)?;
        out.flush().map_err(|e| Error::io("flush pack", &dir, e))?;
        sum
    };
    // A stopped loose-object task can leave its content-addressed pack without an index.
    // Archives remain exclusive; filtered outputs already permit byte-identical adoption.
    options.adopt_identical = archive.is_none() || filter_limit.is_some();
    if let Some(limit) = filter_limit
        && limit != 0
        && ids.len() > 1
        && file.file_mut().stream_position().map_err(|e| Error::io("measure pack", &dir, e))? > limit
    {
        fori_odb::discard_pack_draft(file)?;
        return Ok(None);
    }
    options.pack_path = Some(match archive {
        Some(prefix) => filtered::output(prefix, checksum),
        None => dir.join(format!("loose-{checksum}.pack")),
    });
    let result = store.receive_spooled_pack(file, &options)?;
    if result.checksum != checksum || result.count as usize != ids.len() {
        return Err(Error::corrupt("unexpected replacement pack"));
    }
    Ok(Some(result))
}

// Never infer disposable objects from incomplete histories. Only a verified
// physical union can replace marked packs without traversing their links.
pub(super) fn retain_loose<H: HashKind>(ctx: &Context<'_>) -> Result<Prepared<H>> {
    if ctx.storage()?.shared_repository != 0 || ctx.repo.config.get("pack.packsizelimit").is_some() {
        return Err(Error::unsupported("loose-object layout"));
    }
    let dir = ctx.repo.layout.objects_dir.join("pack");
    let packs = catalogs::<H>(&dir)?;
    let (_, ids) = loose_batch(ctx, 50000, &packs)?;
    let store = ctx.objects::<H>()?;
    let mut plan = Plan { ids, ..Plan::default() };
    let mut options = Options { quiet: true, ..Options::defaults(ctx)? };
    let partial = crate::fsck::has_promisor(ctx)?;
    if partial && promisor::standalone(&dir)? {
        plan.promisor = promisor::Batch::plan(packs, None)?;
    }
    // A sequencer prevents retirement, not advertisement. Never hydrate incomplete histories here.
    options.server = options.server && !partial && Stamp::get(&ctx.repo.layout.common_dir.join("shallow"))?.is_none();
    if options.server {
        visit_server_refs(ctx, &store, |_, _, _| ())?;
        plan.server_before = Some([
            Stamp::get(&ctx.repo.layout.common_dir.join("info/refs"))?,
            Stamp::get(&ctx.repo.layout.objects_dir.join("info/packs"))?,
        ]);
    }
    Ok(Prepared { store, options, plan })
}

// Loose-object maintenance first prunes existing duplicates, then writes a
// bounded pack but leaves those new duplicates for the next run.
pub(super) fn loose_objects<H: HashKind>(
    ctx: &mut Context<'_>,
    task: crate::maintenance::Invocation,
) -> Result<ExitStatus> {
    let cfg = &ctx.repo.config;
    let start = std::time::Instant::now();
    let threshold = if task.auto { crate::gc::number(ctx, "maintenance.loose-objects.auto", 100)? } else { -1 };
    if threshold == 0 {
        return Ok(ExitStatus::Success);
    }
    let batch = crate::gc::number(ctx, "maintenance.loose-objects.batchsize", 50000).map(|n| match n {
        0 => i32::MAX as usize,
        n => usize::try_from(n).unwrap_or(1),
    });
    if ctx.storage()?.shared_repository != 0
        || ctx.repo.layout.precious_objects
        || crate::fsck::has_promisor(ctx)?
        || cfg.get("pack.packsizelimit").is_some()
    {
        return Err(Error::unsupported("loose-object layout"));
    }
    let store = ctx.objects::<H>()?;
    // Invalid batch settings still allow a count-only scan: idle tasks never use the batch.
    let size = batch.as_ref().copied().unwrap_or(0);
    let (count, ids) = loose_batch::<H>(ctx, size, &catalogs(&ctx.repo.layout.objects_dir.join("pack"))?)?;
    if count < i64::from(threshold) {
        return Ok(ExitStatus::Success);
    }
    batch?;
    let opts = Options::defaults(ctx)?;
    let Some(_lock) = task.acquire(ctx)? else { return Ok(ExitStatus::Success) };
    if task.child {
        crate::maintenance::background::release(None)?;
    }
    let _task = fori_core::trace::region("maintenance", "loose-objects");
    crate::maintenance::background::prune_packed(ctx)?;
    if !ids.is_empty() {
        if !task.quiet && crate::maintenance::show_progress(start) {
            let _ = writeln!(io::stderr().lock(), "Enumerating objects: {}, done.", ids.len());
        }
        install_loose_batch(ctx, &store, &ids, &opts.pack, None, None)?;
    }
    Ok(ExitStatus::Success)
}

fn loose_batch<H: HashKind>(ctx: &Context<'_>, batch: usize, packs: &[Pack<H>]) -> Result<(i64, Vec<Id<H>>)> {
    let root = &ctx.repo.layout.objects_dir;
    let mut count = 0i64;
    let mut ids = Vec::new();
    count_objects::loose_files::<H>(root, |_, id| {
        let Some(id) = id else { return Ok(()) };
        count = count.saturating_add(1);
        if ids.len() < batch {
            for pack in packs {
                if pack.catalog.find(&id)?.is_some() {
                    return Ok(());
                }
            }
            ids.push(id);
        }
        Ok(())
    })?;
    Ok((count, ids))
}

fn apply<H: HashKind>(
    ctx: &mut Context<'_>,
    store: &ObjectStore<H>,
    opts: Options,
    mut plan: Plan<H>,
    mut horizon: Option<&mut prune::Horizon<H>>,
) -> Result<ExitStatus> {
    let dir = ctx.repo.layout.objects_dir.join("pack");
    if let Some(stamp) = opts.shallow
        && !stamp.matches(&ctx.repo.layout.common_dir.join("shallow"))
    {
        return Err(Error::invalid("shallow boundary changed"));
    }
    let sources = plan.old.iter().map(|old| &old.pack.catalog).collect::<Vec<_>>();
    let options = receive_options(ctx)?;
    let limit = opts.pack_limit;
    let tuning = opts.cruft_pack.as_ref().unwrap_or(&opts.pack);
    let mut pending = plan.cruft;
    // The complement is computed against the entire primary selection, not
    // against each split part. Check its pin budget before the first link.
    let mut filtered_parts = match (&plan.filtered, &opts.filter_to) {
        (Some(ids), _) if !plan.filtered_parts.is_empty() => Some(planned_parts(ids, plan.filtered_parts)?),
        (Some(ids), None) => Some(store.filtered_parts(ids, &opts.pack, Some(&sources), limit)?),
        _ => None,
    };
    let primary = (sources.as_slice(), None, plan.names.as_ref());
    let install = |ids: &[Id<H>]| store.install_repack_bounded(ids, &opts.pack, &options, primary, limit, |_| Ok(None));
    let mut installed = Vec::new();
    if plan.ids.is_empty() {
        nothing_new(ctx, opts.quiet)?;
    } else if plan.parts.is_empty()
        && let Some(receipt) = install(&plan.ids)?
    {
        installed.push((receipt, plan.ids.as_slice()));
    } else {
        let parts = if plan.parts.is_empty() {
            store.split_repack(&plan.ids, &opts.pack, primary, limit)?
        } else {
            planned_parts(&plan.ids, plan.parts)?
        };
        if filtered_parts.is_none()
            && let (Some(ids), Some(_)) = (&plan.filtered, &opts.filter_to)
        {
            filtered_parts = Some(store.filtered_parts(ids, &opts.pack, None, limit)?);
        }
        // Only a MIDX bitmap can cover more than one new pack.
        if parts.len() > 1 && plan.bitmap.take().is_some() {
            let _ = writeln!(
                io::stderr().lock(),
                "warning: disabling bitmap writing, packs are split due to pack.packSizeLimit"
            );
        }
        for ids in parts {
            let receipt = install(ids)?.ok_or_else(|| Error::invalid("repack part exceeded planned size"))?;
            installed.push((receipt, ids));
        }
    }
    if plan.old.iter().any(|old| old.pack.prepared() && !old.pack.source_unchanged()) {
        return Err(Error::invalid("incomplete or changed repack source"));
    }
    #[cfg(test)]
    tests::pause(tests::Phase::Published, ctx.repo.layout.worktree.as_deref());
    if let (Some(bitmap), [(result, _)]) = (&plan.bitmap, installed.as_slice()) {
        let output = dir.join(format!("pack-{}.pack", result.checksum));
        let pack = catalogs::<H>(&dir)?
            .into_iter()
            .find(|p| p.path == output)
            .ok_or_else(|| Error::invalid("missing bitmap pack"))?;
        if !pack.unchanged() {
            return Err(Error::invalid("bitmap pack changed"));
        }
        let prior = plan.old.iter().find(|old| old.pack.path == pack.path);
        if prior.is_some_and(|old| !old.pack.source_unchanged() || !unmarked(&old.pack.path)) {
            return Err(Error::invalid("bitmap source changed"));
        }
        let storage = ctx.storage()?;
        let sync = storage.fsync_pack_metadata.then_some(storage.fsync_method);
        bitmap.publish(&dir, &pack.catalog, sync, prior.and_then(|old| old.bitmap))?;
    }
    let mut copies = Vec::new();
    // The selected first output is the exclusion set, including when it reuses an old pack.
    let mut external = Vec::new();
    if let (Some(ids), Some(prefix)) = (&plan.filtered, &opts.filter_to) {
        // A fitting primary retains the existing streaming external splitter.
        let planned = filtered_parts.is_some();
        let mut pending = filtered_parts.unwrap_or_else(|| vec![ids.as_slice()]);
        pending.reverse();
        while let Some(batch) = pending.pop() {
            if let Some(receipt) = install_loose_batch(ctx, store, batch, &opts.pack, Some(prefix), Some(limit))? {
                filtered::check_output(prefix, receipt.checksum, batch, &mut copies)?;
                external.push(receipt);
            } else if planned {
                return Err(Error::invalid("filtered pack exceeded planned size"));
            } else {
                let (left, right) = batch.split_at(batch.len() / 2);
                pending.extend([right, left]);
            }
        }
    } else if let Some(parts) = filtered_parts {
        for ids in parts {
            let receipt = install(ids)?.ok_or_else(|| Error::invalid("filtered pack exceeded planned size"))?;
            installed.push((receipt, ids));
        }
    }
    let mut cruft_packs = Vec::new();
    let mut age_sources = HashMap::new();
    if !pending.is_empty() {
        for old in &plan.old {
            if let Some(stamp) = old.ages {
                age_sources.insert(old.pack.catalog.checksum(), (&old.pack, stamp));
            }
        }
    }
    while let Some(mut cruft) = pending.pop() {
        let install = |pack| {
            store.install_repack_bounded(
                &cruft.ids,
                pack,
                &options,
                (&sources, plan.blobs.as_ref(), None),
                opts.cruft_limit,
                |sum| {
                    // An existing cruft source retains its own ages until the
                    // collision check below selects the replacement encoding.
                    if let Some(&(old, stamp)) = age_sources.get(&sum) {
                        if !old.source_unchanged() || !stamp.matches(&old.path.with_extension("mtimes")) {
                            return Err(Error::invalid("cruft source changed during repack"));
                        }
                        return Ok(None);
                    }
                    Ok(Some(cruft.rows()))
                },
            )
        };
        let Some(mut result) = install(tuning)? else {
            if limit != 0 {
                return Err(Error::invalid("cruft pack exceeded planned size"));
            }
            cruft.ids.sort_unstable();
            pending.push(cruft.split()?);
            pending.push(cruft);
            continue;
        };
        // Even a singleton needs a distinct name when its ages change. Never
        // replace a peer's table; only retry a collision with a pinned source.
        if let Some(&(old, stamp)) = age_sources.get(&result.checksum)
            && cruft.changed(&old.path.with_extension("mtimes"), stamp)?
        {
            let pack = PackOptions { version_three: true, ..tuning.clone() };
            result = install(&pack)?.ok_or_else(|| Error::invalid("alternate cruft pack exceeded limit"))?;
        }
        let path = dir.join(format!("pack-{}.mtimes", result.checksum));
        let mut stamp = cruft.existing(&path, result.checksum)?.ok_or_else(|| Error::invalid("missing cruft ages"))?;
        if opts.expiry != 0
            && let Some(&(old, original)) = age_sources.get(&result.checksum)
        {
            if stamp != original || !old.source_unchanged() || !unmarked(&old.path) {
                return Err(Error::invalid("cruft source changed during pruning"));
            }
            stamp = cruft.refresh(&path, stamp, options.fsync_index.then_some(options.fsync_method))?;
        }
        copies.push((path, stamp));
        cruft_packs.push((result, cruft.ids));
    }
    let mut data = Vec::new();
    let mut reader = store.reader();
    drop(plan.blobs);
    #[allow(clippy::iter_over_hash_type)] // Independent loose copies; no output order.
    for (id, age) in plan.loose {
        let kind = reader.read(&id, &mut data)?;
        let mut path = PathBuf::new();
        prune::loose_path(&ctx.repo.layout.objects_dir, id, &mut path)?;
        let published = store.write_loose_copy(id, kind, &data, age)?;
        let stamp = Stamp::get(&path)?.ok_or_else(|| Error::invalid("loose copy vanished"))?;
        if let Some(metadata) = published
            && stamp.published_from(&metadata)
            && let Some(limit) = &mut horizon
        {
            limit.created(id, stamp);
        }
        copies.push((path, stamp));
    }
    drop(reader);
    // Full GC planned retirement without any protected worktree or shallow
    // boundary. A late todo may name objects only by abbreviation.
    let check_retention = || -> Result<()> {
        if opts.full_gc && crate::maintenance::protected_logs(ctx)? {
            return Err(Error::invalid("object retention changed during gc repack"));
        }
        Ok(())
    };
    check_retention()?;
    let published = if let Some(writer) = plan.midx {
        let mut packs =
            if plan.midx_ids.is_some() { prune_packed::midx_catalogs::<H>(&dir)? } else { catalogs::<H>(&dir)? };
        let mut removed = plan.old.iter().map(|old| pack_name(&old.pack.path)).collect::<HashSet<_>>();
        for receipt in installed.iter().map(|(p, _)| p).chain(cruft_packs.iter().map(|(p, _)| p)) {
            removed.remove(OsStr::new(&format!("pack-{}.pack", receipt.checksum)));
        }
        packs.retain(|p| !removed.contains(pack_name(&p.path)));
        let mut preferred = None;
        if let Some((expected, exclude_cruft)) = plan.midx_ids {
            if exclude_cruft {
                omit_cruft(&mut packs)?;
            }
            if midx_members(&packs, &[])? != expected {
                return Err(Error::invalid("MIDX bitmap membership changed"));
            }
            let mut largest = 0;
            for pack in &packs {
                if pack.catalog.count() > largest && Stamp::get(&pack.path.with_extension("mtimes"))?.is_none() {
                    largest = pack.catalog.count();
                    preferred = pack.path.file_stem().map(OsStr::as_bytes);
                }
            }
        }
        if packs.is_empty() { None } else { Some(writer.publish(&packs, preferred)?) }
    } else {
        None
    };
    if let Some(stamp) = published {
        crate::multi_pack_index::cleanup_sidecars::<H>(&dir, stamp, plan.stale_bitmaps);
    }
    if let Some(batch) = plan.promisor {
        batch.compact(ctx, store, &opts.pack, limit)?;
    }
    let mut replacements = Vec::new();
    if !plan.old.is_empty() {
        let check = fori_core::trace::region("fori-repack", "replacement-check");
        let mut inventory = catalogs::<H>(&dir)?;
        let expected =
            installed.iter().map(|(p, ids)| (p, *ids)).chain(cruft_packs.iter().map(|(p, ids)| (p, ids.as_slice())));
        for (receipt, ids) in expected {
            let output = dir.join(format!("pack-{}.pack", receipt.checksum));
            let slot = inventory
                .iter()
                .position(|p| p.path == output)
                .ok_or_else(|| Error::invalid("missing replacement pack"))?;
            let mut new = inventory.swap_remove(slot);
            // An identical output is already installed. Reuse the verified
            // index without changing the pack's eligibility for other writers.
            if let Some(slot) = plan.old.iter().position(|old| old.pack.path == new.path && old.pack.unchanged()) {
                let old = plan.old.swap_remove(slot);
                if plan.bitmap.is_none()
                    && unmarked(&old.pack.path)
                    && let Some(stamp) = old.bitmap
                {
                    let path = old.pack.path.with_extension("bitmap");
                    check_retention()?;
                    #[cfg(test)]
                    tests::pause(tests::Phase::Bitmap, ctx.repo.layout.worktree.as_deref());
                    if stamp.matches(&path) && Stamp::get(&path.with_extension("promisor"))?.is_none() {
                        fs::remove_file(&path).map_err(|e| Error::io("remove old bitmap", &path, e))?;
                    }
                }
                new = old.pack;
            }
            new.verify_output(receipt)?;
            let _coverage = fori_core::trace::region("fori-repack", "replacement-coverage");
            if new.catalog.count() != ids.len() {
                return Err(Error::corrupt("replacement missing object"));
            }
            let mut expected = ids.to_vec();
            expected.sort_unstable();
            for (row, id) in expected.into_iter().enumerate() {
                if new.catalog.id(row)? != id {
                    return Err(Error::corrupt("replacement missing object"));
                }
            }
            if !new.verified_unchanged() {
                return Err(Error::invalid("replacement pack changed"));
            }
            replacements.push(new);
        }
        drop(check);
        #[cfg(test)]
        tests::pause(tests::Phase::Verified, ctx.repo.layout.worktree.as_deref());
        check_retention()?;
        let chain = plan.tip.map(|tip| tip.publish(ctx, &plan.old, &replacements)).transpose()?;
        let _phase = fori_core::trace::region("fori-repack", "retire");
        let published = match plan.existing {
            Some(index) => index.invalidate(&dir, &plan.old)?,
            None => published,
        };
        #[cfg(test)]
        tests::pause(tests::Phase::Retiring, ctx.repo.layout.worktree.as_deref());
        for prior in plan.old {
            if replacements.iter().any(|p| p.path == prior.pack.path) {
                continue;
            }
            check_retention()?;
            let seen = prior.keep_refreshed(store, &ctx.repo.layout.objects_dir)?;
            let proof =
                ReplacementProof::Repacked { packs: &replacements, copies: &copies, published, chain: chain.as_ref() };
            prior.retire(proof, seen)?;
        }
        if let Some(chain) = chain {
            chain.cleanup(&dir)?;
        }
    }
    if opts.delete {
        check_retention()?;
        let _phase = fori_core::trace::region("fori-repack", "prune-packed");
        let proof = match (&plan.duplicate_roots, installed.as_slice()) {
            (Some(roots), [(receipt, _)]) => Some((roots, receipt.checksum)),
            _ => None,
        };
        prune_packed::duplicates_with(ctx, false, replacements, proof)?;
    }
    if opts.server {
        server_info::<H>(ctx, plan.server_before).map_err(|err| match err.reason() {
            Reason::Unsupported(_) => Error::invalid("repository changed while updating server information"),
            _ => err,
        })?;
    }
    drop(external);
    drop(cruft_packs);
    drop(installed);
    Ok(ExitStatus::Success)
}

/// Borrow the verified replacements for the entire removal sequence. An
/// expiry always has a published MIDX; repack may instead have invalidated it.
pub(super) enum ReplacementProof<'a, H: HashKind> {
    Repacked {
        packs: &'a [Pack<H>],
        copies: &'a [(PathBuf, Stamp)],
        published: Option<Stamp>,
        chain: Option<&'a rollup::Published>,
    },
    Promisor {
        replacements: &'a [(Pack<H>, fori_odb::RepackReceipt<H>)],
        source_marker: Stamp,
    },
    Retained {
        packs: &'a [Pack<H>],
        published: Stamp,
    },
}

impl<H: HashKind> ReplacementProof<'_, H> {
    fn current(&self, source: &Path) -> Result<bool> {
        let dir = source.parent().ok_or_else(|| Error::invalid("pack directory missing"))?;
        let (packs, published, chain) = match self {
            Self::Promisor { replacements, source_marker } => {
                for (pack, receipt) in *replacements {
                    if !receipt.protected_promisor(&pack.path)
                        || !pack.verified_unchanged()
                        || Stamp::get(&pack.path.with_extension("mtimes"))?.is_some()
                    {
                        return Err(Error::invalid("promisor replacement changed during retirement"));
                    }
                }
                return Ok(!replacements.is_empty()
                    && replacements.iter().all(|(p, _)| p.path != source)
                    && promisor::standalone(dir)?
                    && Stamp::get(&source.with_extension("keep"))?.is_none()
                    && source_marker.matches(&source.with_extension("promisor")));
            }
            Self::Repacked { packs, copies, published, chain } => {
                if let Some(chain) = chain {
                    chain.check()?;
                }
                for pack in *packs {
                    if Stamp::get(&pack.path.with_extension("promisor"))?.is_some()
                        || chain.is_some() && Stamp::get(&pack.path.with_extension("mtimes"))?.is_some()
                    {
                        return Err(Error::invalid("replacement changed during retirement"));
                    }
                }
                if copies.iter().any(|(path, stamp)| !stamp.matches(path)) {
                    return Err(Error::invalid("replacement changed during repack"));
                }
                (*packs, *published, chain.map(|c| c.stamp))
            }
            Self::Retained { packs, published } => (*packs, Some(*published), None),
        };
        if !packs.iter().all(|p| retirement::replacement(p.path == source, || p.verified_unchanged())) {
            return Err(Error::invalid(match self {
                Self::Repacked { .. } | Self::Promisor { .. } => "replacement changed during repack",
                Self::Retained { .. } => "remaining packs changed during expiry",
            }));
        }
        Ok(Stamp::get(&dir.join("multi-pack-index"))? == published
            && Stamp::get(&dir.join("multi-pack-index.lock"))?.is_none()
            && Stamp::get(&dir.join("multi-pack-index.d/multi-pack-index-chain"))? == chain
            && Stamp::get(&dir.join("multi-pack-index.d/multi-pack-index-chain.lock"))?.is_none()
            && unmarked(source))
    }
}

impl<H: HashKind> Old<H> {
    pub(super) fn for_expiry(pack: Pack<H>) -> Result<Self> {
        let reverse = Stamp::get(&pack.path.with_extension("rev"))?;
        Ok(Self { pack, unreached: None, reverse, ages: None, bitmap: None })
    }
    /// A writer refreshes a pack's time to say that it uses an object in it.
    /// Read the time again before retirement and give it to loose copies of
    /// what the plan does not reach: neither an expired object that is in use
    /// again nor a younger age is lost with the pack. Returns the time seen
    /// last, if the pack holds anything that a later refresh would matter to.
    fn keep_refreshed(&self, store: &ObjectStore<H>, root: &Path) -> Result<Option<i64>> {
        let Some(unreached) = self.unreached.as_ref().filter(|ids| !ids.is_empty()) else { return Ok(None) };
        let mut reader = store.reader();
        let mut data = Vec::new();
        let mut path = PathBuf::new();
        let mut kept = self.pack.seconds();
        // Writing the copies takes time. Look again until nothing came in meanwhile.
        while let Some(now) = Stamp::get(&self.pack.path)?.filter(|now| now.seconds() > kept) {
            let age = u32::try_from(now.seconds()).map_err(|_| Error::invalid("mtime outside cruft format"))?;
            let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(age.into());
            for &id in unreached {
                let kind = reader.read(&id, &mut data)?;
                store.write_loose_copy(id, kind, &data, Some(age))?;
                prune::loose_path(root, id, &mut path)?;
                // A copy that was already there may be older.
                if Stamp::get(&path)?.is_some_and(|copy| copy.seconds() < now.seconds()) {
                    fs::File::open(&path)
                        .and_then(|file| file.set_modified(time))
                        .map_err(|e| Error::io("refresh loose copy", &path, e))?;
                }
            }
            kept = now.seconds();
            #[cfg(test)]
            prune::at("copied");
        }
        Ok(Some(kept))
    }
    fn age_current(&self) -> bool {
        self.unreached.is_some() || self.pack.same_age()
    }
    pub(super) fn retire(self, proof: ReplacementProof<'_, H>, seen: Option<i64>) -> Result<()> {
        let path = &self.pack.path;
        let rev = path.with_extension("rev");
        let ages = path.with_extension("mtimes");
        let bitmap = path.with_extension("bitmap");
        let ready = |expected_bitmap| -> Result<bool> {
            Ok(proof.current(path)?
                && Stamp::get(&rev)? == self.reverse
                && Stamp::get(&ages)? == self.ages
                && Stamp::get(&bitmap)? == expected_bitmap
                && self.pack.source_unchanged()
                && self.age_current())
        };
        if self.bitmap.is_some() {
            if !ready(self.bitmap)? {
                return Ok(());
            }
            fs::remove_file(&bitmap).map_err(|e| Error::io("remove old bitmap", &bitmap, e))?;
        }
        if !ready(None)? {
            return Ok(());
        }
        // Stop advertising the old copy first. A crash leaves at worst an
        // unindexed pack whose entire contents have already been replaced.
        // The index is set aside so that a pack which stays gets it back:
        // standalone prune refuses to run beside an unindexed pack.
        let idx = path.with_extension("idx");
        let aside = path.with_extension("idx-retiring");
        fs::rename(&idx, &aside).map_err(|e| Error::io("remove old index", &idx, e))?;
        #[cfg(test)]
        tests::after_index(path);
        // Each unlink has a separate check, not a transaction. Once the
        // index is gone, require its continued absence instead of its stamp.
        let unpublished = || -> Result<bool> {
            retirement::unpublished(
                proof.current(path)?,
                || Ok(Stamp::get(&idx)?.is_none()),
                || Ok(Stamp::get(&bitmap)?.is_none()),
            )
        };
        let retire = || -> Result<()> {
            if unpublished()?
                && Stamp::get(&ages)? == self.ages
                && Stamp::get(&rev)? == self.reverse
                && self.pack.same_pack()
                && self.age_current()
            {
                let removal = match seen {
                    Some(seen) => remove_unrefreshed(path, seen),
                    None => fs::remove_file(path),
                };
                if removal.is_ok()
                    && let Some(stamp) = self.ages
                    && unpublished()?
                    && Stamp::get(path)?.is_none()
                    && stamp.matches(&ages)
                {
                    let _ = fs::remove_file(&ages);
                }
                // The optional reverse index can retire with the index even if
                // unlinking the original pack failed. Never discard its ages.
                if let Some(stamp) = self.reverse
                    && unpublished()?
                    && (if removal.is_ok() {
                        Stamp::get(path)?.is_none()
                    } else {
                        self.pack.same_pack() && Stamp::get(&ages)? == self.ages
                    })
                    && stamp.matches(&rev)
                {
                    let _ = fs::remove_file(rev);
                }
                removal.map_err(|e| Error::io("remove old pack", path, e))?;
                if matches!(proof, ReplacementProof::Promisor { .. })
                    && Stamp::get(path)?.is_none()
                    && Stamp::get(&ages)?.is_none()
                    && unpublished()?
                {
                    let marker = path.with_extension("promisor");
                    fs::remove_file(&marker).map_err(|e| Error::io("remove old promisor marker", &marker, e))?;
                }
            }
            Ok(())
        };
        let result = retire();
        if Stamp::get(path)?.is_some() {
            // Never over an index that a writer has published meanwhile.
            match fs::hard_link(&aside, &idx) {
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists => {
                    return Err(Error::io("restore index", &idx, e));
                }
                _ => (),
            }
        }
        fs::remove_file(&aside).map_err(|e| Error::io("remove old index", &aside, e))?;
        result
    }
}

/// A writer refreshes a pack under its name. Take the name away, look once
/// more and give it back to a pack that was used again after `seen`.
fn remove_unrefreshed(path: &Path, seen: i64) -> io::Result<()> {
    let aside = path.with_extension("pack-retiring");
    fs::rename(path, &aside)?;
    let give_back = || prune_packed::put_back(rustix::fs::CWD, &aside, path).map_err(io::Error::from);
    let unused = aside.symlink_metadata().is_ok_and(|meta| meta.mtime() <= seen);
    prune::race::moved(unused, || fs::remove_file(&aside).or_else(|e| give_back().and(Err(e))), give_back)
}

fn visit_server_refs<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    mut emit: impl FnMut(&[u8], Id<H>, Id<H>),
) -> Result<()> {
    let refs = revision::refs::<H>(&ctx.repo.layout)?;
    let mut scratch = Vec::new();
    let mut reader = store.reader();
    ranges::ref_pages(refs.as_ref(), b"refs/", |page| {
        for row in page.rows() {
            let (target, _) =
                peel_with_reader(&mut reader, row.id, Peel::Tags, &mut scratch).map_err(|err| match err.reason() {
                    Reason::Missing(_) => Error::invalid(format!("bad object {}", String::from_utf8_lossy(row.name))),
                    _ => err,
                })?;
            emit(row.name, row.id, target);
        }
        Ok(())
    })
}

pub(super) fn server_refs<H: HashKind>(ctx: &Context<'_>, store: &ObjectStore<H>) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    visit_server_refs(ctx, store, |name, id, target| {
        data.extend_from_slice(id.hex().as_bytes());
        data.push(b'\t');
        data.extend_from_slice(name);
        data.push(b'\n');
        if target != id {
            data.extend_from_slice(target.hex().as_bytes());
            data.push(b'\t');
            data.extend_from_slice(name);
            data.extend_from_slice(b"^{}\n");
        }
    })?;
    Ok(data)
}

fn server_info<H: HashKind>(ctx: &Context<'_>, before: Option<[Option<Stamp>; 2]>) -> Result<()> {
    let root = &ctx.repo.layout.objects_dir;
    let path = root.join("info/packs");
    let packs = crate::update_server_info::pack_listing(&path, &catalogs::<H>(&root.join("pack"))?, false)?;
    // Re-open both stores after retirement: a concurrent branch or tag may
    // refer to an object that was not even present when planning began.
    let refs = server_refs(ctx, &ctx.objects::<H>()?)?;
    let shared = ctx.storage()?.shared_repository;
    let info = ctx.repo.layout.common_dir.join("info/refs");
    if let Some([old_refs, old_packs]) = before {
        for (dest, data, prior) in [(info, refs, old_refs), (path, packs, old_packs)] {
            if let Some(tmp) = stage_info(&dest, &data, false, shared)? {
                if let Some(stamp) = prior {
                    if !stamp.matches(&dest) {
                        return Err(Error::invalid("server information changed during repack"));
                    }
                    tmp.persist(&dest)?;
                } else {
                    tmp.persist_new(&dest)?;
                }
            }
        }
        return Ok(());
    }
    write_info(info, &refs, false, shared)?;
    write_info(path, &packs, false, shared)
}
pub(super) fn write_info(path: PathBuf, data: &[u8], force: bool, shared: i32) -> Result<()> {
    if let Some(tmp) = stage_info(&path, data, force, shared)? {
        tmp.persist(&path)?;
    }
    Ok(())
}
fn stage_info(path: &Path, data: &[u8], force: bool, shared: i32) -> Result<Option<TempFile>> {
    if !force
        && fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.len() == data.len() as u64)
        && fs::File::open(path).is_ok_and(|mut file| {
            use std::io::Read;
            let mut buf = [0u8; 8192];
            data.chunks(8192)
                .all(|chunk| buf.get_mut(..chunk.len()).is_some_and(|b| file.read_exact(b).is_ok() && b == chunk))
        })
    {
        return Ok(None);
    }
    let dir = path.parent().ok_or_else(|| Error::invalid("missing info directory"))?;
    if shared == 0 {
        fs::create_dir_all(dir).map_err(|e| Error::io("create", dir, e))?;
    } else {
        match fs::create_dir(dir) {
            Ok(()) => crate::init::adjust(dir, shared)?,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && dir.is_dir() => (),
            Err(e) => return Err(Error::io("create", dir, e)),
        }
    }
    let mut tmp = TempFile::new(dir, FileMode::Normal)?;
    tmp.write_all(data).map_err(|e| Error::io("write server info", path, e))?;
    if shared != 0 {
        let perms = tmp.file().metadata().map_err(|e| Error::io("stat", path, e))?.permissions();
        tmp.file()
            .set_permissions(crate::init::adjusted(perms, shared, false))
            .map_err(|e| Error::io("chmod", path, e))?;
    }
    Ok(Some(tmp))
}
