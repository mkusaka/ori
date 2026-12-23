//! Structured tracing to the normal, performance and event targets. Ported
//! from trace2.c.
//!
//! The `trace2_*()` macros of C record `__FILE__` and `__LINE__`; these
//! functions are `#[track_caller]` instead. Repositories are passed on by
//! their trace2 id, so that events can come from any thread.

mod tr2_cfg;
mod tr2_cmd_name;
mod tr2_ctr;
mod tr2_dst;
mod tr2_sid;
mod tr2_sysenv;
mod tr2_tbuf;
mod tr2_tgt;
mod tr2_tgt_event;
mod tr2_tgt_normal;
mod tr2_tgt_perf;
mod tr2_tls;
mod tr2_tmr;

use crate::config::KeyValueInfo;
use crate::json_writer::JsonWriter;
use crate::parse::git_env_bool;
use crate::procinfo::ProcessInfoReason;
use crate::repository::Repository;
use crate::run_command::ChildProcess;
use crate::trace::getnanotime;
use crate::{sigchain, stdio, strbuf};
use std::borrow::Cow;
use std::fmt;
use std::panic::Location;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering::Relaxed};
pub(crate) use tr2_tbuf::utc_datetime;
use tr2_tgt::Target;

pub use tr2_ctr::CounterId;
pub use tr2_tmr::TimerId;

type At = &'static Location<'static>;

static ENABLED: AtomicBool = AtomicBool::new(false);
static REDACT: AtomicBool = AtomicBool::new(true);
static NEXT_CHILD_ID: AtomicI32 = AtomicI32::new(0);
static NEXT_EXEC_ID: AtomicI32 = AtomicI32::new(0);
/// Zero is reserved.
static NEXT_REPO_ID: AtomicI32 = AtomicI32::new(1);
static MAIN_EXIT_CODE: AtomicI32 = AtomicI32::new(0);

static BUILTINS: [&dyn Target; 3] = [&tr2_tgt_normal::Normal, &tr2_tgt_perf::Perf, &tr2_tgt_event::Event];

fn wanted() -> impl Iterator<Item = &'static dyn Target> {
    BUILTINS.into_iter().filter(|t| t.dst().want())
}

fn now() -> (u64, u64) {
    let us_now = getnanotime() / 1000;
    (us_now, tr2_tls::absolute_elapsed(us_now))
}

pub fn repo_id(repo: Option<&Repository>) -> Option<i32> {
    repo.map(|r| r.trace2_repo_id.load(Relaxed))
}

fn emit_per_thread() {
    tr2_tmr::emit_per_thread(&|meta, timer| wanted().for_each(|t| t.timer(meta, timer, false)));
    tr2_ctr::emit_per_thread(&|meta, value| wanted().for_each(|t| t.counter(meta, value, false)));
}

/// Runs after everything has finished. Events for descriptors 1 and 2 may be
/// lost if the pager's exit handler ran before and closed them.
fn main_atexit_handler() {
    let (_, us_abs) = now();
    // Unbalanced regions, say after die(), must not indent the last events.
    tr2_tls::pop_unwind_self();
    emit_per_thread();
    tr2_tmr::update_final();
    tr2_ctr::update_final();
    tr2_tmr::emit_final(&|meta, timer| wanted().for_each(|t| t.timer(meta, timer, true)));
    tr2_ctr::emit_final(&|meta, value| wanted().for_each(|t| t.counter(meta, value, true)));
    let code = MAIN_EXIT_CODE.load(Relaxed);
    wanted().for_each(|t| t.atexit(us_abs, code));
    BUILTINS.iter().for_each(|t| t.dst().disable());
    tr2_tls::release();
    ENABLED.store(false, Relaxed);
}

/// Allocates and formats like upstream's handler. SIGPIPE is raised by our own
/// writes, which hold none of the locks involved.
extern "C" fn main_signal_handler(sig: i32) {
    let (_, us_abs) = now();
    tr2_dst::in_signal();
    wanted().for_each(|t| t.signal(us_abs, sig));
    sigchain::pop_and_raise(sig);
}

