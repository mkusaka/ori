//! `git diff-tree`. Ported from builtin/diff-tree.c.

use crate::alloc::{CommitRef, TreeRef};
use crate::commit::{list_free, list_insert, lookup_commit, lookup_commit_reference};
use crate::config::repo_config;
use crate::ctype::isspace;
use crate::diff::*;
use crate::diff_lib::{diff_get_merge_base, rev_result_code};
use crate::hex::parse_oid_hex;
use crate::notes::load_display_notes;
use crate::object::ObjectType;
use crate::precompose_utf8::precompose_argv_prefix;
use crate::pretty::{UserformatWant, userformat_find_requirements};
use crate::repository::{Repository, the_repository};
use crate::revision::{RevInfo, UNINTERESTING};
use crate::revision::{SetupRevisionOpt, setup_revisions};
use crate::stdio;
use crate::tree::lookup_tree;
use crate::tree_diff::diff_tree_oid;
use crate::usage::show_usage_if_asked;
use std::cell::Cell;

fn usage_text() -> String {
    format!(
        "git diff-tree [--stdin] [-m] [-s] [-v] [--no-commit-id] [--pretty]
              [-t] [-r] [-c | --cc] [--combined-all-paths] [--root] [--merge-base]
              [<common-diff-options>] <tree-ish> [<tree-ish>] [<path>...]

  -r            diff recursively
  -c            show combined diff for merge commits
  --cc          show combined diff for merge commits removing uninteresting hunks
  --combined-all-paths
                show name of file in all parents for combined diffs
  --root        include the initial commit as diff against /dev/null
{COMMON_DIFF_OPTIONS_HELP}"
    )
}

/// Splits off a space and an object name.
fn next_oid(p: &[u8]) -> Option<(crate::hash::ObjectId, &[u8])> {
    let (&space, rest) = p.split_first()?;
    if isspace(space) { parse_oid_hex(rest, the_repository().hash_algo()) } else { None }
}

/// Diff one or more commits.
fn stdin_diff_commit(rev: &mut RevInfo, commit: CommitRef, mut p: &[u8]) {
    // Graft the fake parents locally to the commit
    let list = Cell::new(None);
    let mut tail = &list;
    let mut grafted = false;
    while let Some((oid, rest)) = next_oid(p) {
        p = rest;
        if !grafted {
            // Free the real parent list
            list_free(commit.parents());
            commit.set_parents(None);
            grafted = true;
        }
        if let Some(parent) = lookup_commit(rev.repo, &oid) {
            list_insert(parent, tail);
            tail = &tail.get().expect("just inserted").next;
        }
    }
    if grafted {
        commit.set_parents(list.get());
    }
    rev.log_tree_commit(commit);
}

/// Diff two trees.
fn stdin_diff_trees(rev: &mut RevInfo, tree1: TreeRef, p: &[u8]) {
    let Some((oid, b"")) = next_oid(p) else {
        error!("Need exactly two trees, separated by a space");
        return;
    };
    let Some(tree2) = lookup_tree(rev.repo, &oid).filter(|tree| tree.parse(rev.repo) == 0) else { return };
    printf!("{} {}\n", tree1.object.oid, tree2.object.oid);
    diff_tree_oid(Some(&tree1.object.oid), Some(&tree2.object.oid), b"", &mut rev.diffopt);
    rev.log_tree_diff_flush();
}

fn diff_tree_stdin(rev: &mut RevInfo, line: &[u8]) {
    let Some(line) = line.strip_suffix(b"\n") else { return };
    let Some((oid, p)) = parse_oid_hex(line, rev.repo.hash_algo()) else { return };
    let Some(obj) = rev.repo.parse_object(&oid) else { return };
    match obj.type_() {
        ObjectType::Commit => stdin_diff_commit(rev, obj.as_commit().expect("checked"), p),
        ObjectType::Tree => stdin_diff_trees(rev, obj.as_tree().expect("checked"), p),
        ty => {
            error!("Object {} is a {}, not a commit or tree", oid, ty.name());
        }
    }
}

fn diff_tree_tweak_rev(rev: &mut RevInfo) {
    if rev.diffopt.output_format == 0 {
        rev.diffopt.output_format = if rev.dense_combined_merges { DIFF_FORMAT_PATCH } else { DIFF_FORMAT_RAW };
    }
}

