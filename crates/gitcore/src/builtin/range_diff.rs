//! `git range-diff`. Ported from builtin/range-diff.c.

use crate::color::GitColorbool;
use crate::config::repo_config;
use crate::diff::{DiffOptions, add_diff_options, diff_setup_done, git_diff_ui_config};
use crate::object_name::repo_get_oid_committish;
use crate::parse::git_parse_unsigned;
use crate::parse_options::*;
use crate::range_diff::{
    RANGE_DIFF_CREATION_FACTOR_DEFAULT, RANGE_DIFF_MAX_MEMORY_DEFAULT, RangeDiffOptions, is_range_diff_range,
    show_range_diff,
};
use crate::repository::{Repository, the_repository};
use crate::usage::b;
use std::cell::{Cell, RefCell};

const USAGE: &[&str] = &[
    "git range-diff [<options>] <old-base>..<old-tip> <new-base>..<new-tip>",
    "git range-diff [<options>] <old-tip>...<new-tip>",
    "git range-diff [<options>] <base> <old-tip> <new-tip>",
];

fn or_head(name: &[u8]) -> &[u8] {
    if name.is_empty() { b"HEAD" } else { name }
}

fn find_three_dots(arg: &[u8]) -> Option<usize> {
    arg.windows(3).position(|w| w == b"...")
}

pub fn cmd_range_diff(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _: Option<&'static Repository>) -> i32 {
    let r = the_repository();
    repo_config(Some(r), &mut git_diff_ui_config);

    let diffopt = RefCell::new(DiffOptions::new(r));

    let log_arg = RefCell::new(Vec::new());
    let diff_merges_arg = RefCell::new(Vec::new());
    let creation_factor = Cell::new(RANGE_DIFF_CREATION_FACTOR_DEFAULT);
    let max_memory = Cell::new(RANGE_DIFF_MAX_MEMORY_DEFAULT);
    let simple_color = Cell::new(-1);
    let left_only = Cell::new(false);
    let right_only = Cell::new(false);
    let mut options = vec![
        opt_integer(0, "creation-factor", &creation_factor, "percentage by which creation is weighted"),
        opt_bool(0, "no-dual-color", &simple_color, "use simple diff colors"),
        opt_passthru_argv(0, "notes", &log_arg, "notes", "passed to 'git log'", PARSE_OPT_OPTARG),
        opt_passthru_argv(0, "diff-merges", &diff_merges_arg, "style", "passed to 'git log'", 0),
        opt_callback(0, "max-memory", "size", "maximum memory for cost matrix (default 4G)", |_, arg, unset| {
            if !unset {
                let arg = arg.unwrap_or_default();
                let Some(val) = git_parse_unsigned(arg, usize::MAX as u64) else {
                    return error!("invalid max-memory value: {}", b(arg));
                };
                max_memory.set(val as usize);
            }
            0
        }),
        opt_passthru_argv(0, "remerge-diff", &diff_merges_arg, "", "passed to 'git log'", PARSE_OPT_NOARG),
        opt_bool(0, "left-only", &left_only, "only emit output related to the first range"),
        opt_bool(0, "right-only", &right_only, "only emit output related to the second range"),
    ];

    options.extend(add_diff_options(&diffopt));
    parse_options(&mut args, prefix, &options, USAGE, PARSE_OPT_KEEP_DASHDASH);

    diff_setup_done(&mut diffopt.borrow_mut());

    // force color when --dual-color was used
    if simple_color.get() == 0 {
        diffopt.borrow_mut().use_color = GitColorbool::Always;
    }

    // If `--diff-merges` was specified, imply `--merges`
    let include_merges = !diff_merges_arg.borrow().is_empty();
    log_arg.borrow_mut().append(&mut diff_merges_arg.borrow_mut());

    let dash_dash = args.iter().position(|arg| arg == b"--");
    let is_revision = |arg: &Vec<u8>| repo_get_oid_committish(r, arg).is_some();
    let is_range = |arg: &Vec<u8>| is_range_diff_range(arg);
    let check = |args: &[Vec<u8>], is_valid: &dyn Fn(&Vec<u8>) -> bool, what: &str| {
        if let Some(arg) = args.iter().find(|arg| !is_valid(arg)) {
            usage_msg_opt(format_args!("not a {what}: '{}'", b(arg)), USAGE, &options);
        }
    };
    let undecided = dash_dash.is_none();
    let (range1, range2, used);
    if dash_dash == Some(3) || undecided && args.len() > 2 && args[..3].iter().all(is_revision) {
        if !undecided {
            check(&args[..3], &is_revision, "revision");
        }
        range1 = [&args[0][..], b"..", &args[1]].concat();
        range2 = [&args[0][..], b"..", &args[2]].concat();
        used = 3;
    } else if dash_dash == Some(2) || undecided && args.len() > 1 && args[..2].iter().all(is_range) {
        if !undecided {
            check(&args[..2], &is_range, "commit range");
        }
        (range1, range2) = (args[0].clone(), args[1].clone());
        used = 2;
    } else if dash_dash == Some(1) || undecided && args.first().is_some_and(|arg| find_three_dots(arg).is_some()) {
        check(&args[..1], &|arg| find_three_dots(arg).is_some(), "symmetric range");
        let dots = find_three_dots(&args[0]).expect("checked");
        let (old, new) = (or_head(&args[0][..dots]), or_head(&args[0][dots + 3..]));
        range1 = [new, b"..", old].concat();
        range2 = [old, b"..", new].concat();
        used = 1;
    } else {
        usage_msg_opt(format_args!("need two commit ranges"), USAGE, &options);
    }
    // The paths follow, with the dashes if there were any.
    log_arg.borrow_mut().extend_from_slice(&args[used..]);
    drop(options);

    let (diffopt, log_arg) = (diffopt.into_inner(), log_arg.into_inner());
    show_range_diff(
        &range1,
        &range2,
        &RangeDiffOptions {
            creation_factor: creation_factor.get(),
            dual_color: simple_color.get() < 1,
            left_only: left_only.get(),
            right_only: right_only.get(),
            include_merges,
            max_memory: max_memory.get(),
            diffopt: Some(&diffopt),
            log_arg: &log_arg,
        },
    )
}
