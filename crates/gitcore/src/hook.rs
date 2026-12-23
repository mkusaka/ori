//! Hooks from the hooks directory and from `hook.*` configuration. Ported
//! from hook.c.
//!
//! C keeps per-hook feeding state behind `feed_pipe_ctx`,
//! `feed_pipe_cb_data_alloc()` and `feed_pipe_cb_data_free()`. Here
//! [`RunHooksOpt::feed_pipe`] makes one closure per hook, which owns that
//! hook's state and borrows whatever is shared.

use crate::abspath::absolute_path;
use crate::advice::{Advice, advice_enabled};
use crate::config::{ConfigScope, KeyValueInfo, config_error_nonbool, parse_config_key, repo_config};
use crate::parse::{git_parse_int, git_parse_maybe_bool};
use crate::path::repo_git_path;
use crate::repository::Repository;
use crate::run_command::{ChildProcess, ParallelTasks, RunProcessParallelOpts, run_processes_parallel};
use crate::string_list::StringList;
use crate::thread_utils::online_cpus;
use crate::usage::{b, errno};
use crate::wrapper::{access, xopen};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// hook-list.h, which upstream generates from Documentation/githooks.adoc.
pub(crate) const HOOK_NAME_LIST: &[&str] = &[
    "applypatch-msg",
    "commit-msg",
    "fsmonitor-watchman",
    "p4-changelist",
    "p4-post-changelist",
    "p4-pre-submit",
    "p4-prepare-changelist",
    "post-applypatch",
    "post-checkout",
    "post-commit",
    "post-index-change",
    "post-merge",
    "post-receive",
    "post-rewrite",
    "post-update",
    "pre-applypatch",
    "pre-auto-gc",
    "pre-commit",
    "pre-merge-commit",
    "pre-push",
    "pre-rebase",
    "pre-receive",
    "prepare-commit-msg",
    "proc-receive",
    "push-to-checkout",
    "receive-report",
    "reference-transaction",
    "sendemail-validate",
    "update",
];

/// Writes the next piece of a hook's standard input to the given pipe:
/// negative on error (with `errno`), 0 if there is more, positive when done.
/// SIGPIPE is ignored while hooks run, so it has to deal with EPIPE.
pub type FeedPipe<'a> = Box<dyn FnMut(i32) -> i32 + 'a>;

pub enum HookKind {
    /// Found in the hooks directory.
    Traditional { path: Vec<u8> },
    /// Defined by `hook.<friendly-name>.event`.
    Configured { friendly_name: Vec<u8>, command: Option<Vec<u8>>, scope: ConfigScope, disabled: bool },
}

pub struct Hook<'a> {
    pub kind: HookKind,
    /// The event is off through `hook.<event>.enabled = false`.
    pub event_disabled: bool,
    /// `hook.<name>.parallel`; never set for traditional hooks.
    pub parallel: bool,
    feed_pipe: Option<FeedPipe<'a>>,
}

impl Hook<'_> {
    fn is_disabled(&self) -> bool {
        self.event_disabled || matches!(self.kind, HookKind::Configured { disabled: true, .. })
    }
}

pub struct RunHooksOpt<'a> {
    pub env: Vec<Vec<u8>>,
    pub args: Vec<Vec<u8>>,
    pub error_if_missing: bool,
    /// 0 defers to `hook.jobs`; more than 1 buffers and de-interleaves the
    /// output.
    pub jobs: u32,
    pub dir: Option<Vec<u8>>,
    /// Set to whether a hook was started. Avoids a racy [`hook_exists`].
    pub invoked_hook: Option<&'a Cell<bool>>,
    /// The default for all hooks but pre-push; forced for parallel hooks.
    pub stdout_to_stderr: bool,
    pub path_to_stdin: Option<Vec<u8>>,
    /// Called once per hook. Excludes `path_to_stdin`.
    pub feed_pipe: Option<Box<dyn FnMut() -> FeedPipe<'a> + 'a>>,
}

impl Default for RunHooksOpt<'_> {
    /// `RUN_HOOKS_OPT_INIT`
    fn default() -> Self {
        RunHooksOpt {
            env: Vec::new(),
            args: Vec::new(),
            error_if_missing: false,
            jobs: 0,
            dir: None,
            invoked_hook: None,
            stdout_to_stderr: true,
            path_to_stdin: None,
            feed_pipe: None,
        }
    }
}

