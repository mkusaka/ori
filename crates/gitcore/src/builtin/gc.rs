//! `git gc` and `git maintenance`. Ported from builtin/gc.c, which is
//! Copyright (c) 2007 James Bowes, and is based on git-gc.sh, which is
//! Copyright (c) 2006 Shawn O. Pearce.

mod schedule;

use crate::alloc::CommitRef;
use crate::commit::{COMMIT_NOT_FROM_GRAPH, list_iter, lookup_commit};
use crate::commit_graph::{
    COMMIT_GRAPH_WRITE_PROGRESS, COMMIT_GRAPH_WRITE_REACHABLE, CommitGraphWriteOptions, commit_graph_position,
    commit_graph_write,
};
use crate::config::{
    CONFIG_NOTHING_SET, ConfigSet, ValuePattern, git_config_bool, git_global_config, repo_config, repo_config_set,
    repo_config_set_multivar_in_file_gently,
};
use crate::cstdlib::{StrCase, strtoumax};
use crate::date::{parse_expiry_date, time_now};
use crate::dir::read_dir;
use crate::environment::git_default_config;
use crate::hook::run_hooks;
use crate::lockfile::{LOCK_DIE_ON_ERROR, LOCK_NO_DEREF, LockFile};
use crate::object::ObjectType;
use crate::object_file::for_each_loose_file_in_source;
use crate::odb::{
    ODB_OPTIMIZE_AUTO, ODB_OPTIMIZE_NO_REUSE_DELTAS, ODB_OPTIMIZE_VERBOSE, OptimizeOptions, OptimizeStrategy,
};
use crate::packfile::{PACKDIR_FILE_IDX, repo_packs};
use crate::pager::isatty;
use crate::parse_options::*;
use crate::parse_options_cb::{opt_force, opt_quiet};
use crate::path::repo_git_path;
use crate::reflog::{ExpireReflogPolicy, ReflogExpireOptions};
use crate::refs::{
    REFS_OPTIMIZE_AUTO, REFS_OPTIMIZE_PRUNE, Reference, ReflogExpiryPolicy, RefsOptimizeOpts, get_main_ref_store,
};
use crate::remote::{RemoteRef, for_each_remote};
use crate::repository::{Repository, the_repository};
use crate::rerere::rerere_gc_needed;
use crate::run_command::{ChildProcess, finish_command, run_command, start_command};
use crate::setup::daemonize;
use crate::stdio::{Stream, atexit, exit};
use crate::strbuf::{self, read_file, until_nul};
use crate::string_list::StringList;
use crate::tempfile::{Tempfile, register_tempfile};
use crate::trace2;
use crate::usage::{b, errno, set_errno, strerror};
use crate::worktree::should_prune_worktree;
use crate::wrapper::{fopen_read, fstat, gethostname, stat, unlink, unlink_or_warn, write_in_full};
use schedule::{maintenance_start, maintenance_stop};
use std::cell::{Cell, RefCell};
use std::ops::ControlFlow;
use std::rc::Rc;

/// `SEEN` of revision.h
const SEEN: u32 = 1 << 0;

type Args = Vec<Vec<u8>>;
type Prefix = Option<&'static [u8]>;

const GC_USAGE: &[&str] = &["git gc [<options>]"];

thread_local! {
    static LOG_LOCK: RefCell<LockFile> = const { RefCell::new(LockFile::new()) };
}

fn process_log_file() {
    LOG_LOCK.with_borrow_mut(|log_lock| match fstat(log_lock.fd()) {
        None => {
            // Perhaps there was an i/o error or another
            // unlikely situation.  Try to make a note of
            // this in gc.log along with any existing
            // messages.
            let saved_errno = errno();
            eprintf!(_("Failed to fstat {}: {}"), b(log_lock.path()), strerror(saved_errno));
            log_lock.commit();
            set_errno(saved_errno);
        }
        // There was some error recorded in the lock file
        Some(st) if st.st_size != 0 => _ = log_lock.commit(),
        Some(_) => {
            // No error, clean up any old gc.log
            unlink(&repo_git_path(the_repository(), "gc.log"));
            log_lock.rollback();
        }
    });
}

fn gc_config_is_timestamp_never(r: &'static Repository, var: &str) -> bool {
    let Some(Some(value)) = r.config_get_value(var) else { return false };
    match parse_expiry_date(&value) {
        Some(expire) => expire == 0,
        None => die!("failed to parse '{}' value '{}'", var, b(&value)),
    }
}

struct GcConfig {
    /// `None` if they are packed unless the repository is bare
    pack_refs: Option<bool>,
    prune_reflogs: bool,
    cruft_packs: bool,
    max_cruft_size: u64,
    aggressive_depth: i32,
    aggressive_window: i32,
    detach_auto: bool,
    gc_log_expire: Vec<u8>,
    prune_expire: Option<Vec<u8>>,
    prune_worktrees_expire: Vec<u8>,
    repack_expire_to: Option<Vec<u8>>,
}

impl Default for GcConfig {
    fn default() -> GcConfig {
        GcConfig {
            pack_refs: Some(true),
            prune_reflogs: true,
            cruft_packs: true,
            max_cruft_size: 0,
            aggressive_depth: 50,
            aggressive_window: 250,
            detach_auto: true,
            gc_log_expire: b"1.day.ago".to_vec(),
            prune_expire: Some(b"2.weeks.ago".to_vec()),
            prune_worktrees_expire: b"3.months.ago".to_vec(),
            repack_expire_to: None,
        }
    }
}

impl GcConfig {
    /// `gc_config()`
    fn read(&mut self, r: &'static Repository) {
        if let Some(value) = r.config_get_value("gc.packrefs") {
            self.pack_refs =
                (value.as_deref() != Some(b"notbare")).then(|| git_config_bool(b"gc.packrefs", value.as_deref()));
        }

        if gc_config_is_timestamp_never(r, "gc.reflogexpire")
            && gc_config_is_timestamp_never(r, "gc.reflogexpireunreachable")
        {
            self.prune_reflogs = false;
        }

        fn set<T>(dest: &mut T, value: Option<T>) {
            if let Some(value) = value {
                *dest = value;
            }
        }
        set(&mut self.aggressive_window, r.config_get_int("gc.aggressivewindow"));
        set(&mut self.aggressive_depth, r.config_get_int("gc.aggressivedepth"));
        set(&mut self.detach_auto, r.config_get_bool("gc.autodetach"));
        set(&mut self.cruft_packs, r.config_get_bool("gc.cruftpacks"));
        set(&mut self.max_cruft_size, r.config_get_ulong("gc.maxcruftsize"));
        set(&mut self.prune_expire, r.config_get_expiry("gc.pruneexpire").map(Some));
        set(&mut self.prune_worktrees_expire, r.config_get_expiry("gc.worktreepruneexpire"));
        set(&mut self.gc_log_expire, r.config_get_expiry("gc.logexpiry"));

        repo_config(Some(r), &mut git_default_config);
    }

