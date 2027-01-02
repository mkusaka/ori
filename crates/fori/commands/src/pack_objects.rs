use crate::{Context, ExitStatus, ranges, revision};
use filter::Filters;
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256};
use fori_history::{History, Tag};
use fori_odb::{ObjectStore, PackOptions};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::io::{self, BufRead, Write};
use std::os::unix::ffi::OsStrExt;

#[derive(Default)]
struct Plan {
    opts: PackOptions,
    stdout: bool,
    revs: bool,
    shallow: bool,
    ignore_shallow_file: bool,
    all: bool,
    reflog: bool,
    indexed: bool,
    keep_parents: bool,
    non_empty: bool,
    local: bool,
    honor_keep: bool,
    keep: HashSet<OsString>,
    stdin_packs: bool,
    cruft: Option<u64>,
    loosen: Option<u64>,
    pack_loose: bool,
    follow: bool,
    path_walk: bool,
    islands: bool,
    name_hash_v2: bool,
    missing: Missing,
    exclude_promisor: bool,
    best_effort: bool,
    unpacked: bool,
    incremental: bool,
    include_tag: bool,
    filter: Option<Filters>,
    index_v1: bool,
    index_offset_limit: Option<u32>,
    bitmaps: bool,
    sparse: bool,
    write_bitmap: bool,
    quiet_bitmap: bool,
    progress: bool,
    prefix: Option<OsString>,
    limit: u64,
}
mod coverage;
mod filter;
mod named;
mod sources;

#[derive(Default, PartialEq)]
enum Missing {
    #[default]
    Error,
    Any,
    Promisor,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    run_with_boundary(ctx, args, false)
}

// Pack cutoffs are timestamps: even 'now' must preserve future-dated objects.
fn cutoff(value: &[u8]) -> Result<u64> {
    if value == b"now" {
        Ok(std::time::UNIX_EPOCH.elapsed().map_err(|_| Error::invalid("system time"))?.as_secs())
    } else {
        crate::prune::expiry(value)
    }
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
        sparse: ctx.repo.config.boolean("pack.usesparse", true)?,
        index_v1: match ctx.repo.config.integer("pack.indexversion", 2)? {
            0 | 1 => true,
            2 => false,
            _ => return Err(Error::invalid("invalid pack.indexVersion")),
        },
        ..Default::default()
    };
    let mut write_bitmap = false;
    let mut path_walk = None;
    let opts = &mut plan.opts;
    opts.compression = storage.pack_compression;
    opts.threads = storage.pack_threads.unwrap_or(0);
    opts.window_memory = usize::try_from(ctx.repo.config.integer("pack.windowmemory", 0)?)
        .map_err(|_| Error::invalid("pack.windowMemory"))?;
    opts.window = usize::try_from(ctx.repo.config.integer("pack.window", 10)?.max(0))
        .map_err(|_| Error::invalid("pack.window"))?;
    opts.depth =
        usize::try_from(ctx.repo.config.integer("pack.depth", 50)?).map_err(|_| Error::invalid("pack.depth"))?;
    let mut words = args.iter();
    let mut options = true;
    while let Some(arg) = words.next() {
        match if options { arg.as_bytes() } else { b"" } {
            b"--" | b"--end-of-options" => options = false,
            b"--stdout" | b"--no-stdout" => plan.stdout = arg == "--stdout",
            b"--revs" | b"--no-revs" => plan.revs = arg == "--revs",
            b"--shallow" | b"--no-shallow" => plan.shallow = arg == "--shallow",
            b"--sparse" => plan.sparse = true,
            b"--no-sparse" => plan.sparse = false,
            b"--use-bitmap-index" => plan.bitmaps = true,
            b"--no-use-bitmap-index" => plan.bitmaps = false,
            b"--write-bitmap-index" | b"--write-bitmap-index-quiet" => {
                write_bitmap = true;
                plan.quiet_bitmap = arg == "--write-bitmap-index-quiet";
            }
            b"--no-write-bitmap-index" => write_bitmap = false,
            b"--all" => plan.all = true,
            b"--reflog" => plan.reflog = true,
            b"--indexed-objects" => plan.indexed = true,
            b"--keep-true-parents" => plan.keep_parents = true,
            b"--non-empty" => plan.non_empty = true,
            b"--local" => plan.local = true,
            b"--honor-pack-keep" | b"--no-honor-pack-keep" => plan.honor_keep = arg == "--honor-pack-keep",
            b"--unpack-unreachable" => plan.loosen = Some(0),
            b"--no-unpack-unreachable" => plan.loosen = None,
            bytes if let Some(value) = bytes.strip_prefix(b"--unpack-unreachable=") => {
                plan.loosen = Some(cutoff(value)?);
            }
            bytes if let Some(name) = bytes.strip_prefix(b"--keep-pack=") => {
                plan.keep.insert(std::ffi::OsStr::from_bytes(name).to_owned());
            }
            b"--cruft" | b"--cruft-expiration" => {
                plan.cruft.get_or_insert(0);
            }
            b"--no-cruft" | b"--no-cruft-expiration" => plan.cruft = None,
            bytes if let Some(value) = bytes.strip_prefix(b"--cruft-expiration=") => {
                plan.cruft = Some(cutoff(value)?);
            }
            b"--stdin" => return Err(Error::invalid("disallowed abbreviated or ambiguous option 'stdin'")),
            b"--stdin-packs" => plan.stdin_packs = true,
            b"--stdin-packs=follow" => {
                plan.stdin_packs = true;
                plan.follow = true;
            }
            b"--missing=error" => plan.missing = Missing::Error,
            b"--missing=allow-any" => plan.missing = Missing::Any,
            b"--missing=allow-promisor" => plan.missing = Missing::Promisor,
            bytes if bytes.starts_with(b"--missing=") => return Err(Error::invalid("invalid value for --missing")),
            b"--exclude-promisor-objects" | b"--no-exclude-promisor-objects" => {
                plan.exclude_promisor = arg == "--exclude-promisor-objects";
            }
            b"--exclude-promisor-objects-best-effort" | b"--no-exclude-promisor-objects-best-effort" => {
                plan.best_effort = arg == "--exclude-promisor-objects-best-effort";
            }
            b"--unpacked" => plan.unpacked = true,
            b"--pack-loose-unreachable" | b"--no-pack-loose-unreachable" => {
                plan.pack_loose = arg == "--pack-loose-unreachable"
            }
            b"--incremental" => plan.incremental = true,
            b"--thin" | b"--no-thin" => opts.thin = arg == "--thin",
            b"--delta-islands" | b"--no-delta-islands" => plan.islands = arg == "--delta-islands",
            b"--delta-base-offset" => opts.delta_base_offset = true,
            b"--no-delta-base-offset" => opts.delta_base_offset = false,
            b"--reuse-delta" | b"--no-reuse-delta" => opts.reuse_deltas = arg == "--reuse-delta",
            b"--reuse-object" | b"--no-reuse-object" => opts.reuse_objects = arg == "--reuse-object",
            b"--quiet" | b"-q" | b"--no-progress" | b"--no-all-progress" => plan.progress = false,
            b"--progress" | b"--all-progress" => plan.progress = true,
            // The single progress mode already includes writing.
            b"--all-progress-implied" | b"--no-all-progress-implied" => (),
            b"--include-tag" => plan.include_tag = true,
            b"--no-include-tag" => plan.include_tag = false,
            b"--no-filter" => plan.filter = None,
            bytes if bytes == b"--filter" || bytes.starts_with(b"--filter=") => {
                let Some(raw) = bytes.strip_prefix(b"--filter=").or_else(|| words.next().map(|a| a.as_bytes())) else {
                    eprintln!("error: option `filter' requires a value");
                    return crate::help::usage_error(b"pack-objects");
                };
                plan.filter.get_or_insert_default().add(ctx, raw)?;
            }
            bytes if let Some(raw) = bytes.strip_prefix(b"--max-pack-size=") => {
                plan.limit =
                    u64::try_from(fori_repo::config_integer(raw)?).map_err(|_| Error::invalid("invalid pack size"))?;
            }
            bytes if let Some(raw) = bytes.strip_prefix(b"--index-version=") => {
                plan.index_v1 = crate::index_pack::index_version(raw, true, &mut plan.index_offset_limit)?;
            }
            bytes if let Some(value) = bytes.strip_prefix(b"--name-hash-version=") => {
                let version = std::str::from_utf8(value).ok().and_then(|v| v.parse::<i32>().ok());
                plan.name_hash_v2 = match version {
                    Some(2) => true,
                    Some(1 | ..=-1) => false,
                    _ => {
                        return Err(Error::invalid(format!(
                            "invalid --name-hash-version option: {}",
                            String::from_utf8_lossy(value)
                        )));
                    }
                };
            }
            b"--path-walk" | b"--no-path-walk" => path_walk = Some(arg == "--path-walk"),
            bytes if let Some(value) = bytes.strip_prefix(b"--window=") => opts.window = nonnegative(value)?,
            bytes if let Some(value) = bytes.strip_prefix(b"--window-memory=") => {
                opts.window_memory =
                    usize::try_from(fori_repo::config_integer(value)?).map_err(|_| Error::invalid("window memory"))?;
            }
            bytes if let Some(value) = bytes.strip_prefix(b"--depth=") => opts.depth = nonnegative(value)?,
            bytes if bytes == b"--threads" || bytes.starts_with(b"--threads=") => {
                let value = bytes
                    .strip_prefix(b"--threads=")
                    .or_else(|| words.next().map(|a| a.as_bytes()))
                    .ok_or_else(|| Error::invalid("missing pack thread count"))?;
                opts.threads = revision::number(value)?;
            }
            bytes if bytes.starts_with(b"--compression=") => {
                opts.compression = std::str::from_utf8(&bytes[14..])
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(|| Error::invalid("pack compression"))?
            }
            [b'-', b'-', option @ ..] => {
                eprintln!("error: unknown option `{}'", String::from_utf8_lossy(option));
                return crate::help::usage_error(b"pack-objects");
            }
            [b'-', option, ..] => {
                eprintln!("error: unknown switch `{}'", char::from(*option));
                return crate::help::usage_error(b"pack-objects");
            }
            _ if plan.prefix.is_none() => plan.prefix = Some(arg.clone()),
            _ => return Ok(ExitStatus::Usage),
        }
    }
    opts.reuse_deltas &= opts.reuse_objects;
    plan.revs |= opts.thin;
    if write_bitmap && !plan.stdout && plan.name_hash_v2 {
        let _ =
            writeln!(io::stderr().lock(), "warning: currently, --write-bitmap-index requires --name-hash-version=1");
        plan.name_hash_v2 = false;
    }
    plan.write_bitmap = write_bitmap && !plan.stdout && plan.all;
    if plan.write_bitmap {
        plan.bitmaps = false;
    }
    if plan.best_effort {
        if plan.exclude_promisor {
            return Err(Error::invalid("incompatible promisor exclusion modes"));
        }
        if plan.loosen.is_some()
            || plan.pack_loose
            || plan.write_bitmap
            || plan.filter.is_some()
            || plan.unpacked
            || plan.shallow
            || opts.thin
        {
            return Err(Error::unsupported("partial best-effort pack selection"));
        }
        plan.revs = true;
        plan.bitmaps = false;
        plan.missing = Missing::Any;
    }
    if plan.loosen.is_some() {
        if plan.stdout
            || plan.write_bitmap
            || plan.filter.is_some()
            || plan.incremental
            || plan.unpacked
            || plan.shallow
            || plan.cruft.is_some()
            || plan.stdin_packs
            || crate::fsck::has_promisor(ctx)?
        {
            return Err(Error::unsupported("partial unpack-unreachable selection"));
        }
        // A cutoff can only discard objects after a complete root walk.
        if !(plan.all && plan.reflog && plan.indexed) {
            plan.loosen = Some(0);
        }
        plan.revs = true;
    }
    if plan.pack_loose {
        if plan.exclude_promisor || plan.filter.is_some() || plan.loosen.is_some() || write_bitmap {
            return Err(Error::unsupported("partial loose object selection"));
        }
        plan.revs = true;
    }
    plan.revs |=
        plan.all || plan.reflog || plan.indexed || (!plan.stdin_packs && (plan.unpacked || plan.exclude_promisor));
    plan.path_walk = match path_walk {
        Some(value) => value,
        None => {
            plan.revs
                && !args.iter().any(|a| a == "--use-bitmap-index")
                && ctx.repo.config.boolean("pack.usepathwalk", false)?
        }
    };
    if plan.path_walk && plan.best_effort {
        return Err(Error::unsupported("best-effort exclusion with path walk"));
    }
    if plan.path_walk && !plan.revs {
        return Err(Error::unsupported("path walk without revisions"));
    }
    if plan.follow && plan.incremental {
        return Err(Error::unsupported("incremental pack follow"));
    }
    if plan.stdin_packs && plan.filter.is_some() {
        return Err(Error::invalid("options '--stdin-packs' and '--filter' cannot be used together"));
    }
    if plan.stdin_packs && plan.revs {
        return Err(Error::invalid("cannot use internal rev list with --stdin-packs"));
    }
    if let Some(filters) = &mut plan.filter {
        if plan.path_walk {
            filters.path_walk()?;
        }
        if !plan.revs || plan.unpacked || (!plan.stdout && opts.thin) {
            return Err(Error::unsupported("pack filter outside revision traversal"));
        }
        // A partial receiver may not have the blobs below its common
        // commits. Keep this pack independent of external delta bases.
        opts.thin = false;
        plan.bitmaps &= filters.blobless();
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
    if plan.cruft.is_some() {
        if plan.revs {
            return Err(Error::invalid("cannot use internal rev list with --cruft"));
        }
        if plan.stdin_packs {
            return Err(Error::invalid("options '--stdin-packs' and '--cruft' cannot be used together"));
        }
        if plan.incremental || plan.include_tag {
            return Err(Error::unsupported("incremental or tagged cruft selection"));
        }
    }
    if plan.write_bitmap && (plan.filter.is_some() || crate::fsck::has_promisor(ctx)?) {
        return Err(Error::unsupported("partial pack bitmap"));
    }
    if (1..1_048_576).contains(&plan.limit) {
        let _ = writeln!(io::stderr().lock(), "warning: minimum pack size limit is 1 MiB");
        plan.limit = 1_048_576;
    }
    match ctx.repo.layout.format {
        Format::Sha1 => produce::<Sha1>(ctx, plan),
        Format::Sha256 => produce::<Sha256>(ctx, plan),
    }
    .map_err(|error| match error.reason() {
        fori_core::Reason::Missing(id) => Error::invalid(format!("unable to read {id}")),
        _ => error,
    })
}