impl RunHooksOpt<'_> {
    /// `RUN_HOOKS_OPT_INIT_FORCE_SERIAL`, for hooks that must never run in
    /// parallel regardless of the configuration.
    pub fn force_serial() -> Self {
        RunHooksOpt { jobs: 1, ..RunHooksOpt::default() }
    }
}

pub fn is_known_hook(name: &[u8]) -> bool {
    HOOK_NAME_LIST.iter().any(|h| h.as_bytes() == name)
}

/// The path of the hook file, unless it is missing or not executable.
pub fn find_hook(r: Option<&'static Repository>, name: impl AsRef<[u8]>) -> Option<Vec<u8>> {
    let name = name.as_ref();
    thread_local! {
        static ADVISE_GIVEN: RefCell<StringList> = RefCell::new(StringList::new());
    }
    let r = r.filter(|r| r.has_git_dir())?;
    let path = repo_git_path(r, [b"hooks/", name].concat());
    if access(&path, libc::X_OK) >= 0 {
        return Some(path);
    }
    if errno() == libc::EACCES && advice_enabled(Advice::IgnoredHook) {
        let first = ADVISE_GIVEN.with_borrow_mut(|given| {
            let first = !given.has_string(name);
            given.insert(name);
            first
        });
        if first {
            advise!(
                "The '{}' hook was ignored because it's not set as executable.\nYou can disable this warning with `git config set advice.ignoredHook false`.",
                b(&path)
            );
        }
    }
    None
}

struct CacheEntry {
    friendly_name: Vec<u8>,
    command: Option<Vec<u8>>,
    scope: ConfigScope,
    disabled: bool,
    parallel: bool,
}

/// A `strmap` that is walked in insertion order. C walks its maps in hash
/// order, which only shows in the order of warnings about several hooks.
type Map<T> = Vec<(Vec<u8>, T)>;

fn get<'m, T>(map: &'m Map<T>, key: &[u8]) -> Option<&'m T> {
    map.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn put<T>(map: &mut Map<T>, key: &[u8], value: T) {
    match map.iter_mut().find(|(k, _)| k == key) {
        Some((_, v)) => *v = value,
        None => map.push((key.to_vec(), value)),
    }
}

/// The complete `hook.*` configuration, cached in the repository.
pub struct HookConfig {
    /// Hooks by event. Disabled ones are kept for `git hook list`.
    events: Map<Vec<CacheEntry>>,
    disabled_events: Vec<Vec<u8>>,
    jobs: u32,
    event_jobs: Map<u32>,
}

#[derive(Default)]
struct AllConfig {
    commands: Map<Vec<u8>>,
    event_hooks: Map<Vec<(Vec<u8>, ConfigScope)>>,
    /// Every name with `hook.<name>.enabled = false`, be it a friendly-name
    /// or an event.
    disabled_hooks: Vec<Vec<u8>>,
    parallel_hooks: Map<bool>,
    event_jobs: Map<u32>,
    jobs: u32,
}