    /// `OPTIMIZE_FIELDS_FROM_GC_CONFIG()`
    fn optimize_options(&self, strategy: OptimizeStrategy, aggressive: bool) -> OptimizeOptions {
        OptimizeOptions {
            strategy,
            flags: 0,
            prune_expire: self.prune_expire.clone(),
            expire_to: self.repack_expire_to.clone(),
            depth: if aggressive { self.aggressive_depth } else { 0 },
            window: if aggressive { self.aggressive_window } else { 0 },
            keep_largest_pack: Some(false),
            cruft_packs: self.cruft_packs,
            max_cruft_size: self.max_cruft_size,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
enum SchedulePriority {
    #[default]
    None,
    Weekly,
    Daily,
    Hourly,
}

fn parse_schedule(value: &[u8]) -> SchedulePriority {
    match value {
        v if v.strcaseeq(b"hourly") => SchedulePriority::Hourly,
        v if v.strcaseeq(b"daily") => SchedulePriority::Daily,
        v if v.strcaseeq(b"weekly") => SchedulePriority::Weekly,
        _ => SchedulePriority::None,
    }
}

#[derive(Default)]
struct MaintenanceRunOpts {
    tasks: Vec<&'static MaintenanceTask>,
    auto_flag: bool,
    detach: Option<bool>,
    quiet: bool,
}

fn git_child(args: &[&str]) -> ChildProcess {
    let mut child = ChildProcess::new();
    child.git_cmd = true;
    child.args(args);
    child
}

fn pack_refs_condition(r: &'static Repository, _cfg: &GcConfig) -> bool {
    // Check for all refs, similar to 'git refs optimize --all'.
    let mut included_refs = StringList::new();
    included_refs.append(b"*");
    let optimize_opts = RefsOptimizeOpts {
        flags: REFS_OPTIMIZE_PRUNE | REFS_OPTIMIZE_AUTO,
        excluded: &|_| false,
        includes: &included_refs,
    };
    get_main_ref_store(r).optimize_required(&optimize_opts).unwrap_or(false)
}

fn maintenance_task_pack_refs(opts: &MaintenanceRunOpts, _cfg: &GcConfig) -> i32 {
    let mut cmd = git_child(&["pack-refs", "--all", "--prune"]);
    if opts.auto_flag {
        cmd.arg("--auto");
    }
    run_command(&mut cmd)
}

fn reflog_expire_condition(r: &'static Repository, _cfg: &GcConfig) -> bool {
    let limit = match r.config_get_int("maintenance.reflog-expire.auto").unwrap_or(100) {
        0 => return false,
        limit if limit < 0 => return true,
        limit => limit,
    };

    let mut opts = ReflogExpireOptions::new(time_now() as u64);
    repo_config(Some(r), &mut |var, value, kvi| opts.config(var, value, kvi));
    opts.set_refname(b"HEAD");

    let mut policy = ExpireReflogPolicy::new(r, opts, false, false);
    let mut count = 0;
    get_main_ref_store(r).for_each_reflog_ent(b"HEAD", &mut |ent| {
        count += i32::from(policy.should_expire(ent));
        i32::from(count >= limit)
    });
    policy.cleanup();
    count >= limit
}

fn maintenance_task_reflog_expire(_opts: &MaintenanceRunOpts, _cfg: &GcConfig) -> i32 {
    run_command(&mut git_child(&["reflog", "expire", "--all"]))
}

fn maintenance_task_worktree_prune(_opts: &MaintenanceRunOpts, cfg: &GcConfig) -> i32 {
    let mut cmd = git_child(&["worktree", "prune", "--expire"]);
    cmd.arg(&cfg.prune_worktrees_expire);
    run_command(&mut cmd)
}

fn worktree_prune_condition(r: &'static Repository, cfg: &GcConfig) -> bool {
    let mut limit = r.config_get_int("maintenance.worktree-prune.auto").unwrap_or(1);
    if limit <= 0 {
        return limit < 0;
    }
    let Some(expiry_date) = parse_expiry_date(&cfg.prune_worktrees_expire) else { return false };
    let Some(mut dir) = read_dir(&repo_git_path(r, "worktrees")) else { return false };
    while limit != 0
        && let Some(entry) = dir.next()
    {
        limit -= i32::from(should_prune_worktree(r, &entry.name, expiry_date).is_err());
    }
    limit == 0
}

fn maintenance_task_rerere_gc(opts: &MaintenanceRunOpts, _cfg: &GcConfig) -> i32 {
    let mut cmd = git_child(&["rerere", "gc"]);
    if opts.auto_flag {
        cmd.arg("--skip-locked");
    }
    run_command(&mut cmd)
}

fn rerere_gc_condition(r: &'static Repository, _cfg: &GcConfig) -> bool {
    match r.config_get_int("maintenance.rerere-gc.auto").unwrap_or(512) {
        0 => false,                 // never prune
        limit if limit < 0 => true, // always prune
        limit => rerere_gc_needed(r, limit as usize),
    }
}

/// macOS does not define HOST_NAME_MAX, which leaves the default of
/// git-compat-util.h.
const HOST_NAME_MAX: usize = if cfg!(target_os = "linux") { 64 } else { 256 };

/// `fscanf(fp, "%ju %<HOST_NAME_MAX>s", ...)`: reads a process id and a host
/// name.
fn scan_pidfile(contents: &[u8]) -> Option<(u64, Vec<u8>)> {
    let (pid, len) = strtoumax(contents);
    let is_space = |c: &u8| matches!(c, b' ' | b'\t'..=b'\r');
    let host = contents[len..].split(is_space).find(|word| !word.is_empty())?;
    (len != 0).then(|| (pid, until_nul(&host[..host.len().min(HOST_NAME_MAX)]).to_vec()))
}

/// Returns the host name and process that are running the gc if it is locked.
fn lock_repo_for_gc(r: &'static Repository, pidfile: &mut Option<Tempfile>, force: bool) -> Option<(Vec<u8>, u64)> {
    if pidfile.as_ref().is_some_and(Tempfile::is_active) {
        // already locked
        return None;
    }

    let my_host = gethostname().unwrap_or_else(|| b"unknown".to_vec());
    let pidfile_path = repo_git_path(r, "gc.pid");
    let mut lock = LockFile::new();
    let fd = lock.hold(r, &pidfile_path, LOCK_DIE_ON_ERROR);
    if !force {
        let mut contents = Vec::new();
        // 12 hour limit is very generous as gc should
        // never take that long. On the other hand we
        // don't really need a strict limit here,
        // running gc --auto one day late is not a big
        // problem. --force can be used in manual gc
        // after the user verifies that no gc is
        // running.
        let fp = fopen_read(&pidfile_path);
        if let Some(open) = &fp
            && fstat(open.fd()).is_some_and(|st| time_now() - st.st_mtime <= 12 * 3600)
            && strbuf::read(&mut contents, open.fd(), 0) >= 0
            && let Some((pid, locking_host)) = scan_pidfile(&contents)
            // be gentle to concurrent "gc" on remote hosts
            // SAFETY: signal 0 only checks for the process.
            && (locking_host != my_host || unsafe { libc::kill(pid as i32, 0) } == 0 || errno() == libc::EPERM)
        {
            drop(fp);
            lock.rollback();
            return Some((locking_host, pid));
        }
    }

    _ = write_in_full(fd, &xstrfmt!("{} {}", std::process::id(), b(&my_host)));
    lock.commit();
    *pidfile = Some(register_tempfile(&pidfile_path));
    None
}

/// Breaks with the result of the command if gc should not proceed: due to an
/// error in the last run, or while reading gc.log.
fn report_last_gc_error(r: &'static Repository, gc_log_expire_time: u64) -> ControlFlow<i32> {
    let gc_log_path = repo_git_path(r, "gc.log");
    let Some(st) = stat(&gc_log_path) else {
        return if errno() == libc::ENOENT {
            ControlFlow::Continue(())
        } else {
            ControlFlow::Break(die_message_errno!("cannot stat '{}'", b(&gc_log_path)))
        };
    };
    if (st.st_mtime as u64) < gc_log_expire_time {
        return ControlFlow::Continue(());
    }

    let mut contents = Vec::new();
    if read_file(&mut contents, &gc_log_path) < 0 {
        return ControlFlow::Break(die_message_errno!("cannot read '{}'", b(&gc_log_path)));
    }
    if contents.is_empty() {
        return ControlFlow::Continue(());
    }
    // A previous gc failed.  Report the error, and don't
    // bother with an automatic gc run since it is likely
    // to fail in the same way.
    warning!(
        "The last gc run reported the following. Please correct the root cause\n\
         and remove {}\n\
         Automatic cleanup will not be performed until the file is removed.\n\n\
         {}",
        b(&gc_log_path),
        b(&contents)
    );
    ControlFlow::Break(0)
}

fn gc_foreground_tasks(opts: &MaintenanceRunOpts, cfg: &GcConfig) -> i32 {
    if cfg.pack_refs != Some(false) && maintenance_task_pack_refs(opts, cfg) != 0 {
        return error!("failed to run {}", "pack-refs");
    }
    if cfg.prune_reflogs && maintenance_task_reflog_expire(opts, cfg) != 0 {
        return error!("failed to run {}", "reflog");
    }
    0
}

fn maintenance_task_odb(
    r: &'static Repository,
    opts: &MaintenanceRunOpts,
    cfg: &GcConfig,
    keep_largest_pack: Option<bool>,
    aggressive: bool,
) -> i32 {
    let mut flags = 0;
    if opts.auto_flag {
        flags |= ODB_OPTIMIZE_AUTO;
    }
    if !opts.quiet {
        flags |= ODB_OPTIMIZE_VERBOSE;
    }
    if aggressive {
        flags |= ODB_OPTIMIZE_NO_REUSE_DELTAS;
    }
    let odb_opts = cfg.optimize_options(OptimizeStrategy::Incremental, aggressive);
    r.objects().optimize(&OptimizeOptions { flags, keep_largest_pack, ..odb_opts })
}

pub fn cmd_gc(mut args: Args, prefix: Prefix, _repo: Option<&'static Repository>) -> i32 {
    let quiet = Cell::new(false);
    let auto_flag = Cell::new(false);
    let detach = Cell::new(None);
    let aggressive = Cell::new(false);
    let force = Cell::new(false);
    let keep_largest_pack = Cell::new(None);
    let skip_foreground_tasks = Cell::new(false);
    let prune_expire_arg = RefCell::new(None);
    let cfg = RefCell::new(GcConfig::default());
    let options = [
        opt_quiet(&quiet, "suppress progress reporting"),
        opt_callback(0, "prune", "date", "prune unreferenced objects", |_, arg, unset| {
            // Without a date, the configured one is used.
            prune_expire_arg.replace(if unset { Some(None) } else { arg.map(|arg| Some(arg.to_vec())) });
            0
        })
        .flags(PARSE_OPT_OPTARG),
        opt_bool(
            0,
            "cruft",
            Field { owner: &cfg, get: |cfg: &mut GcConfig| &mut cfg.cruft_packs },
            "pack unreferenced objects separately",
        ),
        opt_unsigned(
            0,
            "max-cruft-size",
            Field { owner: &cfg, get: |cfg: &mut GcConfig| &mut cfg.max_cruft_size },
            "with --cruft, limit the size of new cruft packs",
        ),
        opt_bool(0, "aggressive", &aggressive, "be more thorough (increased runtime)"),
        opt_bool(0, "auto", &auto_flag, "enable auto-gc mode").flags(PARSE_OPT_NOCOMPLETE),
        opt_bool(0, "detach", &detach, "perform garbage collection in the background"),
        opt_bool(0, "force", &force, "force running gc even if there may be another gc running")
            .flags(PARSE_OPT_NOCOMPLETE),
        opt_bool(0, "keep-largest-pack", &keep_largest_pack, "repack all other packs except the largest pack"),
        opt_string(
            0,
            "expire-to",
            Field { owner: &cfg, get: |cfg: &mut GcConfig| &mut cfg.repack_expire_to },
            "dir",
            "pack prefix to store a pack containing pruned objects",
        ),
        opt_hidden_bool(
            0,
            "skip-foreground-tasks",
            &skip_foreground_tasks,
            "skip maintenance tasks typically done in the foreground",
        ),
    ];

    show_usage_with_options_if_asked(&args, GC_USAGE, &options);

    let r = the_repository();
    let mut config = GcConfig::default();
    config.read(r);
    let gc_log_expire_time = parse_expiry_date(&config.gc_log_expire)
        .unwrap_or_else(|| die!("failed to parse gc.logExpiry value {}", b(&config.gc_log_expire)));
    config.pack_refs.get_or_insert_with(|| !r.is_bare());
    cfg.replace(config);

    parse_options(&mut args, prefix, &options, GC_USAGE, 0);
    if !args.is_empty() {
        usage_with_options(GC_USAGE, &options);
    }
    drop(options);
    let mut cfg = cfg.into_inner();
    let (force, skip_foreground_tasks) = (force.get(), skip_foreground_tasks.get());
    let mut opts = MaintenanceRunOpts {
        auto_flag: auto_flag.get(),
        detach: detach.get(),
        quiet: quiet.get(),
        ..Default::default()
    };

    if let Some(prune_expire) = prune_expire_arg.into_inner() {
        cfg.prune_expire = prune_expire;
    }
    if let Some(expire) = &cfg.prune_expire
        && parse_expiry_date(expire).is_none()
    {
        die!("failed to parse prune expiry value {}", b(expire));
    }

    if opts.auto_flag {
        if cfg.detach_auto {
            opts.detach.get_or_insert(true);
        }

        // Auto-gc should be least intrusive as possible.
        let optimize_opts = cfg.optimize_options(OptimizeStrategy::Incremental, false);
        if !r.objects().optimize_required(&optimize_opts) || run_hooks(Some(r), "pre-auto-gc") != 0 {
            return 0;
        }

        if !opts.quiet {
            if opts.detach == Some(true) {
                eprintf!(_("Auto packing the repository in background for optimum performance.\n"));
            } else {
                eprintf!(_("Auto packing the repository for optimum performance.\n"));
            }
            eprintf!(_("See \"git help gc\" for manual housekeeping.\n"));
        }
    }

    let mut pidfile = None;
    let daemonized = opts.detach == Some(true);
    if daemonized {
        // Like in C, the result does not reach the caller.
        if report_last_gc_error(r, gc_log_expire_time).is_break() {
            return 0;
        }

        if !skip_foreground_tasks {
            if lock_repo_for_gc(r, &mut pidfile, force).is_some() {
                return 0;
            }
            if gc_foreground_tasks(&opts, &cfg) < 0 {
                exit(128);
            }
            if let Some(mut pidfile) = pidfile.take() {
                pidfile.delete();
            }
        }

        daemonize();
    }

    if let Some((name, pid)) = lock_repo_for_gc(r, &mut pidfile, force) {
        if opts.auto_flag {
            return 0; // be quiet on --auto
        }
        die!("gc is already running on machine '{}' pid {} (use --force if not)", b(&name), pid);
    }

    if daemonized {
        LOG_LOCK.with_borrow_mut(|log_lock| {
            let fd = log_lock.hold(r, &repo_git_path(r, "gc.log"), LOCK_DIE_ON_ERROR);
            // SAFETY: both descriptors are only numbers here.
            unsafe { libc::dup2(fd, 2) };
        });
        atexit(process_log_file);
    }

    if opts.detach != Some(true) && !skip_foreground_tasks {
        gc_foreground_tasks(&opts, &cfg);
    }

    if maintenance_task_worktree_prune(&opts, &cfg) != 0 {
        die!("failed to run {}", "worktree");
    }

    if maintenance_task_rerere_gc(&opts, &cfg) != 0 {
        die!("failed to run {}", "rerere");
    }

    if maintenance_task_odb(r, &opts, &cfg, keep_largest_pack.get(), aggressive.get()) != 0 {
        exit(128);
    }

    let pack_garbage = Rc::new(RefCell::new(Vec::new()));
    let report = pack_garbage.clone();
    crate::odb::source_packed::set_report_garbage(Some(Rc::new(move |seen_bits, path: &[u8]| {
        if seen_bits == PACKDIR_FILE_IDX {
            report.borrow_mut().push(path.to_vec());
        }
    })));
    r.objects().reprepare();
    let pack_garbage = pack_garbage.take();
    if !pack_garbage.is_empty() {
        r.objects().close();
        pack_garbage.iter().for_each(|path| _ = unlink_or_warn(path));
    }

    if r.settings().gc_write_commit_graph {
        let mut flags = COMMIT_GRAPH_WRITE_REACHABLE;
        if !opts.quiet && !daemonized {
            flags |= COMMIT_GRAPH_WRITE_PROGRESS;
        }
        let write_opts = CommitGraphWriteOptions { flags, ..Default::default() };
        commit_graph_write(r, r.objects().source().base().path(), &write_opts);
    }

    if !daemonized {
        unlink(&repo_git_path(r, "gc.log"));
    }
    0
}

/// Counts commits that are not in the commit-graph. Stops when there are enough.
fn dfs_on_ref(r: &'static Repository, ref_: &Reference<'_>, num_not_in_graph: &mut i32, limit: i32) -> i32 {
    let maybe_peeled = ref_.get_peeled_oid(r).unwrap_or(ref_.oid);
    if r.objects().object_type(&maybe_peeled) != Some(ObjectType::Commit) {
        return 0;
    }
    let Some(commit) = lookup_commit(r, &maybe_peeled).filter(|commit| !commit.object.has(SEEN)) else { return 0 };
    commit.object.set_flags(SEEN);

    let in_graph = |commit: CommitRef| commit.parse(r) != 0 || commit_graph_position(commit) != COMMIT_NOT_FROM_GRAPH;
    if in_graph(commit) {
        return 0;
    }

    *num_not_in_graph += 1;
    if *num_not_in_graph >= limit {
        return 1;
    }

    let mut stack = vec![commit];
    while let Some(commit) = stack.pop() {
        for parent in list_iter(commit.parents()) {
            if in_graph(parent) || parent.object.has(SEEN) {
                continue;
            }
            parent.object.set_flags(SEEN);
            *num_not_in_graph += 1;
            if *num_not_in_graph >= limit {
                return 1;
            }
            stack.push(parent);
        }
    }
    0
}

fn should_write_commit_graph(r: &'static Repository, _cfg: &GcConfig) -> bool {
    let limit = match r.config_get_int("maintenance.commit-graph.auto").unwrap_or(100) {
        0 => return false,
        limit if limit < 0 => return true,
        limit => limit,
    };
    let mut num_not_in_graph = 0;
    let result = get_main_ref_store(r).for_each_ref(&mut |ref_| dfs_on_ref(r, ref_, &mut num_not_in_graph, limit));
    r.parsed_objects.clear_commit_marks(SEEN);
    result != 0
}

fn progress_arg(opts: &MaintenanceRunOpts) -> &'static str {
    if opts.quiet { "--no-progress" } else { "--progress" }
}

fn maintenance_task_commit_graph(opts: &MaintenanceRunOpts, _cfg: &GcConfig) -> i32 {
    let r = the_repository();
    if !r.settings().core_commit_graph {
        return 0;
    }
    let mut child = git_child(&["commit-graph", "write", "--split", "--reachable", progress_arg(opts)]);
    child.close_odb = Some(r);
    if run_command(&mut child) != 0 {
        error!("failed to write commit-graph");
        return 1;
    }
    0
}

fn fetch_remote(remote: RemoteRef, opts: &MaintenanceRunOpts) -> i32 {
    if remote.skip_default_update.get() {
        return 0;
    }
    let mut child = git_child(&["fetch"]);
    child.arg(remote.name);
    child.args(["--prefetch", "--prune", "--no-tags", "--no-write-fetch-head", "--recurse-submodules=no"]);
    if opts.quiet {
        child.arg("--quiet");
    }
    i32::from(run_command(&mut child) != 0)
}

fn maintenance_task_prefetch(opts: &MaintenanceRunOpts, _cfg: &GcConfig) -> i32 {
    if for_each_remote(&mut |remote| fetch_remote(remote, opts)) != 0 {
        error!("failed to prefetch remotes");
        return 1;
    }
    0
}

fn maintenance_task_gc_background(opts: &MaintenanceRunOpts, _cfg: &GcConfig) -> i32 {
    let mut child = git_child(&["gc"]);
    child.close_odb = Some(the_repository());
    if opts.auto_flag {
        child.arg("--auto");
    }
    child.arg(if opts.quiet { "--quiet" } else { "--no-quiet" });
    child.args(["--no-detach", "--skip-foreground-tasks"]);
    run_command(&mut child)
}

fn gc_condition(r: &'static Repository, cfg: &GcConfig) -> bool {
    r.objects().optimize_required(&cfg.optimize_options(OptimizeStrategy::Incremental, false))
}

fn prune_packed(opts: &MaintenanceRunOpts) -> i32 {
    let mut child = git_child(&["prune-packed"]);
    if opts.quiet {
        child.arg("--quiet");
    }
    i32::from(run_command(&mut child) != 0)
}

fn loose_object_auto_condition(r: &'static Repository, _cfg: &GcConfig) -> bool {
    let limit = match r.config_get_int("maintenance.loose-objects.auto").unwrap_or(100) {
        0 => return false,
        limit if limit < 0 => return true,
        limit => limit,
    };
    let mut count = 0;
    let mut loose_object_count = |_: &_, _: &[u8]| {
        count += 1;
        i32::from(count >= limit)
    };
    for_each_loose_file_in_source(r.objects().source(), Some(&mut loose_object_count), None, None) != 0
}

fn pack_loose(opts: &MaintenanceRunOpts) -> i32 {
    let r = the_repository();
    let source = r.objects().source();

    // Do not start pack-objects process
    // if there are no loose objects.
    if for_each_loose_file_in_source(source, Some(&mut |_, _| 1), None, None) == 0 {
        return 0;
    }

    let mut pack_proc = git_child(&["pack-objects", if opts.quiet { "--quiet" } else { "--no-quiet" }]);
    pack_proc.arg([source.base().path(), b"/pack/loose"].concat());
    pack_proc.in_ = -1;

    // git-pack-objects(1) ends up writing the pack hash to stdout, which
    // we do not care for.
    pack_proc.out = -1;

    if start_command(&mut pack_proc) != 0 {
        error!("failed to start 'git pack-objects' process");
        return 1;
    }

    let mut in_ = Stream::from_fd(pack_proc.in_);
    // If configured as 0, then remove limit.
    let batch_size = match r.config_get_int("maintenance.loose-objects.batchSize").unwrap_or(50000) {
        0 => i32::MAX,
        size => size,
    };
    let mut count = 0;
    let mut write_loose_object_to_stdin = |oid: &_, _: &[u8]| {
        in_.printf(format_args!("{}\n", oid));
        count += 1;
        // Without a limit, this will return 0 always.
        i32::from(batch_size != i32::MAX && count >= batch_size)
    };
    for_each_loose_file_in_source(source, Some(&mut write_loose_object_to_stdin), None, None);
    in_.close();

    if finish_command(&mut pack_proc) != 0 {
        error!("failed to finish 'git pack-objects' process");
        return 1;
    }
    0
}

fn maintenance_task_loose_objects(opts: &MaintenanceRunOpts, _cfg: &GcConfig) -> i32 {
    i32::from(prune_packed(opts) != 0 || pack_loose(opts) != 0)
}

fn incremental_repack_auto_condition(r: &'static Repository, _cfg: &GcConfig) -> bool {
    if !r.settings().core_multi_pack_index {
        return false;
    }
    match r.config_get_int("maintenance.incremental-repack.auto").unwrap_or(10) {
        0 => false,
        limit if limit < 0 => true,
        limit => repo_packs(r).iter().filter(|p| !p.multi_pack_index.get()).count() >= limit as usize,
    }
}

/// Selects a size that is one more than that of the second largest pack-file.
///
/// The "auto" value is special: we optimize for one large pack-file (i.e. from a
/// clone) and expect the rest to be small and they can be repacked quickly. This
/// ensures that we will repack at least two packs if there are three or more
/// packs.
fn get_auto_pack_size(r: &'static Repository) -> i64 {
    r.objects().reprepare();
    let (mut max_size, mut second_largest_size) = (0, 0);
    for p in repo_packs(r) {
        let size = p.pack_size.get();
        if size > max_size {
            second_largest_size = max_size;
            max_size = size;
        } else if size > second_largest_size {
            second_largest_size = size;
        }
    }
    // But limit ourselves to a batch size of 2g
    (second_largest_size + 1).min(i64::from(i32::MAX))
}

fn maintenance_task_incremental_repack(opts: &MaintenanceRunOpts, _cfg: &GcConfig) -> i32 {
    let r = the_repository();
    if !r.settings().core_multi_pack_index {
        warning!("skipping incremental-repack task because core.multiPackIndex is disabled");
        return 0;
    }

    if run_command(&mut git_child(&["multi-pack-index", "write", progress_arg(opts)])) != 0 {
        error!("failed to write multi-pack-index");
        return 1;
    }

    let mut child = git_child(&["multi-pack-index", "expire", progress_arg(opts)]);
    child.close_odb = Some(r);
    if run_command(&mut child) != 0 {
        error!("'git multi-pack-index expire' failed");
        return 1;
    }

    let mut child = git_child(&["multi-pack-index", "repack", progress_arg(opts)]);
    child.close_odb = Some(r);
    child.arg(xstrfmt!("--batch-size={}", get_auto_pack_size(r)));
    if run_command(&mut child) != 0 {
        error!("'git multi-pack-index repack' failed");
        return 1;
    }
    0
}

fn maintenance_task_geometric_repack(opts: &MaintenanceRunOpts, cfg: &GcConfig) -> i32 {
    let mut odb_opts = cfg.optimize_options(OptimizeStrategy::Geometric, false);
    if !opts.quiet {
        odb_opts.flags |= ODB_OPTIMIZE_VERBOSE;
    }
    the_repository().objects().optimize(&odb_opts)
}

fn geometric_repack_auto_condition(r: &'static Repository, cfg: &GcConfig) -> bool {
    r.objects().optimize_required(&cfg.optimize_options(OptimizeStrategy::Geometric, false))
}

type MaintenanceTaskFn = fn(&MaintenanceRunOpts, &GcConfig) -> i32;

struct MaintenanceTask {
    name: &'static str,
    /// Work that will be executed before detaching. This should not include
    /// tasks that may run for an extended amount of time as it does cause
    /// auto-maintenance to block until foreground tasks have been run.
    foreground: Option<MaintenanceTaskFn>,
    /// Work that will be executed after detaching. When not detaching the
    /// work will be run in the foreground, as well.
    background: Option<MaintenanceTaskFn>,
    /// Whether the task should run.
    auto_condition: Option<fn(&'static Repository, &GcConfig) -> bool>,
}

const TASK_PREFETCH: usize = 0;
const TASK_LOOSE_OBJECTS: usize = 1;
const TASK_INCREMENTAL_REPACK: usize = 2;
const TASK_GEOMETRIC_REPACK: usize = 3;
const TASK_GC: usize = 4;
const TASK_COMMIT_GRAPH: usize = 5;
const TASK_PACK_REFS: usize = 6;
const TASK_REFLOG_EXPIRE: usize = 7;
const TASK_WORKTREE_PRUNE: usize = 8;
const TASK_RERERE_GC: usize = 9;

/// In the order of the `TASK_*` constants.
static TASKS: [MaintenanceTask; 10] = [
    MaintenanceTask {
        name: "prefetch",
        foreground: None,
        background: Some(maintenance_task_prefetch),
        auto_condition: None,
    },
    MaintenanceTask {
        name: "loose-objects",
        foreground: None,
        background: Some(maintenance_task_loose_objects),
        auto_condition: Some(loose_object_auto_condition),
    },
    MaintenanceTask {
        name: "incremental-repack",
        foreground: None,
        background: Some(maintenance_task_incremental_repack),
        auto_condition: Some(incremental_repack_auto_condition),
    },
    MaintenanceTask {
        name: "geometric-repack",
        foreground: None,
        background: Some(maintenance_task_geometric_repack),
        auto_condition: Some(geometric_repack_auto_condition),
    },
    MaintenanceTask {
        name: "gc",
        foreground: Some(gc_foreground_tasks),
        background: Some(maintenance_task_gc_background),
        auto_condition: Some(gc_condition),
    },
    MaintenanceTask {
        name: "commit-graph",
        foreground: None,
        background: Some(maintenance_task_commit_graph),
        auto_condition: Some(should_write_commit_graph),
    },
    MaintenanceTask {
        name: "pack-refs",
        foreground: Some(maintenance_task_pack_refs),
        background: None,
        auto_condition: Some(pack_refs_condition),
    },
    MaintenanceTask {
        name: "reflog-expire",
        foreground: Some(maintenance_task_reflog_expire),
        background: None,
        auto_condition: Some(reflog_expire_condition),
    },
    MaintenanceTask {
        name: "worktree-prune",
        foreground: None,
        background: Some(maintenance_task_worktree_prune),
        auto_condition: Some(worktree_prune_condition),
    },
    MaintenanceTask {
        name: "rerere-gc",
        foreground: None,
        background: Some(maintenance_task_rerere_gc),
        auto_condition: Some(rerere_gc_condition),
    },
];

/// `maybe_run_task()`: `auto_gc_hook` is whether the pre-auto-gc hook allows to
/// run the tasks, once it has been asked. Returns true on failure.
fn maybe_run_task(
    task: &MaintenanceTask,
    repo: &'static Repository,
    opts: &MaintenanceRunOpts,
    cfg: &GcConfig,
    foreground: bool,
    auto_gc_hook: &mut Option<bool>,
) -> bool {
    let (fn_, region) =
        if foreground { (task.foreground, "maintenance foreground") } else { (task.background, "maintenance") };
    let Some(fn_) = fn_ else { return false };
    if opts.auto_flag
        && (*auto_gc_hook == Some(false)
            || !task.auto_condition.is_some_and(|condition| condition(repo, cfg))
            || !*auto_gc_hook.get_or_insert_with(|| run_hooks(Some(repo), "pre-auto-gc") == 0))
    {
        return false;
    }

    trace2::region_enter(region, task.name, Some(repo));
    let failed = fn_(opts, cfg) != 0;
    if failed {
        error!("task '{}' failed", task.name);
    }
    trace2::region_leave(region, task.name, Some(repo));
    failed
}

fn maintenance_run_tasks(opts: &MaintenanceRunOpts, cfg: &GcConfig) -> i32 {
    let r = the_repository();
    let lock_path = [r.objects().source().base().path(), b"/maintenance"].concat();
    let mut lk = LockFile::new();
    if lk.hold(r, &lock_path, LOCK_NO_DEREF) < 0 {
        // Another maintenance command is running.
        //
        // If --auto was provided, then it is likely due to a
        // recursive process stack. Do not report an error in
        // that case.
        if !opts.auto_flag && !opts.quiet {
            warning!("lock file '{}' exists, skipping maintenance", b(&lock_path));
        }
        return 0;
    }

    let mut result = false;
    let mut auto_gc_hook = None;
    for task in &opts.tasks {
        result |= maybe_run_task(task, r, opts, cfg, true, &mut auto_gc_hook);
    }

    if opts.detach == Some(true) {
        trace2::region_enter("maintenance", "detach", Some(r));
        daemonize();
        trace2::region_leave("maintenance", "detach", Some(r));
    }

    for task in &opts.tasks {
        result |= maybe_run_task(task, r, opts, cfg, false, &mut auto_gc_hook);
    }

    lk.rollback();
    i32::from(result)
}

/// As invoked via `git maintenance run --schedule=`.
const MAINTENANCE_TYPE_SCHEDULED: u32 = 1 << 0;
/// As invoked via `git maintenance run` and with `--auto`.
const MAINTENANCE_TYPE_MANUAL: u32 = 1 << 1;

/// The types and the schedule of each task that has any.
type MaintenanceStrategy = &'static [(usize, u32, SchedulePriority)];

const NONE_STRATEGY: MaintenanceStrategy = &[];

const GC_STRATEGY: MaintenanceStrategy =
    &[(TASK_GC, MAINTENANCE_TYPE_MANUAL | MAINTENANCE_TYPE_SCHEDULED, SchedulePriority::Daily)];

const INCREMENTAL_STRATEGY: MaintenanceStrategy = &[
    (TASK_COMMIT_GRAPH, MAINTENANCE_TYPE_SCHEDULED, SchedulePriority::Hourly),
    (TASK_PREFETCH, MAINTENANCE_TYPE_SCHEDULED, SchedulePriority::Hourly),
    (TASK_INCREMENTAL_REPACK, MAINTENANCE_TYPE_SCHEDULED, SchedulePriority::Daily),
    (TASK_LOOSE_OBJECTS, MAINTENANCE_TYPE_SCHEDULED, SchedulePriority::Daily),
    (TASK_PACK_REFS, MAINTENANCE_TYPE_SCHEDULED, SchedulePriority::Weekly),
    // Historically, the "incremental" strategy was only available
    // in the context of scheduled maintenance when set up via
    // "maintenance.strategy". We have later expanded that config
    // to also cover manual maintenance.
    //
    // To retain backwards compatibility with the previous status
    // quo we thus run git-gc(1) in case manual maintenance was
    // requested. This is the same as the default strategy, which
    // would have been in use beforehand.
    (TASK_GC, MAINTENANCE_TYPE_MANUAL, SchedulePriority::None),
];

const GEOMETRIC_STRATEGY: MaintenanceStrategy = &[
    (TASK_COMMIT_GRAPH, MAINTENANCE_TYPE_SCHEDULED | MAINTENANCE_TYPE_MANUAL, SchedulePriority::Hourly),
    (TASK_GEOMETRIC_REPACK, MAINTENANCE_TYPE_SCHEDULED | MAINTENANCE_TYPE_MANUAL, SchedulePriority::Daily),
    (TASK_PACK_REFS, MAINTENANCE_TYPE_SCHEDULED | MAINTENANCE_TYPE_MANUAL, SchedulePriority::Daily),
    (TASK_RERERE_GC, MAINTENANCE_TYPE_SCHEDULED | MAINTENANCE_TYPE_MANUAL, SchedulePriority::Weekly),
    (TASK_REFLOG_EXPIRE, MAINTENANCE_TYPE_SCHEDULED | MAINTENANCE_TYPE_MANUAL, SchedulePriority::Weekly),
    (TASK_WORKTREE_PRUNE, MAINTENANCE_TYPE_SCHEDULED | MAINTENANCE_TYPE_MANUAL, SchedulePriority::Weekly),
];

fn parse_maintenance_strategy(name: &[u8]) -> MaintenanceStrategy {
    match name {
        v if v.strcaseeq(b"incremental") => INCREMENTAL_STRATEGY,
        v if v.strcaseeq(b"gc") => GC_STRATEGY,
        v if v.strcaseeq(b"geometric") => GEOMETRIC_STRATEGY,
        _ => die!("unknown maintenance strategy: '{}'", b(name)),
    }
}

/// `initialize_task_config()`: returns the tasks to run.
fn initialize_task_config(
    r: &'static Repository,
    schedule: SchedulePriority,
    selected_tasks: &[(Vec<u8>, &'static MaintenanceTask)],
) -> Vec<&'static MaintenanceTask> {
    // In case the user has asked us to run tasks explicitly we only use
    // those specified tasks. Specifically, we do _not_ want to consult the
    // config or maintenance strategy.
    if !selected_tasks.is_empty() {
        return selected_tasks.iter().map(|(_, task)| *task).collect();
    }

    // Otherwise, the strategy depends on whether we run as part of a
    // scheduled job or not:
    //
    //   - Scheduled maintenance does not perform any housekeeping by
    //     default, but requires the user to pick a maintenance strategy.
    //
    //   - Unscheduled maintenance uses our default strategy.
    //
    // Both of these are affected by the gitconfig though, which may
    // override specific aspects of our strategy. Furthermore, both
    // strategies can be overridden by setting "maintenance.strategy".
    let scheduled = schedule != SchedulePriority::None;
    let (mut strategy, type_) = if scheduled {
        (NONE_STRATEGY, MAINTENANCE_TYPE_SCHEDULED)
    } else {
        (GEOMETRIC_STRATEGY, MAINTENANCE_TYPE_MANUAL)
    };
    if let Some(name) = r.config_get_string_tmp("maintenance.strategy") {
        strategy = parse_maintenance_strategy(&name);
    }

    let mut tasks = Vec::new();
    for (i, task) in TASKS.iter().enumerate() {
        let (mut enabled, mut priority) = strategy
            .iter()
            .find(|(task, ..)| *task == i)
            .map_or((false, SchedulePriority::None), |&(_, types, priority)| (types & type_ != 0, priority));
        if let Some(value) = r.config_get_bool(format!("maintenance.{}.enabled", task.name)) {
            enabled = value;
        }
        if !enabled {
            continue;
        }
        if scheduled {
            if let Some(value) = r.config_get_string_tmp(format!("maintenance.{}.schedule", task.name)) {
                priority = parse_schedule(&value);
            }
            if priority < schedule {
                continue;
            }
        }
        tasks.push(task);
    }
    tasks
}

fn opt_task<'a>(selected_tasks: &'a RefCell<Vec<(Vec<u8>, &'static MaintenanceTask)>>, help: &'a str) -> Opt<'a> {
    opt_callback(0, "task", "task", help, |_, arg, _| {
        let arg = arg.unwrap_or_default();
        let Some(task) = TASKS.iter().find(|task| task.name.as_bytes().strcaseeq(arg)) else {
            error!("'{}' is not a valid task", b(arg));
            return 1;
        };
        let mut selected_tasks = selected_tasks.borrow_mut();
        if selected_tasks.iter().any(|(name, _)| name == arg) {
            error!("task '{}' cannot be selected multiple times", b(arg));
            return 1;
        }
        selected_tasks.push((arg.to_vec(), task));
        0
    })
    .flags(PARSE_OPT_NONEG)
}

fn maintenance_run(mut args: Args, prefix: Prefix) -> i32 {
    const USAGE: &[&str] = &["git maintenance run [--auto] [--[no-]quiet] [--task=<task>] [--schedule]"];
    let auto_flag = Cell::new(false);
    let detach = Cell::new(None);
    let schedule = Cell::new(SchedulePriority::None);
    let quiet = Cell::new(!isatty(2));
    let selected_tasks = RefCell::default();
    let options = [
        opt_bool(0, "auto", &auto_flag, "run tasks based on the state of the repository"),
        opt_bool(0, "detach", &detach, "perform maintenance in the background"),
        opt_callback(0, "schedule", "frequency", "run tasks based on frequency", |_, arg, unset| {
            if unset {
                die!("--no-schedule is not allowed");
            }
            let arg = arg.unwrap_or_default();
            schedule.set(parse_schedule(arg));
            if schedule.get() == SchedulePriority::None {
                die!("unrecognized --schedule argument '{}'", b(arg));
            }
            0
        }),
        opt_bool(0, "quiet", &quiet, "do not report progress or other information over stderr"),
        opt_task(&selected_tasks, "run a specific task"),
    ];
    parse_options(&mut args, prefix, &options, USAGE, PARSE_OPT_STOP_AT_NON_OPTION);

    let schedule = schedule.get();
    let scheduled = (schedule != SchedulePriority::None, "--schedule=");
    die_for_incompatible_opts(&[(auto_flag.get(), "--auto"), scheduled]);
    die_for_incompatible_opts(&[(!selected_tasks.borrow().is_empty(), "--task="), scheduled]);

    let r = the_repository();
    let mut cfg = GcConfig::default();
    cfg.read(r);
    let tasks = initialize_task_config(r, schedule, &selected_tasks.borrow());

    if !args.is_empty() {
        usage_with_options(USAGE, &options);
    }
    let opts = MaintenanceRunOpts { tasks, auto_flag: auto_flag.get(), detach: detach.get(), quiet: quiet.get() };
    maintenance_run_tasks(&opts, &cfg)
}

fn get_maintpath(r: &'static Repository) -> Vec<u8> {
    crate::abspath::realpath(r.work_tree().unwrap_or(r.git_dir()))
}

const REPO_KEY: &str = "maintenance.repo";

/// Whether the repository is among the values of `maintenance.repo`.
fn is_registered(list: Result<Option<Vec<Vec<u8>>>, i32>, maintpath: &[u8]) -> bool {
    list.ok().flatten().is_some_and(|list| list.iter().any(|path| path == maintpath))
}

fn maintenance_register(mut args: Args, prefix: Prefix) -> i32 {
    const USAGE: &[&str] = &["git maintenance register [--config-file <path>]"];
    let r = the_repository();
    let config_file = RefCell::new(None);
    let options = [opt_string(0, "config-file", &config_file, "file", "use given config file")];
    let maintpath = get_maintpath(r);
    parse_options(&mut args, prefix, &options, USAGE, 0);
    if !args.is_empty() {
        usage_with_options(USAGE, &options);
    }
    drop(options);

    // Disable foreground maintenance
    repo_config_set(r, b"maintenance.auto", Some(b"false"));

    // Set maintenance strategy, if unset
    if !r.config_has("maintenance.strategy") {
        repo_config_set(r, b"maintenance.strategy", Some(b"incremental"));
    }

    if !is_registered(r.config_get_string_multi(REPO_KEY), &maintpath) {
        let config_file = config_file.into_inner().or_else(git_global_config).unwrap_or_else(|| die!("$HOME not set"));
        let key = REPO_KEY.as_bytes();
        let value = Some(&maintpath[..]);
        if repo_config_set_multivar_in_file_gently(r, Some(&config_file), key, value, ValuePattern::Never, None, false)
            != 0
        {
            die!("unable to add '{}' value of '{}'", REPO_KEY, b(&maintpath));
        }
    }
    0
}

fn maintenance_unregister(mut args: Args, prefix: Prefix) -> i32 {
    const USAGE: &[&str] = &["git maintenance unregister [--config-file <path>] [--force]"];
    let r = the_repository();
    let force = Cell::new(0i32);
    let config_file = RefCell::new(None);
    let options = [
        opt_string(0, "config-file", &config_file, "file", "use given config file"),
        opt_force(&force, "return success even if repository was not registered", PARSE_OPT_NOCOMPLETE),
    ];
    let maintpath = get_maintpath(r);
    parse_options(&mut args, prefix, &options, USAGE, 0);
    if !args.is_empty() {
        usage_with_options(USAGE, &options);
    }
    drop(options);

    let config_file: Option<Vec<u8>> = config_file.into_inner();
    let list = match &config_file {
        Some(config_file) => {
            let mut cs = ConfigSet::new();
            cs.add_file(config_file);
            cs.get_string_multi(REPO_KEY)
        }
        None => r.config_get_string_multi(REPO_KEY),
    };
    if is_registered(list, &maintpath) {
        let config_file = config_file.or_else(git_global_config).unwrap_or_else(|| die!("$HOME not set"));
        let key = REPO_KEY.as_bytes();
        let pattern = ValuePattern::Fixed(&maintpath);
        let rc = repo_config_set_multivar_in_file_gently(r, Some(&config_file), key, None, pattern, None, true);
        if rc != 0 && (force.get() == 0 || rc == CONFIG_NOTHING_SET) {
            die!("unable to unset '{}' value of '{}'", REPO_KEY, b(&maintpath));
        }
    } else if force.get() == 0 {
        die!("repository '{}' is not registered", b(&maintpath));
    }
    0
}

fn maintenance_is_needed(mut args: Args, prefix: Prefix) -> i32 {
    const USAGE: &[&str] = &["git maintenance is-needed [--task=<task>] [--schedule]"];
    let auto_flag = Cell::new(false);
    let selected_tasks = RefCell::default();
    let options = [
        opt_bool(0, "auto", &auto_flag, "run tasks based on the state of the repository"),
        opt_task(&selected_tasks, "check a specific task"),
    ];
    parse_options(&mut args, prefix, &options, USAGE, PARSE_OPT_STOP_AT_NON_OPTION);
    if !args.is_empty() {
        usage_with_options(USAGE, &options);
    }

    let r = the_repository();
    let mut cfg = GcConfig::default();
    cfg.read(r);
    let tasks = initialize_task_config(r, SchedulePriority::None, &selected_tasks.borrow());

    // When not using --auto we always require maintenance right now.
    //
    // TODO: this certainly is too eager, as some maintenance tasks may
    // decide to not do anything because the data structures are already
    // fully optimized. We may eventually want to extend the auto
    // condition to also cover non-auto runs so that we can detect such
    // cases.
    let is_needed =
        !auto_flag.get() || tasks.iter().any(|task| task.auto_condition.is_some_and(|condition| condition(r, &cfg)));
    i32::from(!is_needed)
}

pub fn cmd_maintenance(mut args: Args, prefix: Prefix, _repo: Option<&'static Repository>) -> i32 {
    let subcommand = Cell::new(None);
    let options = [
        opt_subcommand("run", &subcommand, maintenance_run as fn(Args, Prefix) -> i32),
        opt_subcommand("start", &subcommand, maintenance_start),
        opt_subcommand("stop", &subcommand, maintenance_stop),
        opt_subcommand("register", &subcommand, maintenance_register),
        opt_subcommand("unregister", &subcommand, maintenance_unregister),
        opt_subcommand("is-needed", &subcommand, maintenance_is_needed),
    ];
    parse_options(&mut args, prefix, &options, &["git maintenance <subcommand> [<options>]"], 0);
    let subcommand = subcommand.get().unwrap_or_else(|| BUG!("parse_options() needs a subcommand"));
    subcommand(args, prefix)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The width is HOST_NAME_MAX, which the C library may not define.
    #[test]
    fn long_host_names_in_gc_pid() {
        let host = "h".repeat(300);
        let width = if cfg!(target_os = "linux") { 64 } else { 256 };
        assert_eq!(scan_pidfile(format!("12 {host}").as_bytes()), Some((12, host.as_bytes()[..width].to_vec())));
        assert_eq!(scan_pidfile(b"12 a b"), Some((12, b"a".to_vec())));
    }
}
