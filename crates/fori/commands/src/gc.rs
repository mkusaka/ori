//! Foreground housekeeping. Resolve settings and prepare replacements before
//! advertising a PID; a competing collector must not inherit our cleanup.
use crate::prune_packed::{Stamp, catalogs};
use crate::{Context, ExitStatus, commit_graph, prune, reflog, refs, repack};
use fori_core::{Error, FileMode, Format, HashKind, Lock, Result, Sha1, Sha256};
use rustix::process::{Pid, test_kill_process};
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

struct Options {
    auto: bool,
    quiet: bool,
    aggressive: bool,
    cruft: bool,
    detach: Option<bool>,
    expiry: u64,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let cfg = &ctx.repo.config;
    let mut date = cfg.get("gc.pruneexpire").unwrap_or(b"2.weeks.ago");
    let mut opts = Options {
        auto: false,
        quiet: false,
        aggressive: false,
        cruft: cfg.boolean("gc.cruftpacks", true)?,
        detach: None,
        expiry: 0,
    };
    for (i, arg) in args.iter().enumerate() {
        match arg.as_bytes() {
            b"--" if i + 1 == args.len() => (),
            b"--quiet" | b"-q" => opts.quiet = true,
            b"--no-quiet" => opts.quiet = false,
            b"--auto" => opts.auto = true,
            b"--no-auto" => opts.auto = false,
            b"--detach" => opts.detach = Some(true),
            b"--no-detach" => opts.detach = Some(false),
            b"--aggressive" => opts.aggressive = true,
            b"--no-aggressive" => opts.aggressive = false,
            b"--cruft" => opts.cruft = true,
            b"--no-cruft" => opts.cruft = false,
            b"--prune" => date = cfg.get("gc.pruneexpire").unwrap_or(b"2.weeks.ago"),
            b"--no-prune" => date = b"never",
            raw => {
                date = raw.strip_prefix(b"--prune=").ok_or_else(|| Error::unsupported("gc option"))?;
            }
        }
    }
    opts.expiry = prune::expiry(date)?;
    match ctx.repo.layout.format {
        Format::Sha1 => collect::<Sha1>(ctx, opts),
        Format::Sha256 => collect::<Sha256>(ctx, opts),
    }
}

// Git's approximate loose count samples one fanout and rounds the threshold
// up to the next multiple of 256. Kept packs don't count toward a full GC.
fn automatic<H: HashKind>(ctx: &Context<'_>) -> Result<Option<bool>> {
    let root = &ctx.repo.layout.objects_dir;
    let cfg = &ctx.repo.config;
    let threshold = usize::try_from(cfg.integer("gc.auto", 6700)?).unwrap_or(0);
    if threshold == 0 {
        return Ok(None);
    }
    let limit = usize::try_from(cfg.integer("gc.autopacklimit", 50)?).unwrap_or(0);
    if limit > 0
        && catalogs::<H>(&root.join("pack"))?
            .iter()
            .filter(|p| !p.path.with_extension("keep").exists())
            .nth(limit)
            .is_some()
    {
        return Ok(Some(true));
    }
    let loose = fs::read_dir(root.join("17")).is_ok_and(|entries| {
        entries
            .flatten()
            .filter(|e| {
                let name = e.file_name();
                let raw = name.as_bytes();
                raw.len() + 2 == 2 * H::LEN && raw.iter().all(u8::is_ascii_hexdigit)
            })
            .nth(threshold.div_ceil(256))
            .is_some()
    });
    Ok(loose.then_some(false))
}