#[derive(Default)]
struct Selection<H: HashKind> {
    ids: Vec<Id<H>>,
    bases: Vec<Id<H>>,
    hints: Hints<H>,
    no_delta: bool,
    cruft: Option<crate::repack::cruft::Cruft<H>>,
}

#[derive(Default)]
pub(crate) struct Hints<H: HashKind> {
    name_hash_v2: bool,
    pub(crate) names: HashMap<Id<H>, u32>,
    paths: Option<HashMap<(u32, Vec<u8>), u32>>,
}

impl<H: HashKind> Hints<H> {
    pub(crate) fn by_path() -> Self {
        Self { paths: Some(HashMap::new()), ..Default::default() }
    }

    // Nonzero IDs keep whole path groups in the same compression window
    // even when different directories collide under the rolling name hash.
    fn child(&mut self, prefix: u32, name: &[u8], tree: bool) -> Result<u32> {
        if let Some(paths) = &mut self.paths {
            let next = u32::try_from(paths.len() + 1).map_err(|_| Error::invalid("too many pack paths"))?;
            return Ok(*paths.entry((prefix, name.to_vec())).or_insert(next));
        }
        if self.name_hash_v2 {
            return Ok(name_hash_v2(prefix, name));
        }
        let hash = name_hash(prefix, name);
        Ok(if tree { name_hash(hash, b"/") } else { hash })
    }
}

// Git pack-objects.h, pack_name_hash v1. Carry the prefix through the
// tree stack so hashing a leaf never needs the complete path.
pub(super) fn name_hash(prefix: u32, path: &[u8]) -> u32 {
    path.iter()
        .filter(|b| !b.is_ascii_whitespace())
        .fold(prefix, |hash, &b| (hash >> 2).wrapping_add(u32::from(b) << 24))
}

