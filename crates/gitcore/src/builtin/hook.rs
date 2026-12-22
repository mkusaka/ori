//! `git hook`. Ported from builtin/hook.c.

use crate::config::repo_config;
use crate::environment::git_default_config;
use crate::hook::*;
use crate::parse_options::*;
use crate::repository::{Repository, the_repository};
use crate::thread_utils::online_cpus;
use crate::usage::b;
use std::cell::Cell;

macro_rules! run_usage {
    () => {
        "git hook run [--allow-unknown-hook-name] [--ignore-missing] [--to-stdin=<path>] [(-j|--jobs) <n>]
<hook-name> [-- <hook-args>]"
    };
}
macro_rules! list_usage {
    () => {
        "git hook list [--allow-unknown-hook-name] [-z] [--show-scope] <hook-name>"
    };
}
const USAGE: &[&str] = &[run_usage!(), list_usage!()];
const RUN_USAGE: &[&str] = &[run_usage!()];
const LIST_USAGE: &[&str] = &[list_usage!()];

type SubcommandFn = fn(Vec<Vec<u8>>, Option<&'static [u8]>, Option<&'static Repository>) -> i32;

fn check_name(name: &[u8], allow_unknown: bool) -> Option<&str> {
    if !allow_unknown && !is_known_hook(name) {
        error!("unknown hook event '{}';\nuse --allow-unknown-hook-name to allow non-native hook names", b(name));
        return None;
    }
    let name = std::str::from_utf8(name);
    Some(name.unwrap_or_else(|_| die!("not ported: hook names that are not UTF-8")))
}

fn list(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: Option<&'static Repository>) -> i32 {
    let line_terminator = Cell::new(i32::from(b'\n'));
    let (show_scope, allow_unknown) = (Cell::new(false), Cell::new(false));
    let options = [
        opt_set_int(b'z', "", &line_terminator, "use NUL as line terminator", 0),
        opt_bool(0, "show-scope", &show_scope, "show the config scope that defined each hook"),
        opt_bool(0, "allow-unknown-hook-name", &allow_unknown, "allow running a hook with a non-native hook name"),
    ];
    parse_options(&mut args, prefix, &options, LIST_USAGE, 0);
    // The only unnamed argument provided should be the hook-name; if we add
    // arguments later they probably should be caught by parse_options.
    let [hookname] = &args[..] else {
        usage_msg_opt(format_args!("you must specify a hook event name to list"), LIST_USAGE, &options);
    };
    let Some(hookname) = check_name(hookname, allow_unknown.get()) else { return 1 };
    let head = list_hooks(repo, hookname, None);
    if head.is_empty() {
        warning!("no hooks found for event '{}'", hookname);
        return 1;
    }
    let end = char::from(line_terminator.get() as u8);
    for h in &head {
        let event_disabled = if h.event_disabled { "event-disabled\t" } else { "" };
        match &h.kind {
            HookKind::Traditional { .. } => printf!("{}{}{}", event_disabled, "hook from hookdir", end),
            HookKind::Configured { friendly_name, scope, disabled, .. } => {
                // Show the most relevant disable reason. Event-level takes
                // precedence: if the whole event is off, that is what the user
                // needs to know. The per-hook "disabled" surfaces once the
                // event is re-enabled.
                let disability = if !h.event_disabled && *disabled { "disabled\t" } else { event_disabled };
                if show_scope.get() {
                    printf!("{}\t", scope.name());
                }
                printf!("{}{}{}", disability, b(friendly_name), end);
            }
        }
    }
    0
}

fn run(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let (ignore_missing, allow_unknown) = (Cell::new(false), Cell::new(false));
    let jobs = Cell::new(0i32);
    let mut path_to_stdin: OptString = None;
    let options = [
        opt_bool(0, "allow-unknown-hook-name", &allow_unknown, "allow running a hook with a non-native hook name"),
        opt_bool(0, "ignore-missing", &ignore_missing, "silently ignore missing requested <hook-name>"),
        opt_string(0, "to-stdin", Cell::from_mut(&mut path_to_stdin), "path", "file to read into hooks' stdin"),
        opt_integer(b'j', "jobs", &jobs, "run up to <n> hooks simultaneously (-1 for CPU count)"),
    ];
    parse_options(&mut args, prefix, &options, RUN_USAGE, PARSE_OPT_KEEP_DASHDASH);
    let jobs = match jobs.get() {
        -1 => online_cpus() as u32,
        jobs if jobs < 0 => {
            die!("invalid value for -j: {} (use -1 for CPU count or a positive integer)", jobs)
        }
        jobs => jobs as u32,
    };
    // Having a -- for "run" when providing <hook-args> is mandatory.
    if args.is_empty() || args.get(1).is_some_and(|a| a != b"--" && a != b"--end-of-options") {
        usage_with_options(RUN_USAGE, &options);
    }
    drop(options);
    // Need to take into account core.hooksPath
    repo_config(Some(the_repository()), &mut git_default_config);
    let Some(hook_name) = check_name(&args[0], allow_unknown.get()) else { return 1 };
    let opt = RunHooksOpt {
        // Add our arguments, start after --
        args: args.iter().skip(2).cloned().collect(),
        jobs,
        path_to_stdin,
        error_if_missing: !ignore_missing.get(),
        ..RunHooksOpt::default()
    };
    match run_hooks_opt(Some(the_repository()), hook_name, opt) {
        ret if ret < 0 => 1, // error() return
        ret => ret,
    }
}

pub fn cmd_hook(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: Option<&'static Repository>) -> i32 {
    let func: Cell<Option<SubcommandFn>> = Cell::new(None);
    let options = [opt_subcommand("run", &func, run as SubcommandFn), opt_subcommand("list", &func, list)];
    parse_options(&mut args, None, &options, USAGE, 0);
    let Some(func) = func.get() else { BUG!("no subcommand was selected") };
    func(args, prefix, repo)
}
