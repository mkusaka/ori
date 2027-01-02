//! Housekeeping. Resolve settings and prepare replacements before
//! advertising a PID; a competing collector must not inherit our cleanup.
use crate::deletion::{MAX_TEMPORARY_BYTES, TemporaryKind};
use crate::effects::hooks::{Hook, Outcome};
use crate::maintenance::{GcTask, background, report};
use crate::prune_packed::{Stamp, catalogs, restore_aside};
use crate::{Context, ExitStatus, commit_graph, maintenance, prune, repack};
use fori_core::{Error, FileMode, Format, HashKind, Lock, Result, Sha1, Sha256};
use rustix::io::Errno;
use rustix::process::{Pid, test_kill_process};
use std::ffi::OsString;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) struct Options {
    auto: bool,
    pack_refs: bool,
    keep_largest: Option<bool>,
    quiet: bool,
    aggressive: bool,
    cruft: bool,
    cruft_limit: u64,
    archive: Option<PathBuf>,
    detach: bool,
    expiry: u64,
    expire_logs: bool,
}

pub(super) fn number(ctx: &Context<'_>, key: &str, default: i32) -> Result<i32> {
    i32::try_from(ctx.repo.config.integer(key, i64::from(default))?)
        .map_err(|_| Error::invalid(format!("invalid {key}")))
}

fn size(ctx: &Context<'_>, key: &str) -> Result<u64> {
    match ctx.repo.config.raw(key) {
        None => Ok(0),
        Some(Some(value)) => fori_repo::config_unsigned(value),
        Some(None) => Err(Error::invalid(format!("missing value for {key}"))),
    }
}

fn check_cruft_tuning(ctx: &Context<'_>, active: bool) -> Result<()> {
    let cfg = &ctx.repo.config;
    // Repack reads every string, but pack-objects parses only the last value
    // and only when writing cruft. A missing value fails even if overridden.
    for (_, key, value) in cfg.entries() {
        if value.is_none()
            && matches!(
                key,
                b"repack.cruftwindow" | b"repack.cruftdepth" | b"repack.cruftthreads" | b"repack.cruftwindowmemory"
            )
        {
            return Err(Error::invalid(format!("missing value for {}", String::from_utf8_lossy(key))));
        }
    }
    if !active {
        return Ok(());
    }
    for key in ["repack.cruftwindow", "repack.cruftdepth", "repack.cruftthreads"] {
        if let Some(raw) = cfg.get(key) {
            // The native repack writer accepts decimal counts. Never interpret
            // an octal Git setting as a different decimal value.
            let value = number(ctx, key, 0)?;
            let decimal = crate::revision::number(raw).map_err(|_| Error::unsupported(format!("non-decimal {key}")))?;
            if usize::try_from(value).ok() != Some(decimal) || (key == "repack.cruftdepth" && value > 4095) {
                return Err(Error::unsupported(format!("{key} range")));
            }
        }
    }
    i64::try_from(size(ctx, "repack.cruftwindowmemory")?)
        .map_err(|_| Error::unsupported("cruft window memory range"))?;
    Ok(())
}

// Git prepares these repository settings on object access. Our fast paths can
// retire objects or log entries without opening the corresponding reader.
pub(super) fn check_settings(ctx: &Context<'_>) -> Result<()> {
    let cfg = &ctx.repo.config;
    for key in [
        "feature.manyfiles",
        "feature.experimental",
        "core.commitgraph",
        "commitgraph.readchangedpaths",
        "gc.writecommitgraph",
        "fetch.writecommitgraph",
        "pack.usesparse",
        "pack.usepathwalk",
        "core.multipackindex",
        "index.sparse",
        "index.skiphash",
        "pack.readreverseindex",
        "pack.usebitmapboundarytraversal",
        "core.usereplacerefs",
    ] {
        cfg.boolean(key, false)?;
    }
    for key in
        ["commitgraph.generationversion", "commitgraph.changedpathsversion", "index.version", "core.maxtreedepth"]
    {
        number(ctx, key, 0)?;
    }
    // Keep this probe silent: an idle maintenance task may never use the settings.
    for key in ["core.untrackedcache", "fetch.negotiationalgorithm"] {
        if cfg.raw(key) == Some(None) {
            return Err(Error::invalid(format!("missing value for {key}")));
        }
    }
    crate::transfer::negotiate::Algorithm::parse(ctx)?;
    for key in ["core.deltabasecachelimit", "core.packedgitwindowsize", "core.packedgitlimit"] {
        size(ctx, key)?;
    }
    Ok(())
}

// Git reads these defaults even for unrelated maintenance tasks and before GC overrides.
pub(super) fn defaults(ctx: &Context<'_>) -> Result<Options> {
    let cfg = &ctx.repo.config;
    let pack_refs = match cfg.get("gc.packrefs") {
        Some(b"notbare") => ctx.repo.layout.worktree.is_some(),
        _ => cfg.boolean("gc.packrefs", true)?,
    };
    let expire_logs = crate::reflog::expire::gc_enabled(ctx)?;
    number(ctx, "gc.aggressivewindow", 250)?;
    number(ctx, "gc.aggressivedepth", 50)?;
    let detach = cfg.boolean("gc.autodetach", true)?;
    let cruft = cfg.boolean("gc.cruftpacks", true)?;
    let cruft_limit = size(ctx, "gc.maxcruftsize")?;
    // Only the literal "now" opts into an immediate cutoff in configuration.
    for key in ["gc.pruneexpire", "gc.worktreepruneexpire", "gc.logexpiry"] {
        let Some(value) = ctx.repo.config.raw(key) else { continue };
        let invalid = || Error::invalid(format!("invalid {key}"));
        let value = value.ok_or_else(invalid)?;
        if value == b"now" {
            continue;
        }
        // Compare against the same approximate-date clock used to resolve this value.
        let now = prune::relative_now()?;
        let cutoff = prune::collection_cutoff_at(value, || Ok(now))?;
        if value == b"false" || cutoff >= now {
            return Err(invalid());
        }
    }
    Ok(Options {
        auto: false,
        pack_refs,
        keep_largest: None,
        quiet: false,
        aggressive: false,
        cruft,
        cruft_limit,
        archive: None,
        detach,
        expiry: 0,
        expire_logs,
    })
}

pub(super) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    start(ctx, args, None)
}

pub(super) fn maintenance(ctx: &mut Context<'_>, invocation: crate::maintenance::Invocation) -> Result<ExitStatus> {
    start(ctx, &[], Some(invocation))
}