// Version 2 folds each directory into the prefix separately from the leaf.
fn name_hash_v2(prefix: u32, path: &[u8]) -> u32 {
    path.split(|&b| b == b'/').fold(prefix, |base, component| {
        let hash = component
            .iter()
            .filter(|b| !b.is_ascii_whitespace())
            .fold(0u32, |hash, b| (hash >> 2).wrapping_add(u32::from(b.reverse_bits()) << 24));
        (base >> 6) ^ hash
    })
}

#[test]
fn version_two_hash_carries_directories() {
    assert_eq!(name_hash_v2(0, b"a/b"), 0x4418_0000);
    assert_eq!(name_hash_v2(name_hash_v2(0, b"a"), b"b"), name_hash_v2(0, b"a /b"));
}

fn produce<H: HashKind>(ctx: &mut Context<'_>, mut plan: Plan) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    if plan.all && plan.loosen.is_some() {
        // A caller can retire the input packs as soon as we report success.
        crate::refs::verify_stores::<H>(ctx, false)?;
    }
    // Git loads island marks in get_object_list, not for explicit object lists.
    if plan.islands && plan.revs && ctx.repo.config.raw("pack.island").is_some() {
        if plan.shallow
            || crate::fsck::has_promisor(ctx)?
            || crate::prune_packed::Stamp::get(&ctx.repo.layout.common_dir.join("shallow"))?.is_some()
        {
            return Err(Error::unsupported("delta islands with incomplete history"));
        }
        crate::repack::islands::configure(ctx, &store, &mut plan.opts)?;
        if plan.opts.islands.is_some() {
            plan.bitmaps = false;
        }
    }
    let metrics = fori_core::trace::wants_metrics();
    let bitmap_reuse = plan.stdout
        && plan.revs
        && plan.filter.is_none()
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
    if plan.stdout && !plan.revs && !plan.stdin_packs && !selection.bases.is_empty() {
        // A leading -tree in the object list advertises preferred bases.
        plan.opts.thin = true;
    }
    if selection.no_delta {
        // The producer currently controls delta search per output, not per path.
        plan.opts.window = 0;
        plan.opts.reuse_deltas = false;
    }
    if let Some(expiry) = plan.loosen {
        sources::loosen(ctx, &store, &plan, &selection.ids, expiry)?;
    }
    if plan.non_empty && selection.ids.is_empty() {
        return Ok(ExitStatus::Success);
    }
    if plan.progress && !selection.ids.is_empty() {
        let count = selection.ids.iter().collect::<HashSet<_>>().len();
        let _ = writeln!(io::stderr().lock(), "Enumerating objects: {}, done.", selection.ids.len());
        progress("Counting", count);
    }
    let write = fori_core::trace::region("pack-objects", "write-pack-file");
    let (stats, bytes) = if let Some(name) = &plan.prefix {
        named::write(ctx, &store, &plan, name, selection)?
    } else {
        let mut output = PackOutput { sink: &mut ctx.out, bytes: 0 };
        let multi = match ctx.repo.config.get("pack.allowpackreuse") {
            Some(value) => value.eq_ignore_ascii_case(b"multi"),
            None => ctx.repo.config.boolean("feature.experimental", false).unwrap_or(false),
        };
        let owners = if bitmap_reuse
            && plan.opts.reuse_objects
            && plan.opts.reuse_deltas
            && ctx.repo.config.boolean("core.multipackindex", true)?
        {
            coverage::owners(&store, &ctx.repo.layout.objects_dir, &selection.ids, multi)
        } else {
            None
        };
        let (_, stats) = store.write_bitmap_pack_stats(
            &selection.ids,
            &selection.bases,
            &selection.hints.names,
            &plan.opts,
            &mut output,
            owners.as_ref(),
        )?;
        (stats, output.bytes)
    };
    fori_core::trace::number("pack-objects", "write_pack_file/wrote_bytes", bytes);
    fori_core::trace::number("pack-objects", "write_pack_file/wrote", stats.objects);
    drop(write);
    if plan.progress || metrics {
        if plan.progress && plan.path_walk {
            let _ = writeln!(io::stderr().lock(), "Compressing objects by path: {}, done.", stats.objects);
        } else if plan.progress && stats.candidates > 1 {
            progress("Compressing", stats.candidates);
        }
        // A complete single-pack bitmap needs no MIDX ownership map.
        let full = bitmap_reuse
            && stats.bitmap_packs == 0
            && stats
                .full_run
                .is_some_and(|sum| coverage::covered(&store, &ctx.repo.layout.objects_dir, sum, stats.reused));
        let (packed, deltas) =
            if full { (stats.reused, stats.reused_deltas) } else { (stats.bitmap_objects, stats.bitmap_deltas) };
        let written_deltas = stats.deltas.saturating_sub(deltas);
        let reused = stats.reused.saturating_sub(packed);
        let reused_deltas = stats.reused_deltas.saturating_sub(deltas);
        let packs = stats.bitmap_packs + usize::from(full);
        if plan.progress {
            let _ = writeln!(
                io::stderr().lock(),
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
                ("range-bytes", stats.range_bytes as usize),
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
    if let Some(expiry) = plan.cruft {
        let mut cruft = sources::cruft(ctx, store, expiry, plan.honor_keep, &mut input)?;
        selection.ids = std::mem::take(&mut cruft.ids);
        selection.cruft = Some(cruft);
        return Ok(selection);
    }
    if plan.path_walk {
        selection.hints = Hints::by_path();
    }
    selection.hints.name_hash_v2 = plan.name_hash_v2;
    let mut sources = sources::Sources::load(ctx, store, plan, &mut input, &mut selection)?;
    let packed =
        ((plan.unpacked && !plan.stdin_packs) || plan.incremental).then(|| store.pack_membership()).transpose()?;
    let include = |id: &Id<H>| -> Result<bool> {
        match &packed {
            Some(in_pack) => Ok(!in_pack(id)?),
            None => Ok(true),
        }
    };
    let mut shallow = if plan.shallow {
        let mut overrides = fori_history::Overrides::default();
        overrides.keep_true_parents = plan.keep_parents;
        ranges::read_grafts(ctx, &mut overrides)?;
        if !plan.ignore_shallow_file {
            overrides.read_shallow(&ranges::optional(&ctx.repo.layout.common_dir.join("shallow"))?)?;
        }
        Some(overrides)
    } else {
        None
    };
    let mut history = if plan.revs && !plan.shallow {
        let mut overrides = ranges::replacements(ctx)?;
        overrides.keep_true_parents = plan.keep_parents;
        Some(ranges::history_with(ctx, store, overrides)?)
    } else {
        None
    };
    let mut range = ranges::Range::default();
    if plan.all || plan.reflog || plan.indexed {
        sources::roots(ctx, store, plan, &mut selection.ids)?;
    }
    let mut line = Vec::new();
    let mut inverted = false;
    let mut preferred = Vec::new();
    loop {
        line.clear();
        if plan.stdin_packs
            || input.read_until(b'\n', &mut line).map_err(|e| Error::io("read pack list", "stdin", e))? == 0
        {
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
                let hash = if plan.name_hash_v2 { name_hash_v2(0, name) } else { name_hash(0, name) };
                selection.hints.names.entry(id).or_insert(hash);
                if plan.stdout
                    && base.is_none()
                    && let Some(path) = name.strip_prefix(b" ")
                    && !path.is_empty()
                {
                    for tree in selection.bases.iter().take(plan.opts.window) {
                        let spec = [tree.hex().as_bytes(), b":", path].concat();
                        if let Ok(old) = revision::resolve_in(ctx, &spec, store) {
                            preferred.push(old.id);
                            selection.hints.names.entry(old.id).or_insert(hash);
                        }
                    }
                }
            }
            if base.is_some() {
                selection.bases.push(id);
            } else {
                selection.ids.push(id);
            }
        }
    }
    selection.bases.extend(preferred);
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
        let mut seen = if plan.exclude_promisor { std::mem::take(&mut sources.promised) } else { HashSet::new() };
        let haves = std::mem::take(&mut selection.bases);
        // The sparse walk only supplies negative marks, not a list of
        // external bases. Keep the complete walk for thin and filtered packs.
        let sparse = plan.sparse
            && !plan.best_effort
            && !haves.is_empty()
            && !plan.opts.thin
            && !plan.unpacked
            && !plan.incremental
            && !plan.exclude_promisor
            && plan.filter.is_none()
            && haves.iter().chain(&selection.ids).all(|id| matches!(store.header(id), Ok((ObjectKind::Commit, _))));
        // Git walks neither side of what its bitmaps cover.
        let bitmap = if plan.stdout
            && plan.bitmaps
            && !plan.unpacked
            && !plan.incremental
            && !plan.exclude_promisor
            && !plan.best_effort
        {
            match &plan.filter {
                None => bitmap_closure(ctx, store, &mut history, &selection.ids, &haves, Some(&mut selection.hints))?,
                Some(filter) if haves.is_empty() && filter.blobless() && history.allows_pack_bitmap() => {
                    bitmap_blobless(ctx, store, &mut history, &selection.ids, filter)?
                }
                Some(_) => None,
            }
        } else {
            None
        };
        if bitmap.is_some() {
            // Git marks no preferred bases here; the boundary trees are cheap.
            if plan.opts.thin && !haves.is_empty() {
                selection.bases =
                    walk(store, &mut history, &haves, &mut HashSet::new(), None, |_| Ok(true), Walk::Boundary)?;
                available_bases(store, &mut selection.bases)?;
            }
        } else {
            let excluded = walk(
                store,
                &mut history,
                &haves,
                &mut seen,
                (plan.opts.thin && plan.bitmaps).then_some(&mut selection.hints),
                |_| Ok(true),
                if sparse { Walk::SparseHave } else { Walk::Have },
            )?;
            // Thin exclusion needs the entire HAVE closure. Without bitmap reuse,
            // only the boundary trees are candidates for external deltas; do
            // not let an unrelated buried ancestor influence compression.
            selection.bases = if plan.opts.thin && !plan.bitmaps {
                drop(excluded);
                walk(
                    store,
                    &mut history,
                    &haves,
                    &mut HashSet::new(),
                    Some(&mut selection.hints),
                    |_| Ok(true),
                    Walk::Boundary,
                )?
            } else {
                excluded
            };
            if plan.opts.thin {
                available_bases(store, &mut selection.bases)?;
            }
        }
        let mode = match &plan.filter {
            None if plan.best_effort => {
                Walk::Standalone { midx: ctx.repo.config.boolean("core.multipackindex", true)? }
            }
            Some(filter) => Walk::Filtered(filter, None),
            None if plan.unpacked => Walk::Unpacked,
            None if sparse => Walk::Sparse,
            None => Walk::Required,
        };
        // Bitmap enumeration is independent of whether compressed ranges can be reused.
        selection.ids = if let Some(ids) = bitmap {
            ids
        } else {
            walk(store, &mut history, &selection.ids, &mut seen, Some(&mut selection.hints), include, mode)?
        };
    }
    if plan.pack_loose {
        // Add physical loose entries, not a new traversal through their dependencies.
        let mut selected = selection.ids.iter().copied().collect::<HashSet<_>>();
        crate::count_objects::loose_files(&ctx.repo.layout.objects_dir, |_, id| {
            if let Some(id) = id
                && selected.insert(id)
                && include(&id)?
            {
                selection.ids.push(id);
            }
            Ok(())
        })?;
    }
    if plan.include_tag && !selection.ids.is_empty() {
        include_tags(ctx, store, &mut selection.ids, |id| Ok(!plan.incremental || include(id)?))?;
    }
    sources.filter(store, plan, &mut selection.ids)?;
    // Accepted peers get --missing=allow-promisor. Otherwise resolve promises before emitting bytes.
    if plan.stdout && plan.revs && plan.missing == Missing::Error && !sources.promised.is_empty() {
        let candidates = selection.ids.iter().copied().filter(|id| sources.promised.contains(id)).collect();
        let missing = crate::transfer::promisor::missing(store, candidates).inspect_err(|error| {
            if matches!(error.reason(), fori_core::Reason::Missing(_)) {
                let _ =
                    writeln!(io::stderr().lock(), "warning: lazy fetching disabled; some objects may not be available");
            }
        })?;
        // upload-pack leaves the variable unset for trusted repositories.
        // missing() already rejects disabled and quarantined fetches.
        if !missing.is_empty() {
            let Some(filter) = &plan.filter else {
                crate::transfer::promisor::ensure(ctx, store, missing)?;
                return Ok(selection);
            };
            crate::transfer::promisor::ensure(ctx, store, missing.clone())?;
            let mut omit = HashSet::new();
            for id in missing {
                let (kind, size) = store.header(&id)?;
                if !filter.accepts(kind, size) {
                    omit.insert(id);
                }
            }
            selection.ids.retain(|id| !omit.contains(id));
        }
    }
    Ok(selection)
}