/// Records the start of the process; the first thing to do in `main()`.
pub fn initialize_clock() {
    tr2_tls::start_process_clock();
}

#[track_caller]
pub fn initialize() {
    let at = Location::caller();
    if ENABLED.load(Relaxed) {
        return;
    }
    tr2_sysenv::load();
    // Look at every target, even if the first is already wanted.
    if BUILTINS.iter().filter(|t| t.init()).count() == 0 {
        return;
    }
    ENABLED.store(true, Relaxed);
    if !git_env_bool("GIT_TRACE2_REDACT", true) {
        REDACT.store(false, Relaxed);
    }
    tr2_sid::get();
    stdio::atexit(main_atexit_handler);
    sigchain::push(libc::SIGPIPE, main_signal_handler);
    tr2_tls::init();
    wanted().for_each(|t| t.version(at));
}

pub fn is_enabled() -> bool {
    ENABLED.load(Relaxed)
}

/// Hides the password of `https://user:password@host/`.
fn redact_arg(arg: &[u8]) -> Cow<'_, [u8]> {
    if !REDACT.load(Relaxed) {
        return Cow::Borrowed(arg);
    }
    let Some(p) = arg.strip_prefix(b"https://").or_else(|| arg.strip_prefix(b"http://")) else {
        return Cow::Borrowed(arg);
    };
    let at = p.iter().position(|&c| c == b'@' || c == b'/').unwrap_or(p.len());
    match p[..at].iter().position(|&c| c == b':') {
        Some(colon) if p.get(at) == Some(&b'@') => {
            let head = arg.len() - p.len() + colon;
            Cow::Owned([&arg[..head], b":<REDACTED>", &p[at..]].concat())
        }
        _ => Cow::Borrowed(arg),
    }
}

fn redact_argv<S: AsRef<[u8]>>(argv: &[S]) -> Vec<Cow<'_, [u8]>> {
    argv.iter().map(|a| redact_arg(a.as_ref())).collect()
}

#[track_caller]
pub fn cmd_start<S: AsRef<[u8]>>(argv: &[S]) {
    let at = Location::caller();
    if is_enabled() {
        let (_, us_abs) = now();
        let argv = redact_argv(argv);
        wanted().for_each(|t| t.start(at, us_abs, &argv));
    }
}

/// `trace2_cmd_exit_fl()`; [`stdio::exit`] calls it.
pub fn cmd_exit(at: At, code: i32) {
    if is_enabled() {
        crate::procinfo::collect_process_info(ProcessInfoReason::Exit);
        MAIN_EXIT_CODE.store(code, Relaxed);
        let (_, us_abs) = now();
        wanted().for_each(|t| t.exit(at, us_abs, code));
    }
}

/// `trace2_cmd_error_va()`: `fmt` is the printf-style format of `msg`.
#[track_caller]
pub fn cmd_error(fmt: &[u8], msg: &[u8]) {
    let at = Location::caller();
    if is_enabled() {
        wanted().for_each(|t| t.error(at, fmt, msg));
    }
}

#[track_caller]
pub fn cmd_path(pathname: &[u8]) {
    let at = Location::caller();
    if is_enabled() {
        wanted().for_each(|t| t.command_path(at, pathname));
    }
}

#[track_caller]
pub fn cmd_ancestry(parent_names: &[Vec<u8>]) {
    let at = Location::caller();
    if is_enabled() {
        wanted().for_each(|t| t.command_ancestry(at, parent_names));
    }
}

#[track_caller]
pub fn cmd_name(name: impl AsRef<[u8]>) {
    let at = Location::caller();
    if is_enabled() {
        let hierarchy = tr2_cmd_name::append_hierarchy(name.as_ref());
        wanted().for_each(|t| t.command_name(at, name.as_ref(), &hierarchy));
        cmd_list_config();
        cmd_list_env_vars();
    }
}

#[track_caller]
pub fn cmd_mode(mode: impl AsRef<[u8]>) {
    let at = Location::caller();
    if is_enabled() {
        wanted().for_each(|t| t.command_mode(at, mode.as_ref()));
    }
}