fn start(
    ctx: &mut Context<'_>,
    args: &[OsString],
    invocation: Option<crate::maintenance::Invocation>,
) -> Result<ExitStatus> {
    let (child, args) = background::enter(args)?;
    let cfg = &ctx.repo.config;
    let mut date = cfg.get("gc.pruneexpire").unwrap_or(b"2.weeks.ago");
    let mut opts = defaults(ctx)?;
    let mut detach = None;
    let mut arguments = args.iter();
    while let Some(arg) = arguments.next() {
        match arg.as_bytes() {
            b"--" if arguments.len() == 0 => (),
            b"--quiet" | b"-q" => opts.quiet = true,
            b"--no-quiet" => opts.quiet = false,
            b"--auto" => opts.auto = true,
            b"--no-auto" => opts.auto = false,
            b"--keep-largest-pack" | b"--no-keep-largest-pack" => {
                opts.keep_largest = Some(arg == "--keep-largest-pack")
            }
            b"--detach" => detach = Some(true),
            b"--no-detach" => detach = Some(false),
            b"--aggressive" => opts.aggressive = true,
            b"--no-aggressive" => opts.aggressive = false,
            b"--cruft" => opts.cruft = true,
            raw if raw == b"--max-cruft-size" || raw.starts_with(b"--max-cruft-size=") => {
                let value = raw.strip_prefix(b"--max-cruft-size=").or_else(|| arguments.next().map(|v| v.as_bytes()));
                let Some(size) = repack::pack_size(value) else { return Ok(ExitStatus::Usage) };
                opts.cruft_limit = size;
            }
            b"--no-cruft" => opts.cruft = false,
            raw if let Some(prefix) = raw.strip_prefix(b"--expire-to=") => {
                let path = ctx.cwd.join(std::ffi::OsStr::from_bytes(prefix));
                let dir = path
                    .parent()
                    .filter(|_| path.file_name().is_some_and(|n| n == "pack"))
                    .ok_or_else(|| Error::unsupported("gc archive prefix other than pack"))?;
                let dir = dir.canonicalize().map_err(|e| Error::io("open gc archive", dir, e))?;
                if !dir.is_dir() {
                    return Err(Error::invalid("gc archive is not a directory"));
                }
                opts.archive = Some(dir);
            }
            b"--prune" => date = cfg.get("gc.pruneexpire").unwrap_or(b"2.weeks.ago"),
            b"--no-prune" => date = b"never",
            raw if let Some(value) = raw.strip_prefix(b"--prune=") => date = value,
            b"--force"
            | b"--no-force"
            | b"--skip-foreground-tasks"
            | b"--no-skip-foreground-tasks"
            | b"--expire-to" => return Err(Error::unsupported("gc option")),
            raw if raw.starts_with(b"--") => {
                let _ = report(format_args!(
                    "error: unknown option `{}'\nusage: git gc [<options>]",
                    arg.to_string_lossy().trim_start_matches('-')
                ));
                return Ok(ExitStatus::Usage);
            }
            _ => return Err(Error::unsupported("gc option")),
        }
    }
    opts.cruft_limit = repack::pack_limit(opts.cruft_limit);
    opts.expiry = prune::collection_cutoff(date)?;
    opts.detach = detach.unwrap_or(opts.auto && opts.detach);
    if let Some(task) = invocation {
        opts.auto = task.auto;
        opts.quiet = task.quiet;
        opts.detach = false;
    } else if !child && opts.detach {
        if opts.auto
            && match ctx.repo.layout.format {
                Format::Sha1 => automatic::<Sha1>(ctx)?.is_none(),
                Format::Sha256 => automatic::<Sha256>(ctx)?.is_none(),
            }
        {
            return Ok(ExitStatus::Success);
        }
        return background::spawn(ctx, "gc", args);
    }
    match ctx.repo.layout.format {
        Format::Sha1 => collect::<Sha1>(ctx, opts, invocation),
        Format::Sha256 => collect::<Sha256>(ctx, opts, invocation),
    }
}

// Git's approximate loose count samples one fanout and rounds the threshold
// up to the next multiple of 256. Kept packs don't count toward a full GC.
pub(super) fn automatic<H: HashKind>(ctx: &Context<'_>) -> Result<Option<bool>> {
    let root = &ctx.repo.layout.objects_dir;
    let threshold = usize::try_from(number(ctx, "gc.auto", 6700)?).unwrap_or(0);
    let limit = usize::try_from(number(ctx, "gc.autopacklimit", 50)?).unwrap_or(0);
    if threshold == 0 {
        return Ok(None);
    }
    if limit > 0 {
        check_settings(ctx)?;
    }
    let loose = too_many_loose::<H>(root, threshold);
    let dir = root.join("pack");
    let mut packs = if loose {
        catalogs::<H>(&dir)?
    } else {
        if limit == 0 {
            return Ok(None);
        }
        // Even counting orphan and kept indexes, can we exceed the limit?
        // This bound can only skip work, never authorize a collection.
        let indexes = crate::prune_packed::index_names(&dir)?.collect::<Result<Vec<_>>>()?;
        if indexes.len() <= limit {
            return Ok(None);
        }
        crate::prune_packed::listed_catalogs::<H>(indexes)?
    };
    if limit > 0 && packs.iter().filter(|p| !p.path.with_extension("keep").exists()).nth(limit).is_some() {
        return Ok(Some(true));
    }
    if !loose {
        return Ok(None);
    }
    // Incremental GC cannot remove loose copies protected by cruft ages.
    packs.retain(|p| p.path.with_extension("mtimes").exists());
    Ok((packs.is_empty() || sampled::<H>(root, threshold, &packs)).then_some(false))
}

pub(super) fn too_many_loose<H: HashKind>(root: &Path, threshold: usize) -> bool {
    sampled::<H>(root, threshold, &[])
}

fn sampled<H: HashKind>(root: &Path, threshold: usize, cruft: &[crate::prune_packed::Pack<H>]) -> bool {
    let mut hex = [0; 64];
    hex[..2].copy_from_slice(b"17");
    fs::read_dir(root.join("17")).is_ok_and(|entries| {
        entries
            .flatten()
            .filter(|e| {
                let name = e.file_name();
                let raw = name.as_bytes();
                if raw.len() + 2 != 2 * H::LEN || !raw.iter().all(u8::is_ascii_hexdigit) {
                    return false;
                }
                if cruft.is_empty() {
                    return true;
                }
                hex[2..2 * H::LEN].copy_from_slice(raw);
                !fori_core::Id::from_hex(&hex[..2 * H::LEN])
                    .is_some_and(|id| cruft.iter().any(|p| p.catalog.find(&id).is_ok_and(|row| row.is_some())))
            })
            .nth(threshold.div_ceil(256))
            .is_some()
    })
}

fn collect<H: HashKind>(
    ctx: &mut Context<'_>,
    opts: Options,
    invocation: Option<crate::maintenance::Invocation>,
) -> Result<ExitStatus> {
    let cfg = &ctx.repo.config;
    let full = if opts.auto {
        let Some(full) = automatic::<H>(ctx)? else {
            let Some(run) = invocation else { return Ok(ExitStatus::Success) };
            return match run.companion {
                Some(GcTask::Graph { threshold, .. }) => write_graph(ctx, threshold, opts.auto, invocation),
                Some(GcTask::Foreground { tasks, .. }) => {
                    let tasks: Vec<_> = tasks.into_iter().flatten().map(|(task, _)| task).collect();
                    maintenance::group::<H>(ctx, run, &tasks)
                }
                None => Ok(ExitStatus::Success),
            };
        };
        full
    } else {
        true
    };
    if let Err(err) = check_settings(ctx) {
        if invocation.is_none() {
            return Err(err);
        }
        let _ = report(format_args!("error: task 'gc' failed: {err}"));
        return Ok(ExitStatus::Failure);
    }
    let common = &ctx.repo.layout.common_dir;
    repack::warn_pins(&ctx.repo.layout.objects_dir);
    let path = common.join("gc.pid");
    let host = fori_repo::hostname().ok_or_else(|| Error::invalid("missing hostname"))?;
    let log = ctx.repo.layout.git_dir.join("gc.log");
    let old_log = Stamp::get(&log)?;
    if opts.detach {
        let cutoff = prune::collection_cutoff(cfg.get("gc.logexpiry").unwrap_or(b"1.day.ago"))?;
        if let Some(stamp) = old_log
            && stamp.len > 0
            && stamp.seconds() >= 0
            && stamp.seconds() as u64 >= cutoff
        {
            let base = ctx.repo.layout.worktree.as_deref().unwrap_or(&ctx.repo.layout.git_dir);
            report_previous(&log, base, stamp)?;
            return Ok(ExitStatus::Success);
        }
    }
    // Validate PID metadata now, but maintenance only needs the PID for background GC.
    if let Some(busy) = active(&path, host.as_bytes())?
        && invocation.is_none()
    {
        return if opts.auto { Ok(ExitStatus::Success) } else { Err(busy) };
    }
    finish_collection::<H>(ctx, opts, invocation, full, host, log, old_log)
}

