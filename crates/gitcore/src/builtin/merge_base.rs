//! `git merge-base`. Ported from builtin/merge-base.c.

use crate::alloc::CommitRef;
use crate::commit::{get_fork_point, lookup_commit_reference};
use crate::commit_reach::{
    MERGE_BASE_FIND_ALL, get_octopus_merge_bases, reduce_heads, repo_get_merge_bases_many_dirty, repo_in_merge_bases,
};
use crate::config::repo_config;
use crate::environment::git_default_config;
use crate::object_name::repo_get_oid;
use crate::parse_options::*;
use crate::repository::{Repository, the_repository};
use crate::stdio;
use crate::usage::b;
use std::cell::Cell;

const USAGE: &[&str] = &[
    "git merge-base [-a | --all] <commit> <commit>...",
    "git merge-base [-a | --all] --octopus <commit>...",
    "git merge-base --is-ancestor <commit> <commit>",
    "git merge-base --independent <commit>...",
    "git merge-base --fork-point <ref> [<commit>]",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Default,
    Octopus,
    Independent,
    IsAncestor,
    ForkPoint,
}

/// Prints all or the first of them. Returns 1 if there is none.
fn show(commits: &[CommitRef], show_all: bool) -> i32 {
    for commit in commits.iter().take(if show_all { usize::MAX } else { 1 }) {
        printf!("{}\n", commit.object.oid);
    }
    i32::from(commits.is_empty())
}

fn show_merge_base(rev: &[CommitRef], show_all: bool) -> i32 {
    let flags = if show_all { MERGE_BASE_FIND_ALL } else { 0 };
    match repo_get_merge_bases_many_dirty(the_repository(), rev[0], &rev[1..], flags) {
        Some(result) => show(&result, show_all),
        None => -1,
    }
}

fn get_commit_reference(arg: &[u8]) -> CommitRef {
    let r = the_repository();
    let Some(revkey) = repo_get_oid(r, arg) else { die!(raw "Not a valid object name {}", b(arg)) };
    lookup_commit_reference(r, &revkey).unwrap_or_else(|| die!(raw "Not a valid commit name {}", b(arg)))
}

/// Upstream looks at the last one first.
fn get_commit_references(args: &[Vec<u8>]) -> Vec<CommitRef> {
    let mut revs: Vec<CommitRef> = args.iter().rev().map(|arg| get_commit_reference(arg)).collect();
    revs.reverse();
    revs
}

fn handle_is_ancestor(args: &[Vec<u8>]) -> i32 {
    let [one, two] = args else { die!("--is-ancestor takes exactly two commits") };
    let (one, two) = (get_commit_reference(one), get_commit_reference(two));
    match repo_in_merge_bases(the_repository(), one, two) {
        Some(ret) => i32::from(!ret),
        None => stdio::exit(128),
    }
}

fn handle_fork_point(args: &[Vec<u8>]) -> i32 {
    let r = the_repository();
    let commitname = args.get(1).map_or(&b"HEAD"[..], Vec::as_slice);
    let Some(oid) = repo_get_oid(r, commitname) else { die!(raw "Not a valid object name: '{}'", b(commitname)) };
    let derived = lookup_commit_reference(r, &oid);
    let Some(fork_point) = get_fork_point(&args[0], derived) else { return 1 };
    printf!("{}\n", fork_point.object.oid);
    0
}

pub fn cmd_merge_base(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let show_all = Cell::new(false);
    let cmdmode = Cell::new(Mode::Default);
    let options = [
        opt_bool(b'a', "all", &show_all, "output all common ancestors"),
        opt_cmdmode(0, "octopus", &cmdmode, "find ancestors for a single n-way merge", Mode::Octopus),
        opt_cmdmode(0, "independent", &cmdmode, "list revs not reachable from others", Mode::Independent),
        opt_cmdmode(0, "is-ancestor", &cmdmode, "is the first one ancestor of the other?", Mode::IsAncestor),
        opt_cmdmode(0, "fork-point", &cmdmode, "find where <commit> forked from reflog of <ref>", Mode::ForkPoint),
    ];
    repo_config(Some(the_repository()), &mut |var, value, kvi| git_default_config(var, value, kvi));
    let argc = parse_options(&mut args, prefix, &options, USAGE, 0);
    let show_all = show_all.get();
    let incompatible = |option: &str| -> ! { die!("options '{}' and '{}' cannot be used together", option, "--all") };

    match cmdmode.get() {
        Mode::IsAncestor => {
            if argc < 2 {
                usage_with_options(USAGE, &options);
            }
            if show_all {
                incompatible("--is-ancestor");
            }
            handle_is_ancestor(&args)
        }
        Mode::Independent => {
            if show_all {
                incompatible("--independent");
            }
            show(&reduce_heads(&get_commit_references(&args)), true)
        }
        Mode::Octopus => match get_octopus_merge_bases(&get_commit_references(&args)) {
            Some(result) => show(&reduce_heads(&result), show_all),
            None => 128,
        },
        Mode::ForkPoint => {
            if !(1..=2).contains(&argc) {
                usage_with_options(USAGE, &options);
            }
            handle_fork_point(&args)
        }
        Mode::Default => {
            if argc < 2 {
                usage_with_options(USAGE, &options);
            }
            let rev: Vec<CommitRef> = args.iter().map(|arg| get_commit_reference(arg)).collect();
            show_merge_base(&rev, show_all)
        }
    }
}