#[track_caller]
pub fn cmd_alias<S: AsRef<[u8]>>(alias: &[u8], argv: &[S]) {
    let at = Location::caller();
    if is_enabled() {
        let argv: Vec<_> = argv.iter().map(|a| Cow::Borrowed(a.as_ref())).collect();
        wanted().for_each(|t| t.alias(at, alias, &argv));
    }
}

/// Emits the settings selected by `GIT_TRACE2_CONFIG_PARAMS`, once.
#[track_caller]
pub fn cmd_list_config() {
    static EMITTED: AtomicBool = AtomicBool::new(false);
    let at = Location::caller();
    if is_enabled() && !EMITTED.swap(true, Relaxed) {
        tr2_cfg::list_config(at);
    }
}

/// Emits the variables listed in `GIT_TRACE2_ENV_VARS`, once.
#[track_caller]
pub fn cmd_list_env_vars() {
    static EMITTED: AtomicBool = AtomicBool::new(false);
    let at = Location::caller();
    if is_enabled() && !EMITTED.swap(true, Relaxed) {
        tr2_cfg::list_env_vars(at);
    }
}

#[track_caller]
pub fn cmd_set_config(key: &[u8], value: Option<&[u8]>) {
    let at = Location::caller();
    if is_enabled() {
        tr2_cfg::set(at, key, value);
    }
}

#[track_caller]
pub fn child_start(cmd: &mut ChildProcess) {
    let at = Location::caller();
    if is_enabled() {
        let (us_now, us_abs) = now();
        cmd.trace2_child_id = NEXT_CHILD_ID.fetch_add(1, Relaxed);
        cmd.trace2_child_us_start = us_now;
        let argv = redact_argv(&cmd.args);
        wanted().for_each(|t| t.child_start(at, us_abs, cmd, &argv));
    }
}

fn child_elapsed(cmd: &ChildProcess, us_now: u64) -> u64 {
    if cmd.trace2_child_us_start != 0 { us_now.wrapping_sub(cmd.trace2_child_us_start) } else { 0 }
}

#[track_caller]
pub fn child_exit(cmd: &ChildProcess, code: i32) {
    let at = Location::caller();
    if is_enabled() {
        let (us_now, us_abs) = now();
        let us_child = child_elapsed(cmd, us_now);
        wanted().for_each(|t| t.child_exit(at, us_abs, cmd.trace2_child_id, cmd.pid, code, us_child));
    }
}

/// [`child_exit`] in a signal handler, for a child known by its numbers.
#[track_caller]
pub fn child_exit_in_signal(pid: i32, child_id: i32, us_start: u64, code: i32) {
    let at = Location::caller();
    if is_enabled() {
        let (us_now, us_abs) = now();
        let us_child = if us_start != 0 { us_now.wrapping_sub(us_start) } else { 0 };
        wanted().for_each(|t| t.child_exit(at, us_abs, child_id, pid, code, us_child));
    }
}

/// A child that stays in the background is `ready`, or not (yet).
#[track_caller]
pub fn child_ready(cmd: &ChildProcess, ready: &str) {
    let at = Location::caller();
    if is_enabled() {
        let (us_now, us_abs) = now();
        let us_child = child_elapsed(cmd, us_now);
        wanted().for_each(|t| t.child_ready(at, us_abs, cmd.trace2_child_id, cmd.pid, ready, us_child));
    }
}

/// Before `exec()`; the result is for [`exec_result`].
#[track_caller]
pub fn exec<S: AsRef<[u8]>>(exe: &[u8], argv: &[S]) -> i32 {
    let at = Location::caller();
    if !is_enabled() {
        return -1;
    }
    let (_, us_abs) = now();
    let exec_id = NEXT_EXEC_ID.fetch_add(1, Relaxed);
    let argv = redact_argv(argv);
    wanted().for_each(|t| t.exec(at, us_abs, exec_id, exe, &argv));
    exec_id
}

#[track_caller]
pub fn exec_result(exec_id: i32, code: i32) {
    let at = Location::caller();
    if is_enabled() {
        let (_, us_abs) = now();
        wanted().for_each(|t| t.exec_result(at, us_abs, exec_id, code));
    }
}