fn report_previous(log: &Path, base: &Path, stamp: Stamp) -> Result<()> {
    let mut file = open_state(log, stamp)?;
    // Git's warning buffer includes the prefix and the final newline. Only
    // read the part that can be displayed, even for a very large gc.log.
    let mut buf = [0; 4096];
    let header = format!(
        "warning: The last gc run reported the following. Please correct the root cause\nand remove {}\nAutomatic cleanup will not be performed until the file is removed.\n\n",
        log.strip_prefix(base).unwrap_or(log).display()
    );
    let start = header.len().min(buf.len() - 1);
    buf[..start].copy_from_slice(&header.as_bytes()[..start]);
    let end = start + stamp.len.min((buf.len() - 1 - start) as u64) as usize;
    file.read_exact(&mut buf[start..end]).map_err(|e| Error::io("read gc log", log, e))?;
    let end = buf[..end].iter().position(|&c| c == 0).unwrap_or(end);
    for c in &mut buf[..end] {
        if c.is_ascii_control() && !matches!(*c, b'\n' | b'\t') {
            *c = b'?';
        }
    }
    buf[end] = b'\n';
    // Stderr may block while another collector rewrites or retires the log.
    let check = || {
        if Stamp::get(log)? != Some(stamp) {
            return Err(Error::invalid("gc.log changed while reporting previous collection"));
        }
        Ok(())
    };
    check()?;
    std::io::stderr().lock().write_all(&buf[..=end]).map_err(|e| Error::io("report gc log", log, e))?;
    check()
}

fn write_graph(
    ctx: &Context<'_>,
    threshold: usize,
    auto: bool,
    run: Option<crate::maintenance::Invocation>,
) -> Result<ExitStatus> {
    crate::maintenance::GraphTask { threshold, auto, run }.write(ctx).map_err(|err| {
        // After acquiring the group lock, hooks or foreground tasks may already have run.
        if run.is_none() && matches!(err.reason(), fori_core::Reason::Unsupported(_)) {
            commit_graph::changed_graph()
        } else {
            err
        }
    })
}

pub(super) fn worktrees(ctx: &Context<'_>, auto: bool) -> Result<Option<u64>> {
    let cfg = &ctx.repo.config;
    let mut limit = if auto { number(ctx, "maintenance.worktree-prune.auto", 1)? } else { 1 };
    if limit == 0 {
        return Ok(None);
    }
    let directory = ctx.repo.layout.common_dir.join("worktrees");
    match directory.symlink_metadata() {
        Ok(meta) if meta.is_dir() => (),
        Ok(_) => return Err(Error::invalid("unsafe worktrees directory")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && limit < 0 => (),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::io("inspect worktrees", &directory, e)),
    }
    let raw = cfg.get("gc.worktreepruneexpire").unwrap_or(b"3.months.ago");
    let expiry = prune::collection_cutoff(raw)?;
    if limit < 0 {
        return Ok(Some(expiry));
    }
    if !auto && expiry == 0 {
        return Ok(None);
    }
    // Count candidates, not just valid registrations. This never authorizes
    // deletion: the worktree driver rechecks ownership, age and locks.
    let inspect = |e| Error::io("list worktrees", &directory, e);
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(inspect(e)),
    };
    for entry in entries {
        let entry = entry.map_err(inspect)?;
        let dir = entry.path();
        if dir == ctx.repo.layout.git_dir {
            continue;
        }
        let kind = entry.file_type().map_err(inspect)?;
        let due = if kind.is_dir() { worktree_due(&dir, expiry, auto)? } else { auto && kind.is_file() };
        if due {
            limit -= 1;
            if limit == 0 {
                return Ok(Some(expiry));
            }
        }
    }
    Ok(None)
}

fn worktree_due(dir: &Path, expiry: u64, auto: bool) -> Result<bool> {
    let lock = dir.join("locked");
    match lock.symlink_metadata() {
        Ok(_) => return Ok(false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(e) => return Err(Error::io("inspect worktree lock", lock, e)),
    }
    let path = dir.join("gitdir");
    let Some(stamp) = Stamp::get(&path)? else { return Ok(auto) };
    if stamp.len >= 1024 * 1024 {
        return Err(Error::corrupt("invalid worktree metadata"));
    }
    let mut bytes = Vec::new();
    open_state(&path, stamp)?.take(stamp.len).read_to_end(&mut bytes).map_err(|e| Error::io("read", &path, e))?;
    if bytes.contains(&0) || !stamp.matches(&path) {
        return Err(Error::invalid("invalid or changed worktree metadata"));
    }
    let link = bytes.trim_ascii_end();
    if link.is_empty() {
        return Ok(auto);
    }
    let file = dir.join(std::ffi::OsStr::from_bytes(link));
    Ok(file
        .symlink_metadata()
        .is_err_and(|e| matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory))
        && Stamp::get(&dir.join("index"))?.is_none_or(|s| s.older_than_or_equal(expiry)))
}

pub(super) fn prune_worktrees(ctx: &mut Context<'_>, expiry: u64) -> Result<ExitStatus> {
    // Recheck registrations at the planned boundary, not a later clock after repacking.
    let date = match expiry {
        u64::MAX => OsString::from("now"),
        0 => OsString::from("never"),
        _ => format!("@{expiry} +0000").into(),
    };
    let args = ["prune".into(), "--expire".into(), date];
    fori_core::trace::builtin("worktree", &args);
    crate::worktree::run(ctx, &args)
}

pub(super) struct Temporary {
    path: PathBuf,
    stamp: Stamp,
    contents: Option<(StagingTree, usize)>,
}

// A write inside an existing fanout does not change the staging root's mtime.
// Bound the entire plan and the number of descriptors held during descent.
const STAGING_ENTRIES: usize = 32_768;
type StagingTree = std::collections::BTreeMap<OsString, Staged>;

#[derive(PartialEq, Eq)]
struct Staged {
    stamp: Stamp,
    children: Option<StagingTree>,
}

impl Staged {
    fn open(parent: impl std::os::fd::AsFd, name: &std::ffi::OsStr) -> rustix::io::Result<fs::File> {
        use rustix::fs::{Mode, OFlags, openat};
        let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::DIRECTORY | OFlags::NOFOLLOW;
        Ok(openat(parent, name, flags, Mode::empty())?.into())
    }