impl AllConfig {
    fn lookup_all(&mut self, key: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
        let Some((name, subkey)) = parse_config_key(key, b"hook") else { return 0 };
        let shown = b(value.unwrap_or_default());
        let Some(name) = name else {
            if let (b"jobs", Some(value)) = (subkey, value) {
                match git_parse_int(value) {
                    None => warning!("hook.jobs must be an integer, ignoring: '{}'", shown),
                    Some(-1) => self.jobs = online_cpus() as u32,
                    Some(v) if v > 0 => self.jobs = v as u32,
                    Some(_) => warning!("hook.jobs must be a positive integer or -1, ignoring: '{}'", shown),
                }
            }
            return 0;
        };
        // Only for booleans a missing value has a meaning.
        if value.is_none() && subkey != b"enabled" && subkey != b"parallel" {
            return config_error_nonbool(key);
        }
        let text = value.unwrap_or_default();
        match subkey {
            b"event" if text.is_empty() => {
                // An empty value resets the previous events of this hook.
                for (_, hooks) in &mut self.event_hooks {
                    hooks.retain(|(n, _)| n != name);
                }
            }
            b"event" => {
                if is_known_hook(name) {
                    die!(
                        "hook friendly-name '{}' collides with a known event name; please choose a different friendly-name",
                        b(name)
                    );
                }
                if name == text {
                    warning!(
                        "hook friendly-name '{}' is the same as its event; this may cause ambiguity with hook.{}.enabled",
                        b(name),
                        b(name)
                    );
                }
                if get(&self.event_hooks, text).is_none() {
                    self.event_hooks.push((text.to_vec(), Vec::new()));
                }
                for (_, hooks) in self.event_hooks.iter_mut().filter(|(e, _)| e == text) {
                    // Re-insert to preserve the last-seen order.
                    hooks.retain(|(n, _)| n != name);
                    hooks.push((name.to_vec(), kvi.scope));
                }
            }
            b"command" => put(&mut self.commands, name, text.to_vec()),
            b"enabled" => match git_parse_maybe_bool(value) {
                Some(false) => {
                    if !self.disabled_hooks.iter().any(|n| n == name) {
                        self.disabled_hooks.push(name.to_vec());
                    }
                }
                Some(true) => self.disabled_hooks.retain(|n| n != name),
                None => {}
            },
            b"parallel" => match git_parse_maybe_bool(value) {
                Some(v) => put(&mut self.parallel_hooks, name, v),
                None => warning!("hook.{}.parallel must be a boolean, ignoring: '{}'", b(name), shown),
            },
            b"jobs" => match git_parse_int(text) {
                None => warning!("hook.{}.jobs must be an integer, ignoring: '{}'", b(name), shown),
                Some(-1) => put(&mut self.event_jobs, name, online_cpus() as u32),
                Some(v) if v > 0 => put(&mut self.event_jobs, name, v as u32),
                Some(_) => {
                    warning!("hook.{}.jobs must be a positive integer or -1, ignoring: '{}'", b(name), shown);
                }
            },
            _ => {}
        }
        0
    }

    fn is_parallel(&self, name: &[u8]) -> bool {
        get(&self.parallel_hooks, name) == Some(&true)
    }

    /// A friendly-name has a command, an event or `parallel` set. `enabled`
    /// does not count, as it is also valid for events.
    fn is_friendly_name(&self, name: &[u8]) -> bool {
        get(&self.commands, name).is_some()
            || self.is_parallel(name)
            || self.event_hooks.iter().any(|(_, hooks)| hooks.iter().any(|(n, _)| n == name))
    }
}

fn build_hook_config_map(r: Option<&'static Repository>) -> HookConfig {
    let mut cb = AllConfig::default();
    repo_config(r, &mut |key, value, kvi| cb.lookup_all(key, value, kvi));
    for (name, _) in &cb.event_jobs {
        if cb.is_friendly_name(name) {
            let name = b(name);
            warning!(
                "hook.{}.jobs is set but '{}' looks like a hook friendly-name, not an event name; hook.<event>.jobs uses the event name (e.g. hook.post-receive.jobs), so this setting will be ignored",
                name,
                name
            );
        }
    }
    let entry = |hname: &Vec<u8>, scope: ConfigScope| {
        let disabled = cb.disabled_hooks.contains(hname);
        let command = get(&cb.commands, hname).cloned();
        if command.is_none() {
            let name = b(hname);
            if !disabled {
                die!("'hook.{}.command' must be configured or 'hook.{}.event' must be removed; aborting.", name, name);
            }
            warning!("disabled hook '{}' has no command configured", name);
        }
        CacheEntry { friendly_name: hname.clone(), command, scope, disabled, parallel: cb.is_parallel(hname) }
    };
    let events = cb
        .event_hooks
        .iter()
        .map(|(event, hooks)| (event.clone(), hooks.iter().map(|(n, scope)| entry(n, *scope)).collect()))
        .collect();
    // Names that are not friendly-names are switches for a whole event.
    let disabled_events = cb.disabled_hooks.iter().filter(|n| !cb.is_friendly_name(n)).cloned().collect();
    HookConfig { events, disabled_events, jobs: cb.jobs, event_jobs: cb.event_jobs }
}