/// The first thing to call in a new thread.
#[track_caller]
pub fn thread_start(thread_base_name: &str) {
    let at = Location::caller();
    if !is_enabled() {
        return;
    }
    if tr2_tls::is_main_thread() {
        // The main thread may run a thread procedure itself.
        return region_enter_at(at, None, None, None, Some(format_args!("thread-proc on main: {thread_base_name}")));
    }
    let (us_now, us_abs) = now();
    tr2_tls::create_self(thread_base_name, us_now, false);
    wanted().for_each(|t| t.thread_start(at, us_abs));
}

/// The last thing to call in a thread that called [`thread_start`].
#[track_caller]
pub fn thread_exit() {
    let at = Location::caller();
    if !is_enabled() {
        return;
    }
    if tr2_tls::is_main_thread() {
        return region_leave_at(at, None, None, None, Some(format_args!("thread-proc on main")));
    }
    let (us_now, us_abs) = now();
    tr2_tls::pop_unwind_self();
    let us_thread = tr2_tls::region_elapsed_self(us_now);
    emit_per_thread();
    tr2_tmr::update_final();
    tr2_ctr::update_final();
    wanted().for_each(|t| t.thread_exit(at, us_abs, us_thread));
    tr2_tls::unset_self();
}

fn def_param_at(at: At, param: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) {
    if is_enabled() {
        let value = value.map(redact_arg);
        wanted().for_each(|t| t.param(at, param, value.as_deref(), kvi));
    }
}

#[track_caller]
pub fn def_param(param: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) {
    def_param_at(Location::caller(), param, value, kvi);
}

/// Gives a repository with a work tree its id.
#[track_caller]
pub fn def_repo(repo: &Repository) {
    let at = Location::caller();
    if is_enabled() && repo.trace2_repo_id.load(Relaxed) == 0 {
        let id = NEXT_REPO_ID.fetch_add(1, Relaxed);
        repo.trace2_repo_id.store(id, Relaxed);
        let worktree = repo.work_tree().unwrap_or_default();
        wanted().for_each(|t| t.repo(at, id, worktree));
    }
}

fn render(args: Option<fmt::Arguments<'_>>) -> Option<Vec<u8>> {
    args.map(|args| {
        let mut msg = Vec::new();
        strbuf::addf(&mut msg, args);
        msg
    })
}

fn region_enter_at(
    at: At,
    category: Option<&str>,
    label: Option<&[u8]>,
    repo: Option<i32>,
    args: Option<fmt::Arguments<'_>>,
) {
    if is_enabled() {
        let (us_now, us_abs) = now();
        let msg = render(args);
        // Print at the current nesting level before entering the new one.
        wanted().for_each(|t| t.region_enter(at, us_abs, category, label, repo, msg.as_deref()));
        tr2_tls::push_self(us_now);
    }
}

fn region_leave_at(
    at: At,
    category: Option<&str>,
    label: Option<&[u8]>,
    repo: Option<i32>,
    args: Option<fmt::Arguments<'_>>,
) {
    if is_enabled() {
        let (us_now, us_abs) = now();
        let us_region = tr2_tls::region_elapsed_self(us_now);
        tr2_tls::pop_self();
        let msg = render(args);
        wanted().for_each(|t| t.region_leave(at, us_abs, us_region, category, label, repo, msg.as_deref()));
    }
}

#[track_caller]
pub fn region_enter(category: &str, label: impl AsRef<[u8]>, repo: Option<&Repository>) {
    region_enter_at(Location::caller(), Some(category), Some(label.as_ref()), repo_id(repo), None);
}

#[track_caller]
pub fn region_enter_printf(
    category: &str,
    label: impl AsRef<[u8]>,
    repo: Option<&Repository>,
    args: fmt::Arguments<'_>,
) {
    region_enter_at(Location::caller(), Some(category), Some(label.as_ref()), repo_id(repo), Some(args));
}

#[track_caller]
pub fn region_leave(category: &str, label: impl AsRef<[u8]>, repo: Option<&Repository>) {
    region_leave_at(Location::caller(), Some(category), Some(label.as_ref()), repo_id(repo), None);
}