fn collect<H: HashKind>(ctx: &mut Context<'_>, opts: Options) -> Result<ExitStatus> {
    let cfg = &ctx.repo.config;
    let full = if opts.auto {
        let Some(full) = automatic::<H>(ctx)? else { return Ok(ExitStatus::Success) };
        let hooks = fori_repo::Hooks::new(&ctx.repo)?;
        if hooks.find("pre-auto-gc").is_some() || hooks.configured("pre-auto-gc")?.next().is_some() {
            return Err(Error::unsupported("pre-auto-gc hook"));
        }
        full
    } else {
        true
    };
    let common = &ctx.repo.layout.common_dir;
    let path = common.join("gc.pid");
    let host = fori_repo::hostname().ok_or_else(|| Error::invalid("missing hostname"))?;
    let log = ctx.repo.layout.git_dir.join("gc.log");
    let old_log = Stamp::get(&log)?;
    if opts.detach.unwrap_or(opts.auto && cfg.boolean("gc.autodetach", true)?) {
        let cutoff = prune::expiry(cfg.get("gc.logexpiry").unwrap_or(b"1.day.ago"))?;
        if let Some(stamp) = old_log
            && stamp.len > 0
            && stamp.seconds() >= 0
            && stamp.seconds() as u64 >= cutoff
        {
            eprintln!(
                "warning: The last gc run reported the following. Please correct the root cause and remove {}",
                log.display()
            );
            let mut file = fs::File::open(&log).map_err(|e| Error::io("read gc log", &log, e))?;
            std::io::copy(&mut file, &mut std::io::stderr()).map_err(|e| Error::io("report gc log", &log, e))?;
            return Ok(ExitStatus::Success);
        }
        return Err(Error::unsupported("detached gc"));
    }
    if active(&path, host.as_bytes(), opts.auto)? {
        return Ok(ExitStatus::Success);
    }
    for name in ["rr-cache", "worktrees"] {
        let dir = common.join(name);
        if dir.try_exists().map_err(|e| Error::io("stat", &dir, e))?
            && fs::read_dir(&dir).map_err(|e| Error::io("list", &dir, e))?.next().is_some()
        {
            return Err(Error::unsupported("worktree or rerere gc"));
        }
    }
    if cfg.get("gc.bigpackthreshold").is_some()
        || cfg.get("gc.maxcruftsize").is_some()
        || cfg.entries().any(|(_, k, _)| k.starts_with(b"repack.cruft"))
    {
        return Err(Error::unsupported("gc pack tuning"));
    }
    let pack_refs = cfg.boolean("gc.packrefs", true)?;
    let graph = cfg.boolean("gc.writecommitgraph", true)?;
    if graph {
        commit_graph::check_layout(ctx, &ctx.repo.layout.objects_dir)?;
    }
    prune::check_layout(ctx)?;
    refs::verify_stores::<H>(ctx, false)?;
    let expire = [OsString::from("expire"), "--all".into(), "--dry-run".into()];
    let status = reflog::run(ctx, &expire)?;
    if status != ExitStatus::Success {
        return Ok(status);
    }
    let prepared = repack::gc::<H>(ctx, full, opts.cruft, opts.aggressive, opts.expiry)?;
    let Some(_pid) = Guard::take(&ctx.repo.layout.common_dir.join("gc.pid"), host.as_bytes(), opts.auto)? else {
        return Ok(ExitStatus::Success);
    };
    if opts.auto && !opts.quiet {
        eprintln!("Auto packing the repository for optimum performance.\nSee \"git help gc\" for manual housekeeping.");
    }
    if pack_refs {
        let status = refs::pack(ctx, &["--all".into(), "--prune".into()])?;
        if status != ExitStatus::Success {
            return Ok(status);
        }
    }
    let status = reflog::run(ctx, &["expire".into(), "--all".into()])?;
    if status != ExitStatus::Success {
        return Ok(status);
    }
    let status = prepared.run(ctx)?;
    if status != ExitStatus::Success {
        return Ok(status);
    }
    if opts.expiry != 0 {
        prune::gc::<H>(ctx, opts.expiry)?;
    }
    if graph && let Err(e) = commit_graph::gc(ctx) {
        eprintln!("warning: could not write commit-graph: {e}");
    }
    if old_log.is_some_and(|s| s.matches(&log)) {
        let _ = fs::remove_file(log);
    }
    Ok(ExitStatus::Success)
}

fn active(path: &Path, host: &[u8], auto: bool) -> Result<bool> {
    let Some(stamp) = Stamp::get(path)? else { return Ok(false) };
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_| Error::invalid("clock"))?;
    if stamp.seconds() < (now.as_secs() as i64).saturating_sub(12 * 3600) {
        return Ok(false);
    }
    if stamp.len > 4096 {
        return Err(Error::invalid("oversized gc.pid"));
    }
    let bytes = fs::read(path).map_err(|e| Error::io("read gc.pid", path, e))?;
    let mut fields = bytes.split(u8::is_ascii_whitespace).filter(|s| !s.is_empty());
    let Some(pid) = fields
        .next()
        .and_then(|v| std::str::from_utf8(v).ok())
        .and_then(|s| s.parse::<i32>().ok())
        .filter(|n| *n > 0)
        .and_then(Pid::from_raw)
    else {
        return Ok(false);
    };
    let Some(name) = fields.next() else { return Ok(false) };
    if name == host && test_kill_process(pid) == Err(rustix::io::Errno::SRCH) {
        return Ok(false);
    }
    if auto {
        return Ok(true);
    }
    Err(Error::invalid(format!(
        "gc is already running on machine '{}' pid {} (use --force if not)",
        String::from_utf8_lossy(name),
        pid.as_raw_pid()
    )))
}

struct Guard {
    path: PathBuf,
    stamp: Stamp,
}
impl Guard {
    fn take(path: &Path, host: &[u8], auto: bool) -> Result<Option<Self>> {
        let mut lock = Lock::take(path, FileMode::Normal)?;
        if active(path, host, auto)? {
            return Ok(None);
        }
        write!(lock, "{} ", std::process::id())
            .and_then(|()| lock.write_all(host))
            .map_err(|e| Error::io("write gc.pid", path, e))?;
        let meta = lock.file().metadata().map_err(|e| Error::io("stat gc.pid", path, e))?;
        lock.commit()?;
        use std::os::unix::fs::MetadataExt;
        let stamp = Stamp::get(path)?
            .filter(|s| s.device == meta.dev() && s.inode == meta.ino())
            .ok_or_else(|| Error::invalid("gc.pid changed"))?;
        Ok(Some(Self { path: path.to_owned(), stamp }))
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        if self.stamp.matches(&self.path) {
            let _ = fs::remove_file(&self.path);
        }
    }
}