    fn inspect(dir: &fs::File, remaining: &mut usize) -> std::io::Result<Option<StagingTree>> {
        match Self::capture(dir, 0, remaining) {
            Ok(tree) => Ok(Some(tree)),
            Err(Errno::BUSY | Errno::NOENT | Errno::NOTDIR | Errno::LOOP | Errno::XDEV | Errno::TOOBIG) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn capture(dir: &fs::File, depth: usize, remaining: &mut usize) -> rustix::io::Result<StagingTree> {
        use rustix::fs::{AtFlags, Dir, FileType, fstat, statat};
        let mut tree = StagingTree::new();
        let root = fstat(dir)?;
        for entry in Dir::read_from(dir)? {
            let entry = entry?;
            let name = entry.file_name().to_bytes();
            if matches!(name, b"." | b"..") {
                continue;
            }
            *remaining = remaining.checked_sub(1).ok_or(Errno::TOOBIG)?;
            let name = std::ffi::OsStr::from_bytes(name);
            let stat = statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
            let stamp = Stamp::from_stat(&stat);
            if stat.st_dev != root.st_dev {
                return Err(Errno::XDEV);
            }
            let children = match FileType::from_raw_mode(stat.st_mode) {
                FileType::Directory if depth < 16 => {
                    let child = Self::open(dir, name)?;
                    if Stamp::from_stat(&fstat(&child)?) != stamp {
                        return Err(Errno::BUSY);
                    }
                    Some(Self::capture(&child, depth + 1, remaining)?)
                }
                FileType::RegularFile | FileType::Symlink if stat.st_nlink == 1 => None,
                _ => return Err(Errno::BUSY),
            };
            tree.insert(name.to_owned(), Self { stamp, children });
        }
        if Stamp::from_stat(&root) != Stamp::from_stat(&fstat(dir)?) {
            return Err(Errno::BUSY);
        }
        Ok(tree)
    }

    fn clear(dir: &fs::File, tree: &StagingTree, bound: &dyn Fn() -> rustix::io::Result<()>) -> rustix::io::Result<()> {
        use rustix::fs::{AtFlags, fstat, statat};
        for (name, entry) in tree {
            // An open descriptor also follows a directory moved out of the claim.
            bound()?;
            let current = || statat(dir, name, AtFlags::SYMLINK_NOFOLLOW).map(|s| Stamp::from_stat(&s));
            if current()? != entry.stamp {
                return Err(Errno::BUSY);
            }
            let flags = if let Some(children) = &entry.children {
                let child = Self::open(dir, name)?;
                if Stamp::from_stat(&fstat(&child)?) != entry.stamp {
                    return Err(Errno::BUSY);
                }
                let child_bound = || {
                    bound()?;
                    let now = current()?;
                    if (now.device, now.inode) != (entry.stamp.device, entry.stamp.inode) {
                        return Err(Errno::BUSY);
                    }
                    Ok(())
                };
                Self::clear(&child, children, &child_bound)?;
                child_bound()?;
                AtFlags::REMOVEDIR
            } else {
                AtFlags::empty()
            };
            rustix::fs::unlinkat(dir, name, flags)?;
        }
        Ok(())
    }
}

// Only root temporaries. A staging directory's own age, not its contents,
// determines eligibility, and a live transaction can still need old files.
pub(super) fn stale_temporaries(root: &Path, expiry: u64) -> Result<Vec<Temporary>> {
    let mut files = Vec::new();
    if expiry == 0 {
        return Ok(files);
    }
    let mut remaining = STAGING_ENTRIES;
    for entry in fs::read_dir(root).map_err(|e| Error::io("list", root, e))? {
        let entry = entry.map_err(|e| Error::io("list", root, e))?;
        let name = entry.file_name();
        let Some(suffix) = name.as_bytes().strip_prefix(b"tmp_") else { continue };
        let path = entry.path();
        let meta = match path.symlink_metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(Error::io("stat temporary", &path, e)),
        };
        let stamp = Stamp::from_metadata(&meta);
        let old = stamp.older_than_or_equal(expiry);
        if !old {
            continue;
        }
        let kind = if meta.is_dir() && suffix.starts_with(b"objdir-") {
            // A paused owner can leave the entire tree unchanged through every claim check.
            let owned = if let Some(rest) = suffix.strip_prefix(b"objdir-fori-")
                && let Ok(rest) = std::str::from_utf8(rest)
                && let Some((pid, _)) = rest.split_once('-')
                && let Ok(pid) = pid.parse::<i32>()
                && pid > 0
                && let Some(pid) = Pid::from_raw(pid)
            {
                test_kill_process(pid) != Err(rustix::io::Errno::SRCH)
            } else {
                [b"objdir-incoming-".as_slice(), b"objdir-transaction-", b"objdir-remerge-diff-"]
                    .iter()
                    .any(|prefix| suffix.starts_with(prefix))
            };
            TemporaryKind::Staging { owned }
        } else {
            TemporaryKind::Other {
                regular: meta.is_file(),
                links: meta.nlink(),
                size: stamp.len,
                reserved: [b"obj_".as_slice(), b"objdir-", b"fori_"].iter().any(|s| suffix.starts_with(s)),
            }
        };
        if !crate::deletion::temporary(expiry, old, kind) {
            continue;
        }
        let contents = if meta.is_dir() {
            let dir = match Staged::open(rustix::fs::CWD, path.as_os_str()) {
                Ok(dir) => dir,
                Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => continue,
                Err(e) => return Err(Error::io("open temporary directory", &path, e.into())),
            };
            let available = remaining;
            let Some(tree) = Staged::inspect(&dir, &mut remaining)
                .map_err(|e| Error::io("inspect temporary directory", &path, e))?
            else {
                continue;
            };
            Some((tree, available - remaining))
        } else {
            None
        };
        files.push(Temporary { path, stamp, contents });
    }
    Ok(files)
}

pub(super) fn retire_log(path: &Path, stamp: Stamp, owned: impl Fn() -> Result<()>) -> Result<()> {
    let private = path.with_file_name(format!(".fori-{}-gc-log-{}", std::process::id(), stamp.inode));
    Temporary::retire_file(path, &private, stamp, owned)
}

impl Temporary {
    fn retire_file(path: &Path, private: &Path, stamp: Stamp, owned: impl Fn() -> Result<()>) -> Result<()> {
        use crate::effects::claim::rename_new_at;
        use rustix::fs::{AtFlags, statat};

        if stamp.len > MAX_TEMPORARY_BYTES {
            return Ok(());
        }
        let parent = path.parent().ok_or_else(|| Error::invalid("missing temporary directory"))?;
        let name = path.strip_prefix(parent).map_err(|_| Error::invalid("invalid temporary name"))?;
        let claimed = private.strip_prefix(parent).map_err(|_| Error::invalid("invalid temporary claim"))?;
        let dir = fori_core::open_parent_nofollow(parent).map_err(|e| Error::io("pin cleanup directory", parent, e))?;
        let (mut file, original) =
            fori_core::open_regular(path).map_err(|e| Error::io("open temporary file", path, e))?;
        if original.nlink() != 1 || Stamp::from_metadata(&original) != stamp {
            return Ok(());
        }
        // Rename changes ctime. Keep the bytes as well as the open inode so a
        // same-length rewrite with a restored mtime cannot pass as unchanged.
        let mut bytes = vec![0; stamp.len as usize];
        file.read_exact(&mut bytes).map_err(|e| Error::io("read temporary file", path, e))?;
        let current = |leaf: &Path| {
            statat(&dir, leaf, AtFlags::SYMLINK_NOFOLLOW)
                .map(|s| Stamp::from_stat(&s))
                .map_err(|e| Error::io("check temporary file", parent.join(leaf), e.into()))
        };
        owned()?;
        if current(name)? != stamp {
            return Ok(());
        }
        match rename_new_at(&dir, name, &dir, claimed) {
            Ok(()) => (),
            Err(Errno::NOENT | Errno::EXIST) => return Ok(()),
            Err(e) if [Errno::INVAL, Errno::NOTSUP, Errno::OPNOTSUPP, Errno::NOSYS].contains(&e) => return Ok(()),
            Err(e) => return Err(Error::io("claim temporary file", path, e.into())),
        }
        let remove = || -> Result<bool> {
            owned()?;
            let moved = file.metadata().map_err(|e| Error::io("check temporary claim", private, e))?;
            let generation = Stamp::from_metadata(&moved);
            if moved.nlink() != 1 || !stamp.published_from(&moved) || current(claimed)? != generation {
                return Ok(false);
            }
            match fori_core::verify_file(private, &original, &bytes) {
                Ok(()) => (),
                Err(e) if matches!(e.reason(), fori_core::Reason::Invalid(_)) => return Ok(false),
                Err(e) => return Err(e),
            }
            // Reading the claimed bytes may have blocked past a collector takeover.
            owned()?;
            if current(claimed)? != generation {
                return Ok(false);
            }
            rustix::fs::unlinkat(&dir, claimed, AtFlags::empty())
                .map_err(|e| Error::io("prune temporary file", path, e.into()))?;
            Ok(true)
        };
        let result = remove();
        if !matches!(result, Ok(true)) {
            rename_new_at(&dir, claimed, &dir, name)
                .map_err(|e| Error::io("restore temporary file", private, e.into()))?;
        }
        result.map(|_| ())
    }