// A negative tree excludes its entries even if the sender cannot use them as delta bases.
pub(crate) fn available_bases<H: HashKind>(store: &ObjectStore<H>, bases: &mut Vec<Id<H>>) -> Result<()> {
    let mut present = Vec::new();
    store.probe(bases, &mut present)?;
    let mut present = present.into_iter();
    bases.retain(|_| present.next() == Some(true));
    Ok(())
}

pub(crate) struct PackOutput<W> {
    pub sink: W,
    pub bytes: u64,
}

impl<W: io::Write> io::Write for PackOutput<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.sink.write(buf)?;
        self.bytes += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.sink.flush()
    }
}

pub(crate) fn progress(phase: &str, count: usize) {
    if count == 0 {
        return;
    }
    let mut stderr = io::stderr().lock();
    let mut last = None;
    for percentage in 0..=100u128 {
        let n = (percentage * count as u128).div_ceil(100).max(1);
        if last != Some(n) {
            let percent = n * 100 / count as u128;
            if write!(stderr, "{phase} objects: {percent:3}% ({n}/{count})\r").is_err() {
                return;
            }
            last = Some(n);
        }
    }
    let _ = writeln!(stderr, "{phase} objects: 100% ({count}/{count}), done.");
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

/// The closure of `wants` without that of `haves`, walking only what a
/// reachability bitmap does not cover, as pack-objects does in Git. It chooses
/// what to send, never what to delete. None: there is no usable bitmap.
pub(crate) fn bitmap_closure<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    history: &mut History<'_, H>,
    wants: &[Id<H>],
    haves: &[Id<H>],
    names: Option<&mut Hints<H>>,
) -> Result<Option<Vec<Id<H>>>> {
    if !history.allows_bitmap() {
        return Ok(None);
    }
    let midx = ctx.repo.config.boolean("core.multipackindex", true)?;
    let Ok(Some(index)) = fori_history::Bitmap::open(store, None, midx, true, true) else { return Ok(None) };
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    let mut bytes = Vec::new();
    for (roots, names) in [(haves, None), (wants, names)] {
        // Only what the second pass adds is wanted.
        result.clear();
        let (mut commits, mut others) = (Vec::new(), Vec::new());
        for &root in roots {
            let mut id = root;
            loop {
                let kind = match index.kind(&id) {
                    Some(kind) => kind,
                    None => store.header(&id)?.0,
                };
                match kind {
                    ObjectKind::Commit => commits.push(id),
                    ObjectKind::Tag => {
                        if seen.insert(id) {
                            result.push(id);
                            store.read(&id, &mut bytes)?;
                            id = Tag::<H>::parse(&bytes)?.target;
                            continue;
                        }
                    }
                    ObjectKind::Tree | ObjectKind::Blob => others.push(id),
                }
                break;
            }
        }
        let mut trees = Vec::new();
        let (covered, walked) = index.closure(&commits, store, &mut trees)?;
        result.extend(covered.into_iter().chain(walked).filter(|&id| seen.insert(id)));
        trees.extend(others);
        result.extend(walk(store, history, &trees, &mut seen, names, |_| Ok(true), Walk::Required)?);
    }
    Ok(Some(result))
}

