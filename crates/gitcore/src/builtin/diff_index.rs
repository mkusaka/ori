//! `git diff-index`. Ported from builtin/diff-index.c.

use crate::config::repo_config;
use crate::diff::*;
use crate::diff_lib::{DIFF_INDEX_CACHED, DIFF_INDEX_MERGE_BASE, rev_result_code, run_diff_index};
use crate::diff_merges::diff_merges_suppress_m_parsing;
use crate::precompose_utf8::precompose_argv_prefix;
use crate::repository::{Repository, the_repository};
use crate::revision::setup_revisions;
use crate::revision::{NO_AGE, RevInfo};
use crate::setup::setup_work_tree;
use crate::usage::show_usage_if_asked;

fn usage_text() -> String {
    format!(
        "git diff-index [-m] [--cached] [--merge-base] [<common-diff-options>] <tree-ish> [<path>...]\n{COMMON_DIFF_OPTIONS_HELP}"
    )
}

pub fn cmd_diff_index(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _: Option<&'static Repository>) -> i32 {
    let r = the_repository();
    let usage = usage_text();
    show_usage_if_asked(&args, &usage);

    repo_config(Some(r), &mut git_diff_basic_config); // no "diff" UI options
    r.settings_mut().command_requires_full_index = false;

    let mut rev = RevInfo::new(r, prefix);
    rev.abbrev = 0;
    precompose_argv_prefix(&mut args, prefix);

    // We need (some of) diff for merges options (e.g., --cc), and we need
    // to avoid conflict with our own meaning of "-m".
    diff_merges_suppress_m_parsing();

    let args = setup_revisions(args, &mut rev, None);
    let mut option = 0;
    for arg in &args[1..] {
        match arg.as_slice() {
            b"--cached" => option |= DIFF_INDEX_CACHED,
            b"--merge-base" => option |= DIFF_INDEX_MERGE_BASE,
            b"-m" => rev.match_missing = true,
            _ => usagef!("{}", usage),
        }
    }
    if rev.diffopt.output_format == 0 {
        rev.diffopt.output_format = DIFF_FORMAT_RAW;
    }
    rev.diffopt.rotate_to_strict = true;

    // Make sure there is one revision (i.e. pending object),
    // and there is no revision filtering parameters.
    if rev.pending.len() != 1 || rev.max_count != -1 || rev.min_age != NO_AGE || rev.max_age != NO_AGE {
        usagef!("{}", usage);
    }
    if option & DIFF_INDEX_CACHED == 0 {
        setup_work_tree(r);
        r.read_index_preload(Some(&rev.diffopt.pathspec), 0);
    } else {
        r.read_index();
    }
    run_diff_index(&mut rev, option);
    rev_result_code(&mut rev)
}