    pub(super) fn prune(self, ctx: &mut Context<'_>, dry: bool, report: bool) -> Result<()> {
        use crate::effects::claim;
        let Self { path, stamp, contents } = self;
        if !path.symlink_metadata().is_ok_and(|m| Stamp::from_metadata(&m) == stamp) {
            return Ok(());
        }
        if report {
            let base = ctx.repo.layout.worktree.as_deref().unwrap_or(&ctx.repo.layout.git_dir);
            let name = path.strip_prefix(base).unwrap_or(&path);
            let kind = if contents.is_some() { b"directory ".as_slice() } else { b"file " };
            ctx.line(&[b"Removing stale temporary ", kind, name.as_os_str().as_bytes()].concat())?;
            if !dry {
                ctx.out.flush().map_err(crate::output_error)?;
                if !path.symlink_metadata().is_ok_and(|m| Stamp::from_metadata(&m) == stamp) {
                    return Ok(());
                }
            }
        }
        if dry {
            return Ok(());
        }
        // Interrupted claims must not become candidates for the next tmp_* sweep.
        let private = path.with_file_name(format!(".fori-{}-prune-{}", std::process::id(), stamp.inode));
        let Some((tree, count)) = contents else {
            return Self::retire_file(&path, &private, stamp, || Ok(()));
        };
        let dir = Staged::open(rustix::fs::CWD, path.as_os_str())
            .map_err(|e| Error::io("open temporary directory", &path, e.into()))?;
        let unchanged = || {
            let mut remaining = count;
            Staged::inspect(&dir, &mut remaining).map(|now| now.as_ref() == Some(&tree))
        };
        let inspect = |e| Error::io("check temporary directory", &path, e);
        if !unchanged().map_err(inspect)? || Stamp::from_metadata(&dir.metadata().map_err(inspect)?) != stamp {
            return Ok(());
        }
        let claimed = match claim::retire(&path, &private) {
            Ok(claimed) => claimed,
            Err(rustix::io::Errno::NOENT | rustix::io::Errno::EXIST) => return Ok(()),
            Err(e) => return Err(Error::io("claim temporary directory", &path, e.into())),
        };
        let bound = || {
            let stat = rustix::fs::statat(rustix::fs::CWD, &claimed, rustix::fs::AtFlags::SYMLINK_NOFOLLOW)?;
            let now = Stamp::from_stat(&stat);
            if (now.device, now.inode) != (stamp.device, stamp.inode) {
                return Err(Errno::BUSY);
            }
            Ok(())
        };
        let remove = || -> std::io::Result<bool> {
            let current = claimed.symlink_metadata()?;
            if !current.is_dir() || !stamp.published_from(&current) || !unchanged()? {
                return Ok(false);
            }
            Staged::clear(&dir, &tree, &bound)?;
            bound()?;
            fs::remove_dir(&claimed)?;
            Ok(true)
        };
        let result = remove();
        if !matches!(result, Ok(true)) {
            if result.is_err() {
                bound().map_err(|e| Error::io("temporary directory claim changed", &claimed, e.into()))?;
            }
            claim::move_new(&claimed, &path)
                .map_err(|e| Error::io("restore temporary directory", &claimed, e.into()))?;
        }
        if claimed != private {
            fs::remove_dir(&private).map_err(|e| Error::io("remove temporary parent", &private, e))?;
        }
        result.map(|_| ()).map_err(|e| Error::io("prune temporary directory", &path, e))
    }
}

fn finish_collection<H: HashKind>(
    ctx: &mut Context<'_>,
    opts: Options,
    invocation: Option<crate::maintenance::Invocation>,
    full: bool,
    host: OsString,
    log: PathBuf,
    old_log: Option<Stamp>,
) -> Result<ExitStatus> {
    let cfg = &ctx.repo.config;
    // After an external split the caller must connect the other store before a local walk.
    let external = cfg.get("gc.repackfilterto").is_some();
    if external && (ctx.repo.layout.worktree.is_some() || cfg.get("gc.repackfilter").is_none() || invocation.is_some())
    {
        return Err(Error::unsupported("filtered gc repack"));
    }
    let pack_refs = opts.pack_refs;
    let precious = ctx.repo.layout.precious_objects;
    // A sequencer can hide pruning roots without truncating the history reachable from refs.
    let incomplete = !precious && prune::incomplete_history(ctx)?;
    let retain = incomplete || (!precious && prune::sequencing(ctx)?);
    if !precious
        && !retain
        && let Err(err) = check_cruft_tuning(ctx, full && opts.cruft && opts.expiry != u64::MAX)
    {
        if invocation.is_none() {
            return Err(err);
        }
        let _ = report(format_args!("error: task 'gc' failed: {err}"));
        return Ok(ExitStatus::Failure);
    }
    let worktrees = if retain { None } else { worktrees(ctx, false)? };
    let rerere = !retain && crate::rerere::enabled(ctx)?;
    if retain {
        prune::check_promisor::<H>(ctx)?;
    }
    if cfg.get("gc.repackfilter").is_some() && (retain || precious || opts.auto || opts.cruft) {
        return Err(Error::unsupported("filtered gc repack layout"));
    }
    if let Some(dir) = &opts.archive
        && (precious
            || retain
            || !opts.cruft
            || opts.auto
            || opts.cruft_limit != 0
            || opts.expiry == 0
            || ctx.objects::<H>()?.dirs().any(|root| dir.starts_with(root)))
    {
        return Err(Error::unsupported("gc archive layout"));
    }
    let expire_logs = !retain && opts.expire_logs;
    let graph = cfg.boolean("gc.writecommitgraph", true)? && !incomplete && !external;
    let companion = invocation.and_then(|run| run.companion);
    let graph_task = matches!(companion, Some(GcTask::Graph { .. }));
    if (incomplete && graph_task) || (retain && cfg.raw("gc.recentobjectshook").is_some()) {
        return Err(Error::unsupported("additional tasks with incomplete gc roots"));
    }
    if graph || graph_task {
        commit_graph::check_layout(ctx, &ctx.repo.layout.objects_dir)?;
    }
    if !precious && !retain {
        prune::check_layout(ctx, true)?;
    }
    crate::maintenance::preflight_refs::<H>(ctx)?;
    // Validate the object-store settings before foreground expiry or packing refs.
    number(ctx, "gc.auto", 6700)?;
    let limit = number(ctx, "gc.autopacklimit", 50)?;
    let bytes = size(ctx, "gc.bigpackthreshold")?;
    let auto_limit = if opts.auto && bytes != 0 { usize::try_from(limit).ok() } else { None };
    let incremental = !retain
        && !external
        && opts.expiry != u64::MAX
        && opts.archive.is_none()
        && !opts.aggressive
        && opts.keep_largest.is_none()
        && cfg.raw("gc.recentobjectshook").is_none()
        && cfg.raw("gc.repackfilter").is_none()
        && !crate::fsck::has_promisor(ctx)?;
    let preserve_busy = |ctx: &Context<'_>| {
        let _phase = fori_core::trace::region("fori-gc", "retain contended packs");
        let store = ctx.objects::<H>()?;
        prune::roots(ctx, &store)?;
        // This repack only advertises loose objects; it cannot retire a pack or
        // transfer prune authority from a superseded inventory.
        repack::retain_loose::<H>(ctx)
    };
    let prepare = |ctx: &Context<'_>, plan_expiry| {
        let limit = opts.cruft.then_some(opts.cruft_limit);
        let pack_dir = ctx.repo.layout.objects_dir.join("pack");
        let mut retries = 2;
        loop {
            let bases = match (opts.auto, opts.keep_largest) {
                (false, Some(true)) => repack::BasePacks::Largest,
                (false, Some(false)) => repack::BasePacks::None,
                _ if bytes == 0 => repack::BasePacks::None,
                _ => repack::BasePacks::Threshold { bytes, auto_limit },
            };
            match repack::gc::<H>(ctx, full, limit, opts.aggressive, opts.expiry, plan_expiry, bases) {
                Err(e)
                    if retries > 0
                        && ctx.repo.config.raw("gc.recentobjectshook").is_none()
                        && (repack::inventory_changed(&e)
                            || matches!(e.reason(), fori_core::Reason::Io { path, source, .. }
                    if path.parent() == Some(pack_dir.as_path()) && source.kind() == std::io::ErrorKind::NotFound)) =>
                {
                    retries -= 1
                }
                Err(e) if incremental && repack::inventory_changed(&e) => return preserve_busy(ctx),
                result => return result,
            }
        }
    };
    let refresh = |ctx: &Context<'_>, prepared: &mut repack::Prepared<H>, projected| {
        let mut retries = 2;
        loop {
            #[cfg(test)]
            repack::tests::pause(repack::tests::Phase::Refresh, ctx.repo.layout.worktree.as_deref());
            match prepared.check_sources() {
                Err(err) if retries > 0 && !retain && opts.expiry != u64::MAX && repack::source_changed(&err) => {
                    retries -= 1;
                    *prepared = prepare(ctx, projected)?;
                }
                Err(err) if incremental && repack::source_changed(&err) => *prepared = preserve_busy(ctx)?,
                result => return result,
            }
        }
    };
    let mut plan_expiry = expire_logs;
    // Precious repositories still maintain refs, reflogs and the commit graph.
    let mut objects = if precious {
        None
    } else if retain {
        Some((repack::retain_loose::<H>(ctx)?, prune::Horizon::empty(), Vec::new()))
    } else {
        restore_aside::<H>(ctx)?;
        // Horizon capture can block in a recent-object hook while a peer starts staging.
        let temporary = stale_temporaries(&ctx.repo.layout.objects_dir, opts.expiry)?;
        let horizon = prune::Horizon::<H>::capture(ctx, opts.expiry, opts.archive)?;
        if !expire_logs && let Some(task) = invocation {
            plan_expiry = task.plans_expiry::<H>(ctx)?;
        }
        let prepared = prepare(ctx, plan_expiry)?;
        Some((prepared, horizon, temporary))
    };
    let permit = if let Some(task) = invocation {
        let status = task.check_companion::<H>(ctx)?;
        if status != ExitStatus::Success {
            return Ok(status);
        }
        let Some(lock) = task.acquire(ctx)? else { return Ok(ExitStatus::Success) };
        lock
    } else {
        if opts.auto && ctx.hook(Hook::PreAutoGc)? == Outcome::Veto {
            return Ok(ExitStatus::Success);
        }
        maintenance::Permit::default()
    };
    let auto_task = opts.auto && invocation.is_some();
    let pid_path = ctx.repo.layout.common_dir.join("gc.pid");
    let direct_pid = if invocation.is_none() {
        match Guard::take(&pid_path, host.as_bytes())? {
            Collector::Owned(guard) => Some(guard),
            Collector::Busy(_) if opts.auto => return Ok(ExitStatus::Success),
            Collector::Busy(err) => return Err(err),
        }
    } else {
        None
    };
    // Direct GC owns the PID throughout; maintenance takes it only for background GC.
    let check_owner = |pid: Option<&Guard>| -> Result<()> {
        permit.check()?;
        if let Some(pid) = pid {
            pid.check()?;
        }
        Ok(())
    };
    // A hook or another checkout can start a sequence after planning. A full
    // collection cannot switch to additive retention with an already prepared pack.
    let check_roots = |ctx: &Context<'_>, pid: Option<&Guard>| -> Result<()> {
        check_owner(pid)?;
        if precious && let Some(task) = invocation {
            return task.check_log_roots(ctx);
        }
        if !precious && !retain && maintenance::protected_logs(ctx)? {
            return Err(Error::invalid("gc roots changed during collection"));
        }
        Ok(())
    };
    check_roots(ctx, direct_pid.as_ref())?;
    if let Some((prepared, ..)) = &mut objects {
        refresh(ctx, prepared, plan_expiry)?;
    }
    let announce = |detached: bool| {
        let where_ = if detached { " in background" } else { "" };
        report(format_args!(
            "Auto packing the repository{where_} for optimum performance.\nSee \"git help gc\" for manual housekeeping."
        ))
    };
    if opts.auto && !opts.quiet && !auto_task {
        announce(opts.detach)?;
    }
    if let Some(mut task) = invocation
        && task.foreground_with_gc::<H>(ctx, false, &permit)? != ExitStatus::Success
    {
        return Ok(ExitStatus::Failure);
    }
    let foreground = invocation.map(|_| fori_core::trace::region("maintenance foreground", "gc"));
    // A builtin may have printed its own diagnostic and returned a nonzero status instead of Err.
    let failed = if invocation.is_some() { ExitStatus::Failure } else { ExitStatus::Fatal };
    if pack_refs {
        check_owner(direct_pid.as_ref())?;
        let status = maintenance::pack_refs(ctx, opts.auto, invocation.map(|_| "gc"));
        if !matches!(status, Ok(ExitStatus::Success)) {
            let _ = report(format_args!(
                "error: gc: preflight completed; pack-refs failed; reflog expiry, repack and prune not run"
            ));
            return status.map(|_| failed);
        }
    }
    if expire_logs {
        if pack_refs || companion.is_some() {
            check_roots(ctx, direct_pid.as_ref())?;
        }
        let status = maintenance::expire_logs(ctx);
        if !matches!(status, Ok(ExitStatus::Success)) {
            let completed = if pack_refs { "preflight and pack-refs" } else { "preflight" };
            let _ = report(format_args!(
                "error: gc: {completed} completed; reflog expiry failed; repack and prune not run"
            ));
            return status.map(|_| failed);
        }
    }
    drop(foreground);
    if let Some(mut task) = invocation {
        if task.foreground_with_gc::<H>(ctx, true, &permit)? != ExitStatus::Success {
            return Ok(ExitStatus::Failure);
        }
        // A hook can change HEAD eligibility. Use actual surviving logs, never a skipped cut.
        if !expire_logs
            && !retain
            && plan_expiry != task.expires_with_gc()
            && let Some((prepared, ..)) = &mut objects
        {
            check_roots(ctx, direct_pid.as_ref())?;
            *prepared = prepare(ctx, false).map_err(|err| match err.reason() {
                fori_core::Reason::Unsupported(_) => Error::invalid("repository changed during maintenance"),
                _ => err,
            })?;
        }
    }
    check_owner(direct_pid.as_ref())?;
    let log_lock = if invocation.is_some_and(|task| task.child) {
        background::release(None)?
    } else if opts.detach {
        let pid = direct_pid.as_ref().ok_or_else(|| Error::invalid("missing GC reservation"))?;
        background::release(Some((&log, old_log, pid)))?
    } else {
        None
    };
    let start = std::time::Instant::now();
    if let Some(GcTask::Graph { threshold, after: false }) = companion {
        let status = write_graph(ctx, threshold, opts.auto, None)?;
        if status != ExitStatus::Success {
            return Ok(status);
        }
    }
    // Replan after GC: its monolithic graph may already cover every tip,
    // or a hook may have introduced a new tip since preflight.
    let after_gc = |ctx: &Context<'_>| {
        permit.check()?;
        match companion {
            Some(GcTask::Graph { threshold, after: true }) => write_graph(ctx, threshold, opts.auto, None),
            _ => Ok(ExitStatus::Success),
        }
    };
    // A skipped background GC must keep gc.log and still allow the next task.
    if auto_task && automatic::<H>(ctx)?.is_none() {
        return after_gc(ctx);
    }
    let background = invocation.map(|_| fori_core::trace::region("maintenance", "gc"));
    if auto_task {
        let outcome = ctx.hook(Hook::PreAutoGc)?;
        permit.check()?;
        if outcome == Outcome::Veto {
            drop(background);
            return after_gc(ctx);
        }
        if !opts.quiet {
            announce(false)?;
        }
    }
    let pid = if let Some(guard) = direct_pid {
        guard
    } else {
        match Guard::take(&pid_path, host.as_bytes())? {
            Collector::Owned(guard) => guard,
            Collector::Busy(err) => {
                drop(background);
                if opts.auto {
                    return after_gc(ctx);
                }
                if report(format_args!("error: task 'gc' failed: {err}")).is_err() {
                    permit.check()?;
                    return Ok(ExitStatus::Failure);
                }
                after_gc(ctx)?;
                return Ok(ExitStatus::Failure);
            }
        }
    };
    let owned = || check_owner(Some(&pid));
    let result = (|| {
        if let Some((mut prepared, mut horizon, temporary)) = objects {
            let mut retries = 2;
            let mut sweep;
            let status = loop {
                check_roots(ctx, Some(&pid))?;
                sweep = prepared.retires();
                match prepared.run(ctx, Some(&mut horizon)) {
                    // Keep the original loose-object horizon, but read actual roots after
                    // foreground expiry. Never replay an external hook or archive work.
                    Err(err)
                        if retries > 0
                            && !retain
                            && !external
                            && opts.expiry != u64::MAX
                            && ctx.repo.config.raw("gc.recentobjectshook").is_none()
                            && repack::inventory_changed(&err) =>
                    {
                        retries -= 1;
                        prepared = prepare(ctx, false)?;
                    }
                    Err(err) if sweep && incremental && repack::inventory_changed(&err) => {
                        prepared = preserve_busy(ctx)?;
                    }
                    result => break result?,
                }
            };
            if status != ExitStatus::Success {
                return Ok(status);
            }
            owned()?;
            if sweep && !retain && !external && opts.expiry != 0 {
                let status = horizon.prune(ctx, opts.expiry)?;
                if status != ExitStatus::Success {
                    return Ok(status);
                }
                owned()?;
                for item in temporary {
                    item.prune(ctx, false, false)?;
                }
            }
        }
        if worktrees.is_some() || rerere {
            check_roots(ctx, Some(&pid))?;
        }
        if let Some(date) = worktrees {
            let status = prune_worktrees(ctx, date)?;
            if status != ExitStatus::Success {
                return Ok(status);
            }
        }
        if rerere {
            owned()?;
            let status = crate::maintenance::rerere(ctx, opts.auto)?;
            if status != ExitStatus::Success {
                return Ok(status);
            }
        }
        if opts.auto && matches!(automatic::<H>(ctx), Ok(Some(false))) {
            report(format_args!(
                "warning: There are too many unreachable loose objects; run 'git prune' to remove them."
            ))?;
        }
        let progress = !opts.quiet && log_lock.is_none() && crate::maintenance::show_progress(start);
        owned()?;
        if graph && let Err(e) = commit_graph::gc(ctx, progress) {
            match e.reason() {
                fori_core::Reason::Locked(_) if invocation.is_some() => {
                    let _ = report(format_args!("error: task 'gc' failed writing commit-graph: {e}"));
                    return Ok(ExitStatus::Failure);
                }
                fori_core::Reason::Locked(_) | fori_core::Reason::Io { .. } => return Err(e),
                _ => report(format_args!("warning: could not write commit-graph: {e}"))?,
            }
        }
        Ok(ExitStatus::Success)
    })();
    let status = background::finish(log_lock, result, &log, old_log, owned)?;
    if status != ExitStatus::Success {
        return Ok(status);
    }
    drop(pid);
    drop(background);
    after_gc(ctx)
}