#[track_caller]
pub fn region_leave_printf(
    category: &str,
    label: impl AsRef<[u8]>,
    repo: Option<&Repository>,
    args: fmt::Arguments<'_>,
) {
    region_leave_at(Location::caller(), Some(category), Some(label.as_ref()), repo_id(repo), Some(args));
}

/// [`region_enter`] by `Repository::trace2_repo_id`.
#[track_caller]
pub fn region_enter_id(category: &str, label: impl AsRef<[u8]>, repo: Option<i32>) {
    region_enter_at(Location::caller(), Some(category), Some(label.as_ref()), repo, None);
}

/// [`region_leave`] by `Repository::trace2_repo_id`.
#[track_caller]
pub fn region_leave_id(category: &str, label: impl AsRef<[u8]>, repo: Option<i32>) {
    region_leave_at(Location::caller(), Some(category), Some(label.as_ref()), repo, None);
}

fn data_at(at: At, category: &str, repo: Option<i32>, key: &str, value: &[u8]) {
    if is_enabled() {
        let (us_now, us_abs) = now();
        let us_region = tr2_tls::region_elapsed_self(us_now);
        wanted().for_each(|t| t.data(at, us_abs, us_region, category, repo, key, value));
    }
}

#[track_caller]
pub fn data_string(category: &str, repo: Option<&Repository>, key: &str, value: impl AsRef<[u8]>) {
    data_at(Location::caller(), category, repo_id(repo), key, value.as_ref());
}

/// [`data_string`] by `Repository::trace2_repo_id`.
#[track_caller]
pub fn data_string_id(category: &str, repo: Option<i32>, key: &str, value: impl AsRef<[u8]>) {
    data_at(Location::caller(), category, repo, key, value.as_ref());
}

#[track_caller]
pub fn data_intmax(category: &str, repo: Option<&Repository>, key: &str, value: i64) {
    data_intmax_id(category, repo_id(repo), key, value);
}

/// [`data_intmax`] by `Repository::trace2_repo_id`.
#[track_caller]
pub fn data_intmax_id(category: &str, repo: Option<i32>, key: &str, value: i64) {
    if is_enabled() {
        data_at(Location::caller(), category, repo, key, value.to_string().as_bytes());
    }
}

#[track_caller]
pub fn data_json(category: &str, repo: Option<&Repository>, key: &str, value: &JsonWriter) {
    let at = Location::caller();
    if is_enabled() {
        let (us_now, us_abs) = now();
        let us_region = tr2_tls::region_elapsed_self(us_now);
        wanted().for_each(|t| t.data_json(at, us_abs, us_region, category, repo_id(repo), key, value));
    }
}

/// `trace2_printf()`
#[track_caller]
pub fn printf(args: fmt::Arguments<'_>) {
    let at = Location::caller();
    if is_enabled() {
        let (_, us_abs) = now();
        let msg = render(Some(args)).unwrap_or_default();
        wanted().for_each(|t| t.printf(at, us_abs, &msg));
    }
}

pub fn timer_start(tid: TimerId) {
    if is_enabled() {
        tr2_tmr::start(tid);
    }
}

pub fn timer_stop(tid: TimerId) {
    if is_enabled() {
        tr2_tmr::stop(tid);
    }
}

pub fn counter_add(cid: CounterId, value: u64) {
    if is_enabled() {
        tr2_ctr::increment(cid, value);
    }
}

/// The unique id of this process, prefixed with those of its Git parents.
pub fn session_id() -> Vec<u8> {
    tr2_sid::get()
}

#[cfg(test)]
mod tests {
    use super::redact_arg;

    #[test]
    fn redaction() {
        for (arg, want) in [
            ("https://user:pwd@example.com/", "https://user:<REDACTED>@example.com/"),
            ("http://user:@h", "http://user:<REDACTED>@h"),
            ("https://user@example.com/", "https://user@example.com/"),
            ("https://example.com/a:b@c", "https://example.com/a:b@c"),
            ("ssh://user:pwd@example.com/", "ssh://user:pwd@example.com/"),
        ] {
            assert_eq!(redact_arg(arg.as_bytes()), want.as_bytes());
        }
    }
}