/// `fgets()` with a buffer of 1000 bytes, up to the first NUL
fn fgets() -> Option<Vec<u8>> {
    let mut line = Vec::new();
    while line.len() < 999
        && let Some(c) = stdio::stdin().getc()
    {
        line.push(c);
        if c == b'\n' {
            break;
        }
    }
    if line.is_empty() {
        return None;
    }
    if let Some(nul) = line.iter().position(|&c| c == 0) {
        line.truncate(nul);
    }
    Some(line)
}

pub fn cmd_diff_tree(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _: Option<&'static Repository>) -> i32 {
    let r = the_repository();
    let usage = usage_text();
    show_usage_if_asked(&args, &usage);

    repo_config(Some(r), &mut git_diff_basic_config); // no "diff" UI options
    r.settings_mut().command_requires_full_index = false;

    let mut opt = RevInfo::new(r, prefix);
    r.read_index();
    opt.abbrev = 0;
    opt.diff = true;
    opt.disable_stdin = true;
    let s_r_opt = SetupRevisionOpt { tweak: Some(diff_tree_tweak_rev), ..Default::default() };

    precompose_argv_prefix(&mut args, prefix);
    let args = setup_revisions(args, &mut opt, Some(&s_r_opt));

    let mut w = UserformatWant::default();
    userformat_find_requirements(None, &mut w);
    if !opt.show_notes_given && w.notes {
        opt.show_notes = true;
    }
    if opt.show_notes {
        load_display_notes(Some(&opt.notes_opt));
    }

    let (mut read_stdin, mut merge_base) = (false, false);
    for arg in &args[1..] {
        match arg.as_slice() {
            b"--stdin" => read_stdin = true,
            b"--merge-base" => merge_base = true,
            _ => usagef!("{}", usage),
        }
    }

    if read_stdin && merge_base {
        die!("options '{}' and '{}' cannot be used together", "--stdin", "--merge-base");
    }
    if merge_base && opt.pending.len() != 2 {
        die!("--merge-base only works with two commits");
    }

    opt.diffopt.rotate_to_strict = true;

    // NOTE! We expect "a..b" to expand to "^a b" but it is
    // perfectly valid for revision range parser to yield "b ^a",
    // which means the same thing. If we get the latter, i.e. the
    // second one is marked UNINTERESTING, we recover the original
    // order the user gave, i.e. "a..b", by swapping the trees.
    let pending: Vec<_> = opt.pending.iter().map(|entry| entry.item).collect();
    match pending[..] {
        [] if !read_stdin => usagef!("{}", usage),
        [tree1] => {
            if let Some(commit) = lookup_commit_reference(r, &tree1.oid) {
                opt.log_tree_commit(commit);
            }
        }
        [tree1, tree2] => {
            let (one, two) = if merge_base {
                (diff_get_merge_base(&opt), tree2.oid)
            } else if tree2.has(UNINTERESTING) {
                (tree2.oid, tree1.oid)
            } else {
                (tree1.oid, tree2.oid)
            };
            diff_tree_oid(Some(&one), Some(&two), b"", &mut opt.diffopt);
            opt.log_tree_diff_flush();
        }
        _ => {}
    }

    if read_stdin {
        let mut saved_nrl = 0;
        let mut saved_dcctc = false;

        opt.diffopt.rotate_to_strict = false;
        opt.diffopt.no_free = true;
        while let Some(line) = fgets() {
            if parse_oid_hex(&line, r.hash_algo()).is_none() {
                let mut out = stdio::stdout();
                out.write(&line);
                out.flush();
            } else {
                diff_tree_stdin(&mut opt, &line);
                saved_nrl = saved_nrl.max(opt.diffopt.needed_rename_limit);
                saved_dcctc |= opt.diffopt.degraded_cc_to_c;
            }
        }
        opt.diffopt.degraded_cc_to_c = saved_dcctc;
        opt.diffopt.needed_rename_limit = saved_nrl;
        opt.diffopt.no_free = false;
        diff_free(&mut opt.diffopt);
    }

    rev_result_code(&mut opt)
}