fn open_state(path: &Path, stamp: Stamp) -> Result<fs::File> {
    use rustix::fs::OFlags;
    let file = fs::File::options()
        .read(true)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
        .open(path)
        .map_err(|e| Error::io("open", path, e))?;
    let meta = file.metadata().map_err(|e| Error::io("stat", path, e))?;
    if !meta.is_file() || Stamp::from_metadata(&meta) != stamp {
        return Err(Error::invalid(format!("GC file changed: {}", path.display())));
    }
    Ok(file)
}

fn active(path: &Path, host: &[u8]) -> Result<Option<Error>> {
    let Some(stamp) = Stamp::get(path)? else { return Ok(None) };
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_| Error::invalid("clock"))?;
    if stamp.seconds() < (now.as_secs() as i64).saturating_sub(12 * 3600) {
        return Ok(None);
    }
    if stamp.len > 4096 {
        return Err(Error::invalid("oversized gc.pid"));
    }
    let mut bytes = Vec::new();
    open_state(path, stamp)?.take(stamp.len).read_to_end(&mut bytes).map_err(|e| Error::io("read gc.pid", path, e))?;
    if !stamp.matches(path) {
        return Err(Error::invalid("gc.pid changed"));
    }
    // Git scans an unsigned number, then a host. The intervening whitespace is optional.
    // scanf also treats vertical tab as whitespace.
    let space = |c: &u8| c.is_ascii_whitespace() || *c == 0x0b;
    let record = &bytes[bytes.iter().take_while(|c| space(c)).count()..];
    let digits = record.strip_prefix(b"+").or_else(|| record.strip_prefix(b"-")).unwrap_or(record);
    let count = digits.iter().take_while(|c| c.is_ascii_digit()).count();
    let tail = &digits[count..];
    let name = tail.split(space).find(|s| !s.is_empty()).unwrap_or_default();
    if count == 0 || name.is_empty() {
        return Ok(None);
    }
    let number = &record[..record.len() - tail.len()];
    // An unrepresentable or nonpositive PID is not evidence that the owner exited.
    if name == host
        && let Some(pid) = std::str::from_utf8(number)
            .ok()
            .and_then(|s| s.parse::<i32>().ok())
            .filter(|n| *n > 0)
            .and_then(Pid::from_raw)
        && test_kill_process(pid) == Err(rustix::io::Errno::SRCH)
    {
        return Ok(None);
    }
    Ok(Some(Error::invalid(format!(
        "gc is already running on machine '{}' pid {} (use --force if not)",
        String::from_utf8_lossy(name),
        String::from_utf8_lossy(number)
    ))))
}