/// Outside of a repository the result is not cached.
fn get_hook_config_cache(r: Option<&'static Repository>) -> Rc<HookConfig> {
    let Some(repo) = r.filter(|r| r.has_git_dir()) else { return Rc::new(build_hook_config_map(r)) };
    let cached = repo.hook_config_cache.borrow().clone();
    cached.unwrap_or_else(|| {
        let config = Rc::new(build_hook_config_map(r));
        *repo.hook_config_cache.borrow_mut() = Some(config.clone());
        config
    })
}

/// The hooks for an event in the order in which they run: those from the
/// configuration, then the one in the hooks directory.
pub fn list_hooks<'a>(
    r: Option<&'static Repository>,
    hookname: impl AsRef<[u8]>,
    mut options: Option<&mut RunHooksOpt<'a>>,
) -> Vec<Hook<'a>> {
    let hookname = hookname.as_ref();
    let config = get_hook_config_cache(r);
    let event_disabled = r.is_some() && config.disabled_events.iter().any(|e| e == hookname);
    let mut new_feed = || options.as_mut().and_then(|o| o.feed_pipe.as_mut()).map(|new| new());
    let mut list = Vec::new();
    for entry in get(&config.events, hookname).into_iter().flatten() {
        list.push(Hook {
            feed_pipe: new_feed(),
            kind: HookKind::Configured {
                friendly_name: entry.friendly_name.clone(),
                command: entry.command.clone(),
                scope: entry.scope,
                disabled: entry.disabled,
            },
            event_disabled,
            parallel: entry.parallel,
        });
    }
    if let Some(path) = find_hook(r, hookname) {
        let feed_pipe = new_feed();
        // A relative path would become invalid in another directory.
        let absolute = options.is_some_and(|o| o.dir.is_some());
        list.push(Hook {
            feed_pipe,
            kind: HookKind::Traditional { path: if absolute { absolute_path(&path) } else { path } },
            event_disabled,
            parallel: false,
        });
    }
    list
}

pub fn hook_exists(r: Option<&'static Repository>, name: impl AsRef<[u8]>) -> bool {
    list_hooks(r, name, None).iter().any(|h| !h.is_disabled())
}

struct HookTasks<'h, 'a> {
    /// The cumulative failure state.
    rc: i32,
    hook_name: &'h [u8],
    hooks: std::vec::IntoIter<Hook<'a>>,
    options: &'h RunHooksOpt<'a>,
}

impl<'a> ParallelTasks for HookTasks<'_, 'a> {
    type Task = Option<FeedPipe<'a>>;

    fn get_next_task(&mut self, cp: &mut ChildProcess, _: Option<&mut Vec<u8>>) -> Option<Self::Task> {
        let h = self.hooks.by_ref().find(|h| !h.is_disabled())?;
        cp.no_stdin = true;
        cp.env.extend_from_slice(&self.options.env);
        // Reopen the file for each hook; run_command closes it.
        if let Some(path) = &self.options.path_to_stdin {
            cp.no_stdin = false;
            cp.in_ = xopen(path, libc::O_RDONLY, 0);
        }
        if self.options.feed_pipe.is_some() {
            cp.no_stdin = false;
            cp.in_ = -1;
        }
        cp.stdout_to_stderr = self.options.stdout_to_stderr;
        cp.trace2_hook_name = Some(self.hook_name.to_owned());
        cp.dir.clone_from(&self.options.dir);
        match h.kind {
            HookKind::Traditional { path } => cp.args.push(path),
            HookKind::Configured { command, .. } => {
                // Let one-liners from the configuration work.
                cp.use_shell = true;
                let Some(command) = command else { BUG!("non-disabled HOOK_CONFIGURED hook has no command") };
                cp.args.push(command);
            }
        }
        cp.args.extend_from_slice(&self.options.args);
        Some(h.feed_pipe)
    }

    fn start_failure(&mut self, _: Option<&mut Vec<u8>>, _: &mut Self::Task) -> i32 {
        self.rc |= 1;
        1
    }

    fn feed_pipe(&mut self, fd: i32, feed: &mut Self::Task) -> i32 {
        feed.as_mut().map_or(1, |f| f(fd))
    }

    fn task_finished(&mut self, result: i32, _: Option<&mut Vec<u8>>, _: &mut Self::Task) -> i32 {
        self.rc |= result;
        if let Some(invoked) = self.options.invoked_hook {
            invoked.set(true);
        }
        0
    }
}

