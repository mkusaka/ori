//! Options for how to show the changes of merges. Ported from diff-merges.c.

use crate::diff::{DIFF_FORMAT_PATCH, parse_long_opt};
use crate::revision::RevInfo;
use crate::usage::b;
use std::cell::Cell;

type SetupFn = fn(&mut RevInfo);

thread_local! {
    static SET_TO_DEFAULT: Cell<SetupFn> = const { Cell::new(set_separate) };
    static SUPPRESS_M_PARSING: Cell<bool> = const { Cell::new(false) };
}

fn suppress(revs: &mut RevInfo) {
    revs.separate_merges = false;
    revs.first_parent_merges = false;
    revs.combine_merges = false;
    revs.dense_combined_merges = false;
    revs.combined_all_paths = false;
    revs.merges_imply_patch = false;
    revs.merges_need_diff = false;
    revs.remerge_diff = false;
}

fn common_setup(revs: &mut RevInfo) {
    suppress(revs);
    revs.merges_need_diff = true;
}

fn set_none(revs: &mut RevInfo) {
    suppress(revs);
}

fn set_separate(revs: &mut RevInfo) {
    common_setup(revs);
    revs.separate_merges = true;
    revs.simplify_history = false;
}

fn set_first_parent(revs: &mut RevInfo) {
    set_separate(revs);
    revs.first_parent_merges = true;
}

fn set_combined(revs: &mut RevInfo) {
    common_setup(revs);
    revs.combine_merges = true;
    revs.dense_combined_merges = false;
}

fn set_dense_combined(revs: &mut RevInfo) {
    common_setup(revs);
    revs.combine_merges = true;
    revs.dense_combined_merges = true;
}

fn set_remerge_diff(revs: &mut RevInfo) {
    common_setup(revs);
    revs.remerge_diff = true;
    revs.simplify_history = false;
}

fn func_by_opt(optarg: &[u8]) -> Option<SetupFn> {
    Some(match optarg {
        b"off" | b"none" => set_none,
        b"1" | b"first-parent" => set_first_parent,
        b"separate" => set_separate,
        b"c" | b"combined" => set_combined,
        b"cc" | b"dense-combined" => set_dense_combined,
        b"r" | b"remerge" => set_remerge_diff,
        b"m" | b"on" => SET_TO_DEFAULT.get(),
        _ => return None,
    })
}

fn set_diff_merges(revs: &mut RevInfo, optarg: &[u8]) {
    match func_by_opt(optarg) {
        Some(func) => func(revs),
        None => die!("invalid value for '{}': '{}'", "--diff-merges", b(optarg)),
    }
}

// Public functions. They are in the order they are called.

/// `diff_merges_config()`: returns whether the value is valid.
pub fn diff_merges_config(value: &[u8]) -> bool {
    let func = func_by_opt(value);
    if let Some(func) = func {
        SET_TO_DEFAULT.set(func);
    }
    func.is_some()
}

pub fn diff_merges_suppress_m_parsing() {
    SUPPRESS_M_PARSING.set(true);
}

/// `diff_merges_parse_opts()`: returns the number of arguments consumed.
pub fn diff_merges_parse_opts(revs: &mut RevInfo, args: &[Vec<u8>]) -> usize {
    let mut argcount = 1;
    match &args[0][..] {
        b"-m" if !SUPPRESS_M_PARSING.get() => {
            SET_TO_DEFAULT.get()(revs);
            revs.merges_need_diff = false;
        }
        b"-c" => {
            set_combined(revs);
            revs.merges_imply_patch = true;
        }
        b"--cc" => {
            set_dense_combined(revs);
            revs.merges_imply_patch = true;
        }
        b"--dd" => {
            set_first_parent(revs);
            revs.merges_imply_patch = true;
        }
        b"--remerge-diff" => {
            set_remerge_diff(revs);
            revs.merges_imply_patch = true;
        }
        b"--no-diff-merges" => set_none(revs),
        b"--combined-all-paths" => revs.combined_all_paths = true,
        _ => match parse_long_opt("diff-merges", args) {
            Some((optarg, n)) => {
                set_diff_merges(revs, optarg);
                argcount = n;
            }
            None => return 0,
        },
    }
    revs.explicit_diff_merges = true;
    argcount
}

pub fn diff_merges_suppress(revs: &mut RevInfo) {
    set_none(revs);
}

pub fn diff_merges_default_to_first_parent(revs: &mut RevInfo) {
    if !revs.explicit_diff_merges {
        revs.separate_merges = true;
    }
    if revs.separate_merges {
        revs.first_parent_merges = true;
    }
}

pub fn diff_merges_default_to_dense_combined(revs: &mut RevInfo) {
    if !revs.explicit_diff_merges {
        set_dense_combined(revs);
    }
}

pub fn diff_merges_set_dense_combined_if_unset(revs: &mut RevInfo) {
    if !revs.combine_merges {
        set_dense_combined(revs);
    }
}

pub fn diff_merges_setup_revs(revs: &mut RevInfo) {
    if !revs.combine_merges {
        revs.dense_combined_merges = false;
    }
    if !revs.separate_merges {
        revs.first_parent_merges = false;
    }
    if revs.combined_all_paths && !revs.combine_merges {
        die!("--combined-all-paths makes no sense without -c or --cc");
    }
    if revs.merges_imply_patch {
        revs.diff = true;
    }
    if (revs.merges_imply_patch || revs.merges_need_diff) && revs.diffopt.output_format == 0 {
        revs.diffopt.output_format = DIFF_FORMAT_PATCH;
    }
}