enum Collector {
    Owned(Guard),
    Busy(Error),
}

pub(crate) struct Guard {
    path: PathBuf,
    stamp: Stamp,
}
impl Guard {
    pub(crate) fn check(&self) -> Result<()> {
        if !self.stamp.matches(&self.path) {
            return Err(Error::invalid("gc.pid changed during collection"));
        }
        Ok(())
    }

    fn take(path: &Path, host: &[u8]) -> Result<Collector> {
        let mut lock = Lock::take(path, FileMode::Normal)?;
        // Reading the previous PID can block. Never adopt an edit made during that read,
        // including when the read itself fails or the other collector is still running.
        let owner = lock.protect_empty().and_then(|()| {
            let previous = Stamp::get(path)?;
            let busy = active(path, host);
            lock.protect_empty()?;
            Ok((previous, busy?))
        });
        let previous = match owner {
            Ok((old, None)) => old,
            Ok((_, Some(err))) => {
                lock.close()?;
                return Ok(Collector::Busy(err));
            }
            Err(err) => {
                lock.close()?;
                return Err(err);
            }
        };
        let mut expected = format!("{} ", std::process::id()).into_bytes();
        expected.extend_from_slice(host);
        let result = write!(lock, "{} ", std::process::id())
            .and_then(|()| lock.write_all(host))
            .map_err(|e| Error::io("write gc.pid", path, e));
        // On a write error only the prefix actually written is ours to retire.
        let (lock, meta) = crate::effects::seal_draft(lock, &expected, "inspect GC draft")?;
        result?;
        if previous.is_some() {
            if Stamp::get(path)? != previous {
                return Err(Error::invalid("gc.pid changed"));
            }
            lock.commit()?;
        } else {
            lock.commit_new()?;
        }
        let published = path.symlink_metadata().map_err(|e| Error::io("stat", path, e))?;
        let stamp = Stamp::from_metadata(&published);
        if !published.is_file() || published.nlink() != 1 || !stamp.published_from(&meta) {
            return Err(Error::invalid("gc.pid changed"));
        }
        // Rename can change ctime. A peer may have restored mtime after rewriting the PID.
        fori_core::verify_file(path, &meta, &expected)?;
        Ok(Collector::Owned(Self { path: path.to_owned(), stamp }))
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        let cleanup = || {
            if self.stamp.matches(&self.path) { fs::remove_file(&self.path) } else { Ok(()) }
        };
        if let Err(error) = fori_core::retry_checked_unlink(cleanup) {
            eprintln!("warning: cannot remove '{}': {error}", self.path.display());
        }
    }
}