fn bitmap_blobless<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    history: &mut History<'_, H>,
    wants: &[Id<H>],
    filter: &Filters,
) -> Result<Option<Vec<Id<H>>>> {
    let midx = ctx.repo.config.boolean("core.multipackindex", true)?;
    let Ok(Some(index)) = fori_history::Bitmap::open(store, None, midx, true, true) else { return Ok(None) };
    let mut commits = Vec::new();
    let mut others = Vec::new();
    for &id in wants {
        match index.kind(&id) {
            Some(ObjectKind::Commit) => commits.push(id),
            Some(_) => others.push(id),
            None => return Ok(None),
        }
    }
    if commits.is_empty() {
        return Ok(None);
    }
    let mut trees = Vec::new();
    let (mut covered, _) = index.closure(&commits, store, &mut trees)?;
    if !trees.is_empty() {
        return Ok(None);
    }
    if others.is_empty() {
        covered.retain(|id| index.kind(id) != Some(ObjectKind::Blob));
        return Ok(Some(covered));
    }
    // Keep explicit objects in the same walk order as the non-bitmap path.
    let mut seen = HashSet::new();
    let mut tip_blobs = HashSet::new();
    let mut explicit =
        walk(store, history, &others, &mut seen, None, |_| Ok(true), Walk::Filtered(filter, Some(&mut tip_blobs)))?;
    for id in &explicit {
        tip_blobs.remove(id);
    }
    covered.retain(|id| {
        // Git's type filter exempts wanted blob IDs already in the bitmap,
        // even if traversing an explicit tree did not select them again.
        if index.kind(id) == Some(ObjectKind::Blob) { tip_blobs.contains(id) } else { !seen.contains(id) }
    });
    explicit.extend(covered);
    Ok(Some(explicit))
}

pub(crate) fn closure<H: HashKind>(
    store: &ObjectStore<H>,
    history: &mut History<'_, H>,
    roots: &[Id<H>],
    seen: &mut HashSet<Id<H>>,
) -> Result<Vec<Id<H>>> {
    closure_with_hints(store, history, roots, seen, None)
}

pub(crate) fn filtered_closure<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    history: &mut History<'_, H>,
    roots: &[Id<H>],
    seen: &mut HashSet<Id<H>>,
    spec: &[u8],
) -> Result<Vec<Id<H>>> {
    let mut filter = Filters::default();
    filter.add(ctx, spec)?;
    walk(store, history, roots, seen, None, |_| Ok(true), Walk::Filtered(&filter, None))
}

pub(crate) fn closure_with_hints<H: HashKind>(
    store: &ObjectStore<H>,
    history: &mut History<'_, H>,
    roots: &[Id<H>],
    seen: &mut HashSet<Id<H>>,
    hints: Option<&mut Hints<H>>,
) -> Result<Vec<Id<H>>> {
    walk(store, history, roots, seen, hints, |_| Ok(true), Walk::Required)
}

// Standalone cruft may contain dangling links. Never use this traversal
// as a replacement proof when repack retires source packs.
pub(super) fn cruft_closure<H: HashKind>(
    store: &ObjectStore<H>,
    roots: &[Id<H>],
    fresh: &mut HashSet<Id<H>>,
) -> Result<Vec<Id<H>>> {
    let mut history = History::new(store, Default::default());
    walk(store, &mut history, roots, fresh, None, |id| store.contains(id), Walk::Have)
}

#[derive(Default)]
struct Protection<H: HashKind> {
    incoming: HashSet<Id<H>>,
    pending: HashSet<Id<H>>,
    candidates: Vec<(crate::prune_packed::Pack<H>, crate::prune_packed::Stamp)>,
}

// MIDX and in-memory lookups can keep winning after a successful receive.
// Reuse only an exact, still marked group, not a union of packs.
fn already_protected<H: HashKind>(
    packs: &[(crate::prune_packed::Pack<H>, crate::prune_packed::Stamp)],
    copies: &[Id<H>],
) -> Result<bool> {
    let mut sorted = None;
    'packs: for (pack, marker) in packs {
        if pack.catalog.count() != copies.len() {
            continue;
        }
        let ids = sorted.get_or_insert_with(|| {
            let mut ids = copies.to_vec();
            ids.sort_unstable();
            ids
        });
        for (row, &id) in ids.iter().enumerate() {
            if pack.catalog.id(row)? != id {
                continue 'packs;
            }
        }
        if !pack.source_unchanged() || !marker.matches(&pack.path.with_extension("promisor")) {
            return Err(Error::invalid("promisor source changed during selection"));
        }
        return Ok(true);
    }
    Ok(false)
}

// Keep both the argument order and a membership table for bulk index scans.
struct RootQueries<H: HashKind> {
    ids: Vec<Id<H>>,
    unique: HashSet<Id<H>>,
}

impl<H: HashKind> RootQueries<H> {
    fn new(roots: impl Iterator<Item = Id<H>>) -> Self {
        let mut unique = HashSet::new();
        let ids = roots.filter(|id| unique.insert(*id)).collect();
        Self { ids, unique }
    }

    fn visit(&self, index: &fori_odb::PackIndex<H>, mut hit: impl FnMut(Id<H>)) -> Result<()> {
        // Avoid a roots x packs scan for a long argument list.
        if self.ids.len() <= index.count() / 16 {
            for &id in &self.ids {
                if index.find(&id)?.is_some() {
                    hit(id);
                }
            }
        } else {
            for row in 0..index.count() {
                let id = index.id(row)?;
                if self.unique.contains(&id) {
                    hit(id);
                }
            }
        }
        Ok(())
    }
}

// Revision arguments are parsed first, then tag targets are peeled. Pending
// non-commits are emitted later in argument order, with tags before targets.
#[derive(Default)]
struct RootReads<H: HashKind> {
    parsed: Vec<Id<H>>,
    pending: Vec<(Id<H>, usize, bool)>,
}

struct Promotion {
    marked: bool,
    // (next pending tree, lookup rank); commit trees follow all pending trees.
    ranks: Vec<(usize, usize)>,
}

#[derive(Default)]
struct Owners {
    slots: Vec<usize>,
    skipped: Option<usize>,
}

#[derive(Default)]
struct Marks<H: HashKind> {
    initial: HashSet<Id<H>>,
    competing: HashMap<Id<H>, Owners>,
    repeat_budget: usize,
    promotions: Vec<Promotion>,
}

impl<H: HashKind> Marks<H> {
    fn set(&mut self, id: Id<H>, marked: bool) {
        self.competing.remove(&id);
        if marked {
            self.initial.insert(id);
        } else {
            self.initial.remove(&id);
        }
    }

    fn tree(&mut self, id: &Id<H>, phase: usize) -> bool {
        let Some(owners) = self.competing.get_mut(id) else { return self.initial.contains(id) };
        if let Some(previous) = owners.skipped {
            // Bound repeated scans of high-fanout duplicates, as in pending replay.
            let extra = owners.slots.len().saturating_sub(64);
            if previous == phase || extra > self.repeat_budget {
                return true;
            }
            self.repeat_budget -= extra;
        }
        let skip = owners
            .slots
            .iter()
            .map(|&slot| &self.promotions[slot])
            .max_by_key(|pack| {
                let end = pack.ranks.partition_point(|&(at, _)| at <= phase);
                pack.ranks[end - 1].1
            })
            .is_some_and(|pack| pack.marked);
        if skip {
            owners.skipped = Some(phase);
        } else {
            self.competing.remove(id);
        }
        skip
    }
}

// Git searches every packed source before any loose source. A lookup in
// an earlier store prevents promotion in all later stores, even on MIDX hits.
fn packed_roots<H: HashKind>(
    store: &ObjectStore<H>,
    reads: &RootReads<H>,
    dirs: &[&std::path::Path],
) -> Result<Vec<RootReads<H>>> {
    let queries = RootQueries::new(reads.parsed.iter().copied());
    let positions: HashMap<_, _> = dirs.iter().copied().enumerate().map(|(i, dir)| (dir, i)).collect();
    let mut owners = HashMap::new();
    let mut collect = || {
        owners.clear();
        store.visit_pack_indexes(|dir, index| {
            let &position = positions.get(dir).ok_or_else(|| Error::invalid("unknown pack directory"))?;
            queries.visit(index, |id| {
                owners.entry(id).or_insert(position);
            })
        })
    };
    if !collect()? && !collect()? {
        return Err(Error::invalid("pack directory changed during selection"));
    }
    let mut grouped: Vec<RootReads<H>> = dirs.iter().map(|_| RootReads::default()).collect();
    for id in &reads.parsed {
        if let Some(&position) = owners.get(id) {
            grouped[position].parsed.push(*id);
        }
    }
    for &(id, phase, tree) in &reads.pending {
        if let Some(&position) = owners.get(&id) {
            grouped[position].pending.push((id, phase, tree));
        }
    }
    Ok(grouped)
}

