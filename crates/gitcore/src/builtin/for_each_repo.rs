//! `git for-each-repo`. Ported from builtin/for-each-repo.c.

use crate::config::{config_error_nonbool, git_config_parse_key};
use crate::parse_options::*;
use crate::path::interpolate_path;
use crate::repository::{Repository, the_repository};
use crate::run_command::{ChildProcess, run_command, sanitize_repo_env};
use crate::usage::b;
use std::cell::{Cell, RefCell};

const USAGE: &[&str] = &["git for-each-repo --config=<config> [--] <arguments>"];

fn run_command_on_repo(path: &[u8], args: &[Vec<u8>]) -> i32 {
    let mut child = ChildProcess::new();
    sanitize_repo_env(&mut child.env);
    child.git_cmd = true;
    child.arg("-C");
    if let Some(path) = interpolate_path(path, false) {
        child.arg(path);
    }
    child.args(args);
    run_command(&mut child)
}

pub fn cmd_for_each_repo(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let config_key = RefCell::new(None);
    let keep_going = Cell::new(false);
    let options = [
        opt_string(0, "config", &config_key, "config", "config key storing a list of repository paths"),
        opt_bool(0, "keep-going", &keep_going, "keep going even if command fails in a repository"),
    ];
    parse_options(&mut args, prefix, &options, USAGE, PARSE_OPT_STOP_AT_NON_OPTION);

    let config_key: OptString = config_key.borrow().clone();
    let Some(config_key) = config_key else { die!("missing --config=<config>") };
    let config = the_repository().config();
    let values = git_config_parse_key(&config_key).ok().and_then(|_| {
        let values = config.get_multi(&config_key).unwrap_or_default();
        let strings: Option<Vec<_>> = values.iter().map(|value| value.value.as_deref()).collect();
        if strings.is_none() {
            config_error_nonbool(&config_key);
        }
        strings
    });
    let Some(values) = values else {
        usage_msg_opt(format_args!("got bad config --config={}", b(&config_key)), USAGE, &options);
    };

    let mut result = 0;
    for path in values {
        let ret = run_command_on_repo(path, &args);
        if ret != 0 {
            if !keep_going.get() {
                return ret;
            }
            result = 1;
        }
    }
    result
}