#[cfg(test)]
#[test]
fn temporaries_which_changed_or_are_still_owned_stay() -> std::result::Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::ffi::OsStringExt;
    let dir = std::env::temp_dir().join(format!("fori-gc-temporaries-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let (path, private) = (dir.join("tmp_pack"), dir.join(".claim"));
    let rewrite = |at: &Path| -> std::io::Result<()> {
        let modified = fs::metadata(at)?.modified()?;
        fs::write(at, b"new")?;
        fs::File::options().write(true).open(at)?.set_modified(modified)
    };
    // The ownership check is made before the claim, after it and before the removal: a peer acts there.
    let retire = |call: u32, peer: &dyn Fn() -> Result<()>| -> std::result::Result<_, Box<dyn std::error::Error>> {
        fs::write(&path, b"old")?;
        let stamp = Stamp::from_metadata(&fs::metadata(&path)?);
        let calls = std::cell::Cell::new(0);
        let done = Temporary::retire_file(&path, &private, stamp, || {
            calls.set(calls.get() + 1);
            if calls.get() == call { peer() } else { Ok(()) }
        });
        assert!(!private.exists());
        let left = fs::read(&path).ok();
        let _ = fs::remove_file(&path);
        Ok((done.is_ok(), left))
    };
    let io = |e| Error::io("peer", &path, e);
    let old = || Some(b"old".to_vec());
    assert_eq!(retire(0, &|| Ok(()))?, (true, None));
    assert_eq!(retire(1, &|| fs::write(&path, b"longer").map_err(io))?, (true, Some(b"longer".to_vec())));
    // The same inode, length and modification time.
    assert_eq!(retire(2, &|| rewrite(&private).map_err(io))?, (true, Some(b"new".to_vec())));
    assert_eq!(retire(2, &|| fs::hard_link(&private, dir.join("peer")).map_err(io))?, (true, old()));
    fs::remove_file(dir.join("peer"))?;
    assert_eq!(retire(3, &|| fs::write(&private, b"longer").map_err(io))?, (true, Some(b"longer".to_vec())));
    assert_eq!(retire(3, &|| Err(Error::invalid("taken over")))?, (false, old()));

    // A changed entry of a staging directory stops its removal.
    let staging = dir.join("tmp_objdir-a");
    fs::create_dir(&staging)?;
    fs::write(staging.join("object"), b"old")?;
    let handle = Staged::open(rustix::fs::CWD, staging.as_os_str())?;
    let tree = Staged::capture(&handle, 0, &mut 8)?;
    fs::write(staging.join("object"), b"longer")?;
    assert_eq!(Staged::clear(&handle, &tree, &|| Ok(())), Err(Errno::BUSY));
    assert_eq!(fs::read(staging.join("object"))?, b"longer");

    // A directory swapped for another of its name while it is emptied is left alone.
    let staging_sub = staging.join("sub");
    fs::create_dir(&staging_sub)?;
    for name in ["a", "b"] {
        fs::write(staging_sub.join(name), b"old")?;
    }
    fs::remove_file(staging.join("object"))?;
    let moved = dir.join("moved");
    let tree = Staged::capture(&handle, 0, &mut 8)?;
    let calls = std::cell::Cell::new(0);
    let swap = || {
        calls.set(calls.get() + 1);
        // The second check is the first one made inside the subdirectory.
        if calls.get() == 2 {
            fs::rename(&staging_sub, &moved).and_then(|()| fs::create_dir(&staging_sub)).map_err(|_| Errno::IO)?;
        }
        Ok(())
    };
    assert_eq!(Staged::clear(&handle, &tree, &swap), Err(Errno::BUSY));
    assert!(staging_sub.is_dir() && moved.join("a").exists() && moved.join("b").exists());

    let mut child = std::process::Command::new("true").spawn()?;
    let dead = child.id();
    child.wait()?;
    let live = std::process::id();
    let [stale, fresh, object, own, linked, unrelated] =
        ["tmp_a", "tmp_b", "tmp_obj_c", "tmp_fori_d", "tmp_e", "pack-f"].map(|name| dir.join(name));
    for file in [&stale, &fresh, &object, &own, &linked, &unrelated] {
        fs::write(file, b"x")?;
    }
    fs::hard_link(&linked, dir.join("peer"))?;
    let now = SystemTime::now();
    fs::File::options().write(true).open(&fresh)?.set_modified(now + std::time::Duration::from_secs(3600))?;
    for name in ["tmp_objdir-incoming-g", "tmp_objdir-transaction-h"].map(std::ffi::OsString::from) {
        fs::create_dir(dir.join(name))?;
    }
    for pid in [live, dead] {
        fs::create_dir(dir.join(std::ffi::OsString::from_vec(format!("tmp_objdir-fori-{pid}-i").into_bytes())))?;
    }
    let expiry = now.duration_since(UNIX_EPOCH)?.as_secs() + 60;
    let mut found: Vec<_> = stale_temporaries(&dir, expiry)?.into_iter().map(|t| t.path).collect();
    found.sort();
    let mut expected = vec![stale, staging, dir.join(format!("tmp_objdir-fori-{dead}-i"))];
    expected.sort();
    assert_eq!(found, expected);
    fs::remove_dir_all(dir)?;
    Ok(())
}
