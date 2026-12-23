//! `git backfill`. Ported from builtin/backfill.c.

use crate::config::repo_config;
use crate::diff::DIFF_PICKAXE_REGEX;
use crate::dir::get_sparse_checkout_patterns;
use crate::environment::git_default_config;
use crate::list_objects_filter_options::ListObjectsFilterChoice;
use crate::object::ObjectType;
use crate::parse_options::*;
use crate::path_walk::{PathWalkInfo, path_walk_filter_compatible, walk_objects_by_path};
use crate::promisor_remote::promisor_remote_get_direct;
use crate::repository::{Repository, the_repository};
use crate::revision::{RevInfo, setup_revisions};
use crate::usage::b;
use std::cell::Cell;

const USAGE: &[&str] =
    &["git backfill [--min-batch-size=<n>] [--[no-]sparse] [--[no-]include-edges] [<revision-range>]"];

fn reject_unsupported_rev_list_options(revs: &RevInfo) {
    let reject = |given: bool, option: &str| {
        if given {
            die!("'{}' cannot be used with 'git backfill'", option);
        }
    };
    let regex = revs.diffopt.pickaxe_opts & DIFF_PICKAXE_REGEX != 0;
    reject(revs.diffopt.pickaxe.is_some(), if regex { "-G" } else { "-S" });
    reject(revs.diffopt.filter != 0 || revs.diffopt.filter_not != 0, "--diff-filter");
    reject(revs.diffopt.flags.follow_renames, "--follow");
    reject(revs.line_level_traverse, "-L");
    reject(revs.explicit_diff_merges, "--diff-merges");
    if !path_walk_filter_compatible(&revs.filter) {
        die!("cannot backfill with these filter options");
    }
    if matches!(revs.filter.choice, ListObjectsFilterChoice::BlobLimit(limit) if limit != 0) {
        die!("cannot backfill with blob size limits");
    }
}

fn do_backfill(repo: &'static Repository, revs: &mut RevInfo, min_batch_size: usize, sparse: bool, edges: bool) -> i32 {
    let pl = sparse.then(get_sparse_checkout_patterns);
    if let Some(None) = pl {
        return error!("problem loading sparse-checkout");
    }

    // Walk from HEAD if otherwise unspecified.
    if revs.pending.is_empty() {
        revs.add_head_to_pending();
    }
    if edges {
        revs.edge_hint = true;
    }

    let download_batch = |batch: &mut Vec<_>| {
        promisor_remote_get_direct(repo, batch);
        batch.clear();

        // We likely have a new packfile. Add it to the packed list to
        // avoid possible duplicate downloads of the same objects.
        repo.objects().reprepare();
    };
    let mut current_batch = Vec::new();
    let mut info = PathWalkInfo::new(revs, |_, list, type_| {
        if type_ == ObjectType::Blob {
            current_batch.extend(list.iter().filter(|oid| !repo.objects().has_object(oid, 0)).copied());
            if current_batch.len() >= min_batch_size {
                download_batch(&mut current_batch);
            }
        }
        0
    });
    (info.tags, info.commits, info.trees) = (false, false, false);
    info.pl_sparse_trees = sparse;
    info.pl = pl.flatten();
    let ret = walk_objects_by_path(&mut info);
    drop(info);

    // Download the objects that did not fill a batch.
    if ret == 0 {
        download_batch(&mut current_batch);
    }
    ret
}

pub fn cmd_backfill(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let repo = the_repository();
    let min_batch_size = Cell::new(50000usize);
    let sparse = Cell::new(None);
    let include_edges = Cell::new(true);
    let options = [
        opt_unsigned(0, "min-batch-size", &min_batch_size, "Minimum number of objects to request at a time"),
        opt_bool(0, "sparse", &sparse, "Restrict the missing objects to the current sparse-checkout"),
        opt_bool(0, "include-edges", &include_edges, "Include blobs from boundary commits in the backfill"),
    ];

    show_usage_with_options_if_asked(&args, USAGE, &options);
    let flags = PARSE_OPT_KEEP_UNKNOWN_OPT | PARSE_OPT_KEEP_ARGV0 | PARSE_OPT_KEEP_DASHDASH;
    parse_options(&mut args, prefix, &options, USAGE, flags);

    let mut revs = RevInfo::new(repo, prefix);
    let args = setup_revisions(args, &mut revs, None);
    if let Some(arg) = args.get(1) {
        die!("unrecognized argument: {}", b(arg));
    }
    reject_unsupported_rev_list_options(&revs);

    repo_config(Some(repo), &mut |var, value, kvi| git_default_config(var, value, kvi));
    let sparse = sparse.get().unwrap_or_else(|| repo.cfg().apply_sparse_checkout.get());
    do_backfill(repo, &mut revs, min_batch_size.get(), sparse, include_edges.get())
}