// Git parses revision arguments before testing tree and commit boundaries.
// A lookup outside the MIDX promotes its owner ahead of newer packs.
fn promote_roots<H: HashKind>(
    packs: &[crate::prune_packed::Pack<H>],
    markers: &[Option<crate::prune_packed::Stamp>],
    reads: &RootReads<H>,
    movable: &HashSet<Id<H>>,
    marked: &mut Marks<H>,
) -> Result<()> {
    let mut queries = RootQueries::new(reads.parsed.iter().copied().filter(|id| movable.contains(id)));
    if queries.ids.is_empty() {
        return Ok(());
    }
    let mut hits: HashMap<_, Vec<usize>> = HashMap::new();
    for (slot, pack) in packs.iter().enumerate() {
        queries.visit(&pack.catalog, |id| hits.entry(id).or_default().push(slot))?;
    }
    let mut rank = vec![0; packs.len()];
    for (position, root) in queries.ids.iter().enumerate() {
        if let Some(slots) = hits.get(root)
            && let Some(&slot) = slots.iter().max_by_key(|&&slot| rank[slot])
        {
            rank[slot] = position + 1;
        }
    }
    let mut order: Vec<_> = (0..packs.len()).filter(|&slot| rank[slot] != 0).collect();
    order.sort_unstable_by_key(|&slot| rank[slot]);
    for &slot in &order {
        let index = &packs[slot].catalog;
        for row in 0..index.count() {
            let id = index.id(row)?;
            if movable.contains(&id) {
                marked.set(id, markers[slot].is_some());
            }
        }
    }
    if reads.pending.is_empty()
        || !order.iter().any(|&i| markers[i].is_some())
        || !order.iter().any(|&i| markers[i].is_none())
    {
        return Ok(());
    }
    // Only duplicate rows shared by promoted packs of opposite marker
    // status can change. Keep one timeline per pack, not per object.
    let mut competing = HashMap::<_, Owners>::new();
    for &slot in &order {
        let index = &packs[slot].catalog;
        for row in 0..index.count() {
            let id = index.id(row)?;
            if movable.contains(&id) && marked.initial.contains(&id) != markers[slot].is_some() {
                competing.entry(id).or_default();
            }
        }
    }
    if competing.is_empty() {
        return Ok(());
    }
    let offset = marked.promotions.len();
    for (slot, marker) in markers.iter().enumerate() {
        marked.promotions.push(Promotion { marked: marker.is_some(), ranks: vec![(0, rank[slot])] });
    }
    for &slot in &order {
        let index = &packs[slot].catalog;
        for row in 0..index.count() {
            if let Some(owners) = competing.get_mut(&index.id(row)?) {
                owners.slots.push(offset + slot);
            }
        }
    }
    marked.competing.extend(competing);
    // A skipped tree can be retried after another pack is promoted.
    let mut repeat_budget = reads.pending.len().saturating_mul(64);
    marked.repeat_budget = marked.repeat_budget.saturating_add(repeat_budget);
    for (position, (root, phase, tree)) in reads.pending.iter().enumerate() {
        let Some(slots) = hits.get(root) else { continue };
        let first = queries.unique.remove(root);
        if !first {
            // Bound repeated probes over heavily duplicated packs. Keep the
            // previous decision if replay would require a quadratic scan.
            let Some(left) = repeat_budget.checked_sub(slots.len()) else { continue };
            repeat_budget = left;
        }
        let Some(&slot) = slots.iter().max_by_key(|&&slot| rank[slot]) else { continue };
        rank[slot] = reads.parsed.len() + position + 1;
        marked.promotions[offset + slot].ranks.push((*phase, rank[slot]));
        if !*tree || markers[slot].is_none() {
            hits.remove(root);
        }
    }
    Ok(())
}

// Best-effort exclusion uses physical membership, not the missing edges
// promised by a pack. A marker is meaningful even without remote config.
fn marked_members<H: HashKind>(
    store: &ObjectStore<H>,
    midx: bool,
    protection: &mut Protection<H>,
    reads: &RootReads<H>,
) -> Result<(Marks<H>, bool)> {
    use crate::prune_packed::{Stamp, midx_catalogs};
    let Protection { incoming, pending, candidates } = protection;
    let empty_tree = fori_core::hash_object(ObjectKind::Tree, b"")?;
    let mut marked = Marks::default();
    let mut skip_empty = false;
    // Apply the lowest priority copies first. A local pack beats any
    // alternate; within one directory the newest pack wins outside MIDX.
    let dirs: Vec<_> = store.dirs().collect();
    let mut grouped = None;
    for (position, &dir) in dirs.iter().enumerate().rev() {
        let mut packs = midx_catalogs::<H>(&dir.join("pack"))?;
        packs.sort_by_key(|pack| pack.seconds());
        // Two complete ordinary empty packs occupy both supported encodings.
        // There are no objects at risk: leave both peers untouched instead
        // of failing the primary receive or converting either to a promise.
        if !pending.is_empty() && Some(dir) == store.dirs().next() {
            let mut empty = packs.iter_mut().filter(|pack| {
                pack.catalog.count() == 0
                    && pack.path == dir.join("pack").join(format!("pack-{}.pack", pack.catalog.checksum()))
            });
            if let (Some(first), Some(second)) = (empty.next(), empty.next()) {
                first.verify()?;
                second.verify()?;
                skip_empty = true;
            }
        }
        let mut markers = Vec::with_capacity(packs.len());
        for pack in &mut packs {
            let marker = Stamp::get(&pack.path.with_extension("promisor"))?;
            markers.push(marker);
            if marker.is_some() {
                pack.verify_source()?;
                if pack.catalog.count() == 0 && Some(dir) == store.dirs().next() {
                    skip_empty = true;
                }
                // Any verified marked copy satisfies a duplicate request, even
                // when a different pack owns the lookup (e.g. after a retry).
                for row in 0..pack.catalog.count() {
                    let id = pack.catalog.id(row)?;
                    if !pending.is_empty() {
                        pending.remove(&id);
                    }
                    marked.set(id, true);
                }
            } else if !marked.initial.is_empty() || !marked.competing.is_empty() {
                for row in 0..pack.catalog.count() {
                    marked.set(pack.catalog.id(row)?, false);
                    if marked.initial.is_empty() && marked.competing.is_empty() {
                        break;
                    }
                }
            }
        }
        // Mixed directories may have a different owner for each duplicate.
        // Even byte-identical packs can have different marker files.
        // The primary MIDX also takes precedence over the incoming pack,
        // which is not indexed by it yet. Alternate indexes do not.
        let expand = !incoming.is_empty() && Some(dir) == store.dirs().next();
        let mut indexed = false;
        let ordinary = markers.iter().any(Option::is_none);
        let mixed = ordinary && markers.iter().any(Option::is_some);
        // Only a mixed alternate can need cross-directory routing. The
        // primary already searches its own packs, and receives pass no roots.
        if mixed && position != 0 && !reads.parsed.is_empty() && grouped.is_none() {
            grouped = Some(packed_roots(store, reads, &dirs)?);
        }
        let reads = grouped.as_ref().map_or(reads, |groups| &groups[position]);
        let promote = mixed && !reads.parsed.is_empty();
        // Only roots and possible marked rows need tracking. A large ordinary
        // MIDX must not require another in-memory copy of all its names.
        let mut movable = HashSet::new();
        if promote {
            movable.extend(reads.parsed.iter().copied());
            for (pack, marker) in packs.iter().zip(&markers) {
                if marker.is_some() {
                    pack.mark(&mut movable)?;
                }
            }
            movable.remove(&empty_tree);
        }
        if midx && (expand || mixed) && ordinary {
            let owners: HashMap<_, _> =
                packs.iter().zip(&markers).map(|(pack, marker)| (pack.path.as_path(), marker.is_some())).collect();
            let mut unknown = false;
            let members = store.visit_multi_pack_paths(dir, |id, path| match owners.get(path) {
                Some(true) => {
                    marked.set(id, true);
                    movable.remove(&id);
                }
                Some(false) => {
                    marked.set(id, false);
                    movable.remove(&id);
                    if expand {
                        incoming.remove(&id);
                        pending.remove(&id);
                    }
                }
                None => unknown = true,
            })?;
            indexed = expand && !members.is_empty();
            if unknown {
                return Err(Error::invalid("unknown promisor pack in multi-pack-index"));
            }
        }
        if promote {
            promote_roots(&packs, &markers, reads, &movable, &mut marked)?;
        }
        for (pack, marker) in packs.into_iter().zip(markers) {
            let unchanged = if marker.is_some() { pack.source_unchanged() } else { pack.unchanged() };
            if !unchanged || marker != Stamp::get(&pack.path.with_extension("promisor"))? {
                return Err(Error::invalid("promisor source changed during enumeration"));
            }
            if let Some(marker) = marker
                && (indexed || (expand && pack.catalog.find(&empty_tree)?.is_some()))
            {
                candidates.push((pack, marker));
            }
        }
    }
    // Git consults its in-memory empty tree before any physical source.
    // Let the walk reach it even through a marked or incoming copy.
    marked.set(empty_tree, false);
    incoming.remove(&empty_tree);
    pending.remove(&empty_tree);
    Ok((marked, skip_empty))
}

