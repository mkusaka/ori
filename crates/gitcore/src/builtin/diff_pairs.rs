//! `git diff-pairs`. Ported from builtin/diff-pairs.c.

use crate::config::repo_config;
use crate::cstdlib::{c_str, strtoul_ui};
use crate::diff::*;
use crate::diffcore::{DiffFilespec, MAX_SCORE, diff_queue};
use crate::hash::{HashAlgo, ObjectId};
use crate::hex::parse_oid_hex;
use crate::object::{parse_mode, s_isdir};
use crate::parse_options::*;
use crate::repository::{Repository, the_repository};
use crate::revision::{RevInfo, setup_revisions};
use crate::stdio::stdin;
use crate::strbuf::getwholeline;
use crate::usage::b;
use std::cell::RefCell;
use std::mem;

const USAGE: &[&str] = &["git diff-pairs -z [<diff-options>]"];

fn parse_mode_or_die(text: &mut &[u8]) -> u32 {
    let Some((mode, rest)) = parse_mode(text) else { die!("unable to parse mode: {}", b(text)) };
    *text = rest;
    u32::from(mode)
}

fn parse_oid_or_die(text: &mut &[u8], algo: HashAlgo) -> ObjectId {
    let parsed = parse_oid_hex(text, algo).and_then(|(oid, rest)| Some((oid, rest.strip_prefix(b" ")?)));
    let Some((oid, rest)) = parsed else { die!("unable to parse object id: {}", b(text)) };
    *text = rest;
    oid
}

/// Reads up to a NUL.
fn read_field() -> Option<Vec<u8>> {
    let mut sb = Vec::new();
    if !getwholeline(&mut sb, &mut stdin(), 0) {
        return None;
    }
    sb.truncate(c_str(&sb).len());
    Some(sb)
}

pub fn cmd_diff_pairs(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: Option<&'static Repository>) -> i32 {
    let repo = repo.unwrap_or_else(the_repository);
    let mut revs = RevInfo::new(repo, prefix);

    // Diff options are usually parsed implicitly as part of
    // setup_revisions(). Explicitly handle parsing to ensure options are
    // printed in the usage message.
    let diffopt = RefCell::new(mem::replace(&mut revs.diffopt, DiffOptions::new(repo)));
    show_usage_with_options_if_asked(&args, USAGE, &add_diff_options(&diffopt));

    repo_config(Some(repo), &mut |var, value, kvi| git_diff_basic_config(var, value, kvi));
    diffopt.borrow_mut().no_free = true;
    revs.disable_stdin = true;
    revs.abbrev = 0;
    revs.diff = true;

    let flags = PARSE_OPT_KEEP_ARGV0 | PARSE_OPT_KEEP_DASHDASH;
    parse_options(&mut args, prefix, &add_diff_options(&diffopt), USAGE, flags);
    revs.diffopt = diffopt.into_inner();

    let args = setup_revisions(args, &mut revs, None);
    if args.len() > 1 {
        usagef!("unrecognized argument: {}", b(&args[0]));
    }

    // With the -z option, both command input and raw output are
    // NUL-delimited (this mode does not affect patch output). At present
    // only NUL-delimited raw diff formatted input is supported.
    if revs.diffopt.line_termination != 0 {
        usagef!("working without -z is not supported");
    }

    if revs.prune_data.nr() != 0 {
        usagef!("pathspec arguments not supported");
    }

    if !revs.pending.is_empty() || revs.max_count != -1 || revs.min_age != u64::MAX || revs.max_age != u64::MAX {
        usagef!("revision arguments not allowed");
    }

    let opt = &mut revs.diffopt;
    if opt.output_format == 0 {
        opt.output_format = DIFF_FORMAT_PATCH;
    }

    // If rename detection is not requested, use rename information from the
    // raw diff formatted input. Setting skip_resolving_statuses ensures
    // diffcore_std() does not mess with rename information already present
    // in queued filepairs.
    if opt.detect_rename == 0 {
        opt.skip_resolving_statuses = true;
    }

    while let Some(meta) = read_field() {
        if meta.is_empty() {
            diffcore_std(opt);
            diff_flush(opt);
            // When the diff queue is explicitly flushed, append a
            // NUL byte to separate batches of diffs.
            let mut out = opt.out();
            out.write(b"\0");
            out.flush();
            continue;
        }

        let Some(mut p) = meta.strip_prefix(b":") else { die!("invalid raw diff input") };

        let mode_a = parse_mode_or_die(&mut p);
        let mode_b = parse_mode_or_die(&mut p);

        if s_isdir(mode_a) || s_isdir(mode_b) {
            die!("tree objects not supported");
        }

        let oid_a = parse_oid_or_die(&mut p, repo.hash_algo());
        let oid_b = parse_oid_or_die(&mut p, repo.hash_algo());

        let (status, p) = p.split_first().map_or((0, p), |(&status, p)| (status, p));

        let Some(path) = read_field() else { die!("got EOF while reading path") };

        let mut queue = mem::take(&mut opt.queue);
        let pair = match status {
            DIFF_STATUS_ADDED | DIFF_STATUS_DELETED => {
                let added = status == DIFF_STATUS_ADDED;
                let change = DiffAddRemove {
                    addremove: if added { b'+' } else { b'-' },
                    mode: if added { mode_b } else { mode_a },
                    oid: if added { &oid_b } else { &oid_a },
                    oid_valid: true,
                    fullpath: &path,
                    dirty_submodule: 0,
                };
                diff_queue_addremove(&mut queue, opt, &change)
            }

            DIFF_STATUS_TYPE_CHANGED | DIFF_STATUS_MODIFIED => {
                let change = DiffChange {
                    old_mode: mode_a,
                    new_mode: mode_b,
                    old_oid: &oid_a,
                    new_oid: &oid_b,
                    old_oid_valid: true,
                    new_oid_valid: true,
                    fullpath: &path,
                    old_dirty_submodule: 0,
                    new_dirty_submodule: 0,
                };
                diff_queue_change(&mut queue, opt, &change)
            }

            DIFF_STATUS_RENAMED | DIFF_STATUS_COPIED => {
                let Some(path_dst) = read_field() else { die!("got EOF while reading destination path") };

                let one = DiffFilespec::new(path);
                let two = DiffFilespec::new(path_dst);
                one.fill(&oid_a, true, mode_a);
                two.fill(&oid_b, true, mode_b);
                let pair = diff_queue(&mut queue, one, two);

                let Some(score) = strtoul_ui(p) else { die!("unable to parse rename/copy score: {}", b(p)) };
                pair.score.set(score.wrapping_mul(MAX_SCORE as u32).wrapping_div(100) as u16);
                pair.renamed_pair.set(true);
                Some(pair)
            }

            _ => die!("unknown diff status: {}", b(&[status])),
        };
        if let Some(pair) = pair {
            pair.status.set(status);
        }
        opt.queue = queue;
    }

    opt.no_free = false;
    diffcore_std(opt);
    diff_flush(opt);
    diff_result_code(opt)
}
