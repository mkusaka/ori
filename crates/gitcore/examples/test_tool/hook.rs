//! What `git hook` does, so that hooks can be compared with upstream's.
//! Follows builtin/hook.c, without its option parsing.

use gitcore::config::repo_config;
use gitcore::environment::git_default_config;
use gitcore::hook::*;
use gitcore::repository::the_repository;
use gitcore::usage::b;
use gitcore::{error, printf, setup, warning};

fn list(hookname: &str, show_scope: bool) -> i32 {
    let hooks = list_hooks(Some(the_repository()), hookname, None);
    if hooks.is_empty() {
        warning!("no hooks found for event '{}'", hookname);
        return 1;
    }
    for h in &hooks {
        let event = if h.event_disabled { "event-disabled\t" } else { "" };
        match &h.kind {
            HookKind::Traditional { .. } => printf!("{}hook from hookdir\n", event),
            HookKind::Configured { friendly_name, scope, disabled, .. } => {
                if show_scope {
                    printf!("{}\t", scope.name());
                }
                let disability = if event.is_empty() && *disabled { "disabled\t" } else { event };
                printf!("{}{}\n", disability, b(friendly_name));
            }
        }
    }
    0
}

/// `list|run [--show-scope] [--ignore-missing] [--to-stdin=<path>] [--jobs=<n>] <name> [-- <args>]`
pub fn cmd_hook(args: &mut Vec<Vec<u8>>) -> i32 {
    setup::setup_git_directory_gently(the_repository(), Some(&mut 0));
    let mut opt = RunHooksOpt { error_if_missing: true, ..RunHooksOpt::default() };
    let (mut show_scope, mut allow_unknown) = (false, false);
    let mut rest = args[2..].iter();
    let mut name = "";
    for a in rest.by_ref() {
        let a = std::str::from_utf8(a).unwrap();
        match a.split_once('=').unwrap_or((a, "")) {
            ("--show-scope", _) => show_scope = true,
            ("--ignore-missing", _) => opt.error_if_missing = false,
            ("--allow-unknown-hook-name", _) => allow_unknown = true,
            ("--to-stdin", path) => opt.path_to_stdin = Some(path.into()),
            ("--jobs", n) => opt.jobs = n.parse().unwrap(),
            ("--", _) => break,
            _ => name = a,
        }
    }
    opt.args = rest.cloned().collect();
    if args[1] == b"run" {
        repo_config(Some(the_repository()), &mut git_default_config);
    }
    if !allow_unknown && !is_known_hook(name.as_bytes()) {
        error!("unknown hook event '{}';\nuse --allow-unknown-hook-name to allow non-native hook names", name);
        return 1;
    }
    if args[1] == b"list" {
        return list(name, show_scope);
    }
    let ret = run_hooks_opt(Some(the_repository()), name, opt);
    if ret < 0 { 1 } else { ret }
}