pub(super) fn local_dependencies<H: HashKind>(
    store: &ObjectStore<H>,
    incoming: impl Iterator<Item = Id<H>>,
    mut roots: Vec<Id<H>>,
    midx: bool,
    cut: &std::collections::BTreeSet<Id<H>>,
    fresh: &mut BTreeMap<Id<H>, ObjectKind>,
) -> Result<Option<Vec<Id<H>>>> {
    let incoming: HashSet<_> = incoming.collect();
    let pending = roots.iter().copied().filter(|id| incoming.contains(id)).collect();
    let mut protection = Protection { incoming, pending, candidates: Vec::new() };
    let (marked, skip_empty) = marked_members(store, midx, &mut protection, &RootReads::default())?;
    let Protection { incoming: mut seen, mut pending, candidates } = protection;
    // A local lookup can start Git's child even if every root is an
    // incoming tree. The virtual empty tree is handled by the walk.
    let mut copies = Vec::new();
    let mut tree_root = false;
    if !pending.is_empty() {
        let mut reader = store.reader();
        for id in &roots {
            if pending.remove(id) {
                match reader.stored_header(id)? {
                    (ObjectKind::Tree, _) => tree_root = true,
                    _ => copies.push(*id),
                }
            }
        }
    }
    roots.retain(|id| !seen.contains(id) && !marked.initial.contains(id));
    let mut boundary = fori_history::Overrides::default();
    for &id in cut {
        boundary.shallow(id);
    }
    let mut history = History::new(store, boundary);
    let mut endpoints = BTreeMap::new();
    let mode = Walk::BestEffort { marked, endpoints: Some(&mut endpoints) };
    copies.extend(walk(store, &mut history, &roots, &mut seen, None, |_| Ok(true), mode)?);
    if !endpoints.is_empty() {
        // A seen target was either in the incoming pack or already selected
        // by another root. Never emit the latter twice.
        for id in &copies {
            endpoints.remove(id);
        }
        let empty_tree = fori_core::hash_object(ObjectKind::Tree, b"")?;
        for (id, endpoint) in endpoints {
            if endpoint.kind != ObjectKind::Tree || id == empty_tree {
                if endpoint.fresh {
                    fresh.insert(id, endpoint.kind);
                }
                copies.push(id);
            }
        }
    }
    if !copies.is_empty() && already_protected(&candidates, &copies)? {
        return Ok(None);
    }
    // None skips publication. Some([]) installs one marked zero-row pack.
    Ok((!copies.is_empty() || (tree_root && !skip_empty)).then_some(copies))
}

struct Endpoint {
    kind: ObjectKind,
    fresh: bool,
}

enum Walk<'a, H: HashKind> {
    Required,
    Standalone { midx: bool },
    BestEffort { marked: Marks<H>, endpoints: Option<&'a mut BTreeMap<Id<H>, Endpoint>> },
    Filtered(&'a Filters, Option<&'a mut HashSet<Id<H>>>),
    Unpacked,
    Sparse,
    SparseHave,
    Have,
    Follow(&'a mut dyn FnMut(&[u8]) -> Result<()>),
    Boundary,
}
impl<H: HashKind> Walk<'_, H> {
    // A local dependency can lead back to an incoming object. Git emits the
    // parent itself (not its parents) and direct blobs of traversed trees.
    // Missing endpoints must be supplied by the verified pack, never expanded.
    fn endpoint(&mut self, reader: &mut fori_odb::Reader<'_, H>, id: Id<H>, expected: ObjectKind) -> Result<()> {
        use std::collections::btree_map::Entry;
        // Existing markers exclude roots, not endpoints of an unmarked root.
        let Self::BestEffort { endpoints: Some(endpoints), .. } = self else {
            return Ok(());
        };
        let actual = match endpoints.entry(id) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(match reader.stored_header(&id) {
                Ok((kind, _)) => Endpoint { kind, fresh: false },
                Err(e) if matches!(e.reason(), fori_core::Reason::Missing(_)) => {
                    Endpoint { kind: expected, fresh: true }
                }
                Err(e) => return Err(e),
            }),
        };
        if actual.kind != expected {
            return Err(Error::corrupt("object link type mismatch"));
        }
        Ok(())
    }

    // A peer's negative tip need not have a complete local closure. Do
    // not nominate an absent ancestor as a thin base, or suppress errors
    // if the same object is required by a positive traversal.
    fn unavailable(&self, error: &Error) -> bool {
        matches!(self, Self::Have | Self::SparseHave | Self::Boundary | Self::Follow(_))
            && matches!(error.reason(), fori_core::Reason::Missing(_))
    }
}

// Only descend where both sides have distinct trees at the same path.
// A subtree copied from an unchanged directory can therefore be sent again.
fn sparse_edges<H: HashKind>(store: &ObjectStore<H>, roots: Vec<Id<H>>, seen: &mut HashSet<Id<H>>) -> Result<()> {
    let mut stack = vec![roots];
    let mut reader = store.reader();
    let mut bytes = Vec::new();
    let mut visited = HashSet::new();
    while let Some(mut trees) = stack.pop() {
        trees.sort_unstable();
        trees.dedup();
        if !trees.iter().any(|id| seen.contains(id)) || trees.iter().all(|id| seen.contains(id)) {
            continue;
        }
        if !visited.insert(trees.clone()) {
            continue;
        }
        let mut children = std::collections::BTreeMap::new();
        for tree in trees {
            let excluded = seen.contains(&tree);
            match reader.read(&tree, &mut bytes) {
                Ok(ObjectKind::Tree) => (),
                Ok(_) => return Err(Error::corrupt("expected tree")),
                Err(err) if excluded && Walk::<H>::Have.unavailable(&err) => continue,
                Err(err) => return Err(err),
            }
            for entry in fori_diff::TreeIter::<H>::new(&bytes) {
                let entry = entry?;
                if entry.item.mode == 0o040000 {
                    children.entry(entry.name.to_vec()).or_insert_with(Vec::new).push(entry.item.id);
                }
                if excluded && entry.item.mode != 0o160000 {
                    seen.insert(entry.item.id);
                }
            }
        }
        stack.extend(children.into_values());
    }
    Ok(())
}

