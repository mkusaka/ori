//! `git diff-files`. Ported from builtin/diff-files.c.
//!
//! Copyright (C) Linus Torvalds, 2005

use crate::config::repo_config;
use crate::diff::*;
use crate::diff_lib::{DIFF_SILENT_ON_REMOVED, rev_result_code, run_diff_files};
use crate::diff_merges::diff_merges_set_dense_combined_if_unset;
use crate::precompose_utf8::precompose_argv_prefix;
use crate::repository::{Repository, the_repository};
use crate::revision::setup_revisions;
use crate::revision::{NO_AGE, RevInfo};
use crate::usage::show_usage_if_asked;

fn usage_text() -> String {
    format!(
        "git diff-files [-q] [-0 | -1 | -2 | -3 | -c | --cc] [<common-diff-options>] [<path>...]\n{COMMON_DIFF_OPTIONS_HELP}"
    )
}

pub fn cmd_diff_files(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _: Option<&'static Repository>) -> i32 {
    let r = the_repository();
    let usage = usage_text();
    show_usage_if_asked(&args, &usage);

    repo_config(Some(r), &mut git_diff_basic_config); // no "diff" UI options
    r.settings_mut().command_requires_full_index = false;

    let mut rev = RevInfo::new(r, prefix);
    rev.abbrev = 0;

    // Consider "intent-to-add" files as new by default, unless
    // explicitly specified in the command line or anywhere else.
    rev.diffopt.ita_invisible_in_index = true;

    precompose_argv_prefix(&mut args, prefix);

    let args = setup_revisions(args, &mut rev, None);
    let mut options = 0;
    for arg in args[1..].iter().take_while(|arg| arg.starts_with(b"-")) {
        match arg.as_slice() {
            b"--base" => rev.max_count = 1,
            b"--ours" => rev.max_count = 2,
            b"--theirs" => rev.max_count = 3,
            b"-q" => options |= DIFF_SILENT_ON_REMOVED,
            _ => usagef!("{}", usage),
        }
    }
    if rev.diffopt.output_format == 0 {
        rev.diffopt.output_format = DIFF_FORMAT_RAW;
    }
    rev.diffopt.rotate_to_strict = true;

    // Make sure there are NO revision (i.e. pending object) parameter,
    // rev.max_count is reasonable (0 <= n <= 3), and
    // there is no other revision filtering parameters.
    if !rev.pending.is_empty() || rev.min_age != NO_AGE || rev.max_age != NO_AGE || rev.max_count > 3 {
        usagef!("{}", usage);
    }

    // "diff-files --base -p" should not combine merges because it
    // was not asked to. "diff-files -c -p" should not densify
    // (the user should ask with "diff-files --cc" explicitly).
    if rev.max_count == -1 && rev.diffopt.output_format & DIFF_FORMAT_PATCH != 0 {
        diff_merges_set_dense_combined_if_unset(&mut rev);
    }

    r.read_index_preload(Some(&rev.diffopt.pathspec), 0);
    run_diff_files(&mut rev, options);
    rev_result_code(&mut rev)
}