fn is_non_parallel(h: &Hook<'_>) -> bool {
    matches!(h.kind, HookKind::Configured { .. }) && !h.parallel
}

fn resolve_hook_config_jobs(r: &'static Repository, key: &[u8], jobs: &mut u32) {
    match r.config_get_int(key) {
        None => {}
        Some(-1) => *jobs = online_cpus() as u32,
        Some(v) if v > 0 => *jobs = v as u32,
        Some(v) => warning!("{} must be a positive integer or -1, ignoring: {}", b(key), v),
    }
}

fn get_hook_jobs(
    r: Option<&'static Repository>,
    options: &mut RunHooksOpt<'_>,
    hook_name: &[u8],
    hook_list: &[Hook<'_>],
) -> u32 {
    // An explicit count overrides everything: both callers that force serial
    // execution and -j, in either direction.
    if options.jobs == 0 {
        options.jobs = 1;
        let cached = r.filter(|r| r.has_git_dir()).and_then(|r| r.hook_config_cache.borrow().clone());
        match (cached, r) {
            (Some(config), _) => {
                if config.jobs != 0 {
                    options.jobs = config.jobs;
                }
                if let Some(&jobs) = get(&config.event_jobs, hook_name) {
                    options.jobs = jobs;
                }
            }
            (None, Some(r)) => {
                resolve_hook_config_jobs(r, b"hook.jobs", &mut options.jobs);
                resolve_hook_config_jobs(r, &[b"hook.", hook_name, b".jobs"].concat(), &mut options.jobs);
            }
            (None, None) => {}
        }
        // One configured hook that is not marked as parallel is enough to
        // run all of them one after the other.
        if hook_list.iter().any(is_non_parallel) {
            options.jobs = 1;
        }
    }
    if options.jobs != 1 {
        // run_processes_parallel() de-interleaves a single stream.
        options.stdout_to_stderr = true;
        for h in hook_list.iter().filter(|h| is_non_parallel(h)) {
            if let HookKind::Configured { friendly_name, .. } = &h.kind {
                warning!(
                    "hook '{}' is not marked as parallel=true, running in parallel anyway due to -j{}",
                    b(friendly_name),
                    options.jobs
                );
            }
        }
    }
    options.jobs
}

/// Runs the hooks for an event. Returns their combined status, or a negative
/// value on error.
pub fn run_hooks_opt(r: Option<&'static Repository>, hook_name: impl AsRef<[u8]>, mut options: RunHooksOpt<'_>) -> i32 {
    let hook_name = hook_name.as_ref();
    let hook_list = list_hooks(r, hook_name, Some(&mut options));
    let jobs = get_hook_jobs(r, &mut options, hook_name, &hook_list);
    if options.path_to_stdin.is_some() && options.feed_pipe.is_some() {
        BUG!("options path_to_stdin and feed_pipe are mutually exclusive");
    }
    if let Some(invoked) = options.invoked_hook {
        invoked.set(false);
    }
    if hook_list.is_empty() {
        return if options.error_if_missing { error!("cannot find a hook named {}", b(hook_name)) } else { 0 };
    }
    let mut tasks = HookTasks { rc: 0, hook_name, hooks: hook_list.into_iter(), options: &options };
    let opts = RunProcessParallelOpts {
        tr2_category: Some("hook"),
        tr2_label: Some(&String::from_utf8_lossy(hook_name)),
        processes: jobs as usize,
        ungroup: jobs == 1,
    };
    run_processes_parallel(&opts, &mut tasks);
    tasks.rc
}

pub fn run_hooks(r: Option<&'static Repository>, hook_name: &str) -> i32 {
    run_hooks_opt(r, hook_name, RunHooksOpt::default())
}

/// Like [`run_hooks`], with arguments for the hooks.
pub fn run_hooks_l<S: AsRef<[u8]>>(r: Option<&'static Repository>, hook_name: &str, args: &[S]) -> i32 {
    let args = args.iter().map(|a| a.as_ref().to_vec()).collect();
    run_hooks_opt(r, hook_name, RunHooksOpt { args, ..RunHooksOpt::default() })
}