fn walk<H: HashKind>(
    store: &ObjectStore<H>,
    history: &mut History<'_, H>,
    roots: &[Id<H>],
    seen: &mut HashSet<Id<H>>,
    mut names: Option<&mut Hints<H>>,
    include: impl Fn(&Id<H>) -> Result<bool>,
    mut mode: Walk<'_, H>,
) -> Result<Vec<Id<H>>> {
    let filter = match mode {
        Walk::Filtered(f, _) => Some(f),
        _ => None,
    };
    let sparse = filter.is_some_and(Filters::sparse);
    let blobless = filter.is_some_and(Filters::blobless);
    let paths = sparse || matches!(mode, Walk::Follow(_));
    let mut explicit = HashSet::new();
    let mut direct_blobs = HashSet::new();
    let mut result = Vec::new();
    let mut trees = VecDeque::new();
    let mut commits = Vec::new();
    let mut bytes = Vec::new();
    let mut reader = store.reader();
    let mut reads =
        matches!(mode, Walk::Standalone { .. }).then(|| RootReads { parsed: roots.to_vec(), pending: Vec::new() });
    for &root in roots {
        let mut id = root;
        while !seen.contains(&id) {
            let kind = reader.header(&id)?.0;
            if let Some(reads) = &mut reads {
                if id != root {
                    reads.parsed.push(id);
                }
                if kind != ObjectKind::Commit {
                    reads.pending.push((id, trees.len() + 1, kind == ObjectKind::Tree));
                }
            }
            match kind {
                ObjectKind::Commit => {
                    if filter.is_some_and(|f| !f.accepts(ObjectKind::Commit, 0)) {
                        explicit.insert(id);
                    }
                    commits.push(history.position(id)?);
                    break;
                }
                ObjectKind::Tree => {
                    trees.push_back((id, 0, None, Vec::new()));
                    break;
                }
                ObjectKind::Blob => {
                    if blobless {
                        direct_blobs.insert(id);
                        trees.push_back((id, 0, None, Vec::new()));
                    } else if seen.insert(id) && include(&id)? {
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
                    let tag = Tag::<H>::parse(&bytes)?;
                    id = tag.target;
                    if seen.contains(&id) {
                        mode.endpoint(&mut reader, id, tag.kind)?;
                    }
                }
            }
        }
    }
    if let (Walk::Standalone { midx }, Some(mut reads)) = (&mode, reads) {
        // The inclusion callback looks up the tip before pending objects.
        // Multiple tips need revision order, not argument or stack order.
        if let [tip] = commits.as_slice() {
            reads.pending.insert(0, (history.id(*tip)?, 0, false));
        }
        let (marked, _) = marked_members(store, *midx, &mut Protection::default(), &reads)?;
        mode = Walk::BestEffort { marked, endpoints: None };
    }
    let negative = matches!(mode, Walk::Sparse).then(|| std::mem::take(seen));
    let mut boundary = Vec::new();
    while let Some(pos) = commits.pop() {
        let id = history.id(pos)?;
        if !seen.insert(id) {
            mode.endpoint(&mut reader, id, ObjectKind::Commit)?;
            continue;
        }
        let commit = match history.get(pos) {
            Err(error) if mode.unavailable(&error) => {
                seen.remove(&id);
                continue;
            }
            result => result?,
        };
        if negative.as_ref().is_some_and(|have| have.contains(&id)) {
            seen.insert(commit.tree);
            boundary.push(commit.tree);
            continue;
        }
        if matches!(mode, Walk::SparseHave) {
            commits.extend(commit.parents.iter().copied());
            continue;
        }
        let show = include(&id)?;
        if show && (explicit.contains(&id) || filter.is_none_or(|f| f.accepts(ObjectKind::Commit, 0))) {
            result.push(id);
        }
        // --unpacked skips a packed commit's tree, but not its parents.
        // --incremental filters the output without pruning the walk.
        if show || !matches!(mode, Walk::Unpacked) {
            trees.push_back((commit.tree, 0, Some(0usize), Vec::new()));
        }
        // Git's commit inclusion callback gates parent expansion, not the
        // commit itself or its tree. The tree callback gates the whole subtree.
        if !matches!(mode, Walk::Boundary)
            && !matches!(&mode, Walk::BestEffort { marked, .. } if marked.initial.contains(&id))
        {
            commits.extend(commit.parents.iter().copied());
        }
    }
    if !boundary.is_empty() {
        boundary.extend(trees.iter().map(|row| row.0));
        sparse_edges(store, boundary, seen)?;
    }
    if names.is_none() && direct_blobs.is_empty() {
        trees.make_contiguous().reverse();
    }
    // Breadth first for depth filters: the shortest path to a shared tree
    // determines membership. Sparse patterns must consider each path.
    let mut sparse_trees = HashMap::<Id<H>, HashSet<Vec<u8>>>::new();
    let first_path = filter.is_some_and(Filters::first_path);
    let mut children = Vec::new();
    let mut runs = fori_diff::TreeRuns::default();
    let reuse = filter.is_none()
        && !paths
        && direct_blobs.is_empty()
        && !matches!(mode, Walk::BestEffort { endpoints: Some(_), .. })
        && names.as_ref().is_none_or(|hints| hints.paths.is_none());
    let mut phase = 0;
    while let Some((tree, prefix, depth, mut path)) = trees.pop_front() {
        if depth.is_none() && direct_blobs.contains(&tree) {
            if seen.insert(tree) && include(&tree)? {
                result.push(tree);
            }
            continue;
        }
        let visible = depth.is_none_or(|level| filter.is_none_or(|f| f.within(level)));
        if !visible && !first_path {
            continue;
        }
        if let Walk::BestEffort { marked, endpoints } = &mut mode {
            // Unfiltered trees are visited depth first. Descendants inherit
            // the lookup order at the point their pending root was emitted.
            if endpoints.is_none() {
                match depth {
                    None => phase += 1,
                    Some(0) => phase = usize::MAX,
                    _ => (),
                }
            }
            if marked.tree(&tree, phase) {
                if endpoints.is_some() {
                    seen.insert(tree);
                }
                continue;
            }
        }
        let first = seen.insert(tree);
        if !first && !sparse_trees.contains_key(&tree) {
            continue;
        }
        if sparse && !sparse_trees.entry(tree).or_default().insert(path.clone()) {
            continue;
        }
        // Depth zero identifies a commit root in the standalone replay.
        let next = if matches!(mode, Walk::BestEffort { endpoints: None, .. }) {
            depth.unwrap_or(0) + 1
        } else {
            depth.map_or(0, |d| d + 1)
        };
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
        if first
            && visible
            && include(&tree)?
            && (depth.is_none() || filter.is_none_or(|f| f.accepts(ObjectKind::Tree, 0)))
        {
            result.push(tree);
            if let Some(hints) = &mut names
                && (prefix != 0 || hints.paths.is_some())
            {
                hints.names.insert(tree, prefix);
            }
        }
        let omit_children = filter.is_some_and(|f| !f.within(next));
        if omit_children && !first_path {
            continue;
        }
        let base = path.len();
        let mut edge = |entry: fori_diff::TreeEntry<'_, H>| -> Result<bool> {
            let item = entry.item;
            if paths {
                path.truncate(base);
                path.extend_from_slice(entry.name);
            }
            match item.mode {
                0o040000 => {
                    if reuse && seen.contains(&item.id) {
                        return Ok(true);
                    }
                    let hash = match &mut names {
                        Some(hints) => hints.child(prefix, entry.name, true)?,
                        None => 0,
                    };
                    if paths {
                        path.push(b'/');
                    }
                    let child = (item.id, hash, Some(next), path.clone());
                    if first_path {
                        children.push(child);
                    } else if filter.is_some() && direct_blobs.is_empty() {
                        trees.push_back(child);
                    } else {
                        trees.push_front(child);
                    }
                }
                0o160000 => return Ok(true),
                _ if omit_children => {
                    seen.insert(item.id);
                }
                // Git filters a later direct blob want if an earlier tree
                // has already marked that blob as an indirect object.
                _ if direct_blobs.contains(&item.id) => {
                    seen.insert(item.id);
                }
                _ if seen.contains(&item.id) => {
                    mode.endpoint(&mut reader, item.id, ObjectKind::Blob)?;
                    return Ok(true);
                }
                _ if include(&item.id)? => {
                    if let Some(f) = filter {
                        if !f.accepts(ObjectKind::Blob, 0) || !f.matches(&path) {
                            return Ok(false);
                        }
                        if f.needs_size() {
                            match reader.header(&item.id) {
                                Ok((_, size)) if !f.accepts(ObjectKind::Blob, size) => return Ok(false),
                                // Leave absent objects to the selected --missing policy.
                                Err(e) if !matches!(e.reason(), fori_core::Reason::Missing(_)) => return Err(e),
                                _ => (),
                            }
                        }
                    }
                    if matches!(mode, Walk::BestEffort { .. }) {
                        match reader.stored_header(&item.id) {
                            Ok((ObjectKind::Blob, _)) => (),
                            Ok(_) => return Err(Error::corrupt("expected blob")),
                            Err(e) if matches!(e.reason(), fori_core::Reason::Missing(_)) => return Ok(false),
                            Err(e) => return Err(e),
                        }
                    }
                    if let Walk::Follow(check) = &mut mode {
                        check(&path)?;
                    }
                    seen.insert(item.id);
                    result.push(item.id);
                    if let Some(hints) = &mut names {
                        let group = hints.child(prefix, entry.name, false)?;
                        hints.names.insert(item.id, group);
                    }
                    return Ok(true);
                }
                _ => (),
            }
            Ok(false)
        };
        if reuse {
            runs.scan(&bytes, edge)?;
        } else {
            for row in fori_diff::TreeIter::<H>::new(&bytes) {
                edge(row?)?;
            }
        }
        for child in children.drain(..).rev() {
            trees.push_front(child);
        }
    }
    runs.trace("pack-objects");
    if let Walk::Filtered(_, Some(wanted)) = mode {
        *wanted = direct_blobs;
    }
    Ok(result)
}
