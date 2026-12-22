//! `git read-tree`. Ported from builtin/read-tree.c, which carries the notice
//! "Copyright (C) Linus Torvalds, 2005".

use crate::cache_entry::CeRef;
use crate::config::repo_config;
use crate::entry::pending::{git_default_submodule_config, option_parse_recurse_submodules_worktree_updater};
use crate::environment::git_default_config;
use crate::lockfile::{LOCK_DIE_ON_ERROR, LockFile};
use crate::object_name::repo_get_oid;
use crate::parse_options::*;
use crate::parse_options_cb::{opt_dry_run, opt_quiet, opt_super_prefix, opt_verbose};
use crate::read_cache::{COMMIT_LOCK, set_alternate_index_output};
use crate::repository::{Repository, the_repository};
use crate::setup::setup_work_tree;
use crate::tree::parse_tree_indirect;
use crate::tree_walk::TreeDesc;
use crate::unpack_trees::{
    MAX_UNPACK_TREES, UnpackReset, UnpackTreesOptions, bind_merge, oneway_merge, threeway_merge, twoway_merge,
    unpack_trees,
};
use crate::usage::b;
use std::cell::{Cell, RefCell};

const USAGE: &[&str] =
    &["git read-tree [(-m [--trivial] [--aggressive] | --reset | --prefix=<prefix>)\n              \
     [-u | -i]] [--index-output=<file>] [--no-sparse-checkout]\n              \
     (--empty | <tree-ish1> [<tree-ish2> [<tree-ish3>]])"];

fn debug_stage(label: &str, ce: Option<&CeRef>, o: &UnpackTreesOptions<'_>) {
    printf!("{} ", label);
    match ce {
        None => printf!("(missing)\n"),
        Some(_) if o.is_df_conflict(ce) => printf!("(conflict)\n"),
        Some(ce) => {
            printf!("{:06o} #{} {} {}\n", ce.mode(), ce.stage(), b(ce.name()), &ce.oid().to_string()[..8]);
        }
    }
}

fn debug_merge(stages: &[Option<CeRef>], o: &UnpackTreesOptions<'_>) -> i32 {
    printf!("* {}-way merge\n", o.merge_size());
    debug_stage("index", stages[0].as_ref(), o);
    for (i, ce) in stages.iter().enumerate().take(o.merge_size() + 1).skip(1) {
        debug_stage(&format!("ent#{i}"), ce.as_ref(), o);
    }
    0
}

pub fn cmd_read_tree(
    mut args: Vec<Vec<u8>>,
    cmd_prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let repo = the_repository();
    let [read_empty, merge, trivial_merges_only, aggressive, reset, update] = [const { Cell::new(false) }; 6];
    let [index_only, dry_run, skip_sparse_checkout, debug_unpack] = [const { Cell::new(false) }; 4];
    let (verbose_update, quiet) = (Cell::new(0), Cell::new(0));
    let (prefix, super_prefix): (RefCell<OptString>, RefCell<OptString>) = Default::default();
    let options = [
        opt_super_prefix(&super_prefix),
        opt_callback(0, "index-output", "file", "write resulting index to <file>", |_, arg, unset| {
            bug_on_opt_neg(unset);
            set_alternate_index_output(arg);
            0
        })
        .flags(PARSE_OPT_NONEG),
        opt_bool(0, "empty", &read_empty, "only empty the index"),
        opt_verbose(&verbose_update, "be verbose"),
        opt_group("Merging"),
        opt_bool(b'm', "", &merge, "perform a merge in addition to a read"),
        opt_bool(0, "trivial", &trivial_merges_only, "3-way merge if no file level merging required"),
        opt_bool(0, "aggressive", &aggressive, "3-way merge in presence of adds and removes"),
        opt_bool(0, "reset", &reset, "same as -m, but discard unmerged entries"),
        opt_string(0, "prefix", &prefix, "<subdirectory>/", "read the tree into the index under <subdirectory>/")
            .flags(PARSE_OPT_NONEG),
        opt_bool(b'u', "", &update, "update working tree with merge result"),
        opt_callback(
            0,
            "exclude-per-directory",
            "gitignore",
            "allow explicitly ignored files to be overwritten",
            |_, arg, unset| {
                bug_on_opt_neg(unset);
                if !update.get() {
                    die!("--exclude-per-directory is meaningless unless -u");
                }
                if arg != Some(b".gitignore") {
                    die!("--exclude-per-directory argument must be .gitignore");
                }
                0
            },
        )
        .flags(PARSE_OPT_NONEG),
        opt_bool(b'i', "", &index_only, "don't check the working tree after merging"),
        opt_dry_run(&dry_run, "don't update the index or the work tree"),
        opt_bool(0, "no-sparse-checkout", &skip_sparse_checkout, "skip applying sparse checkout filter"),
        opt_bool(0, "debug-unpack", &debug_unpack, "debug unpack-trees"),
        opt_callback(
            0,
            "recurse-submodules",
            "checkout",
            "control recursive updating of submodules",
            |opt, arg, unset| option_parse_recurse_submodules_worktree_updater(opt.long(), arg, unset),
        )
        .flags(PARSE_OPT_OPTARG),
        opt_quiet(&quiet, "suppress feedback messages"),
    ];

    repo_config(Some(repo), &mut |var, value, kvi| match var {
        b"submodule.recurse" => git_default_submodule_config(var, value),
        _ => git_default_config(var, value, kvi),
    });

    let argc = parse_options(&mut args, cmd_prefix, &options, USAGE, 0);
    drop(options);

    let prefix = prefix.into_inner();
    let (reset, update, index_only) = (reset.get(), update.get(), index_only.get());
    if u32::from(merge.get()) + u32::from(reset) + u32::from(prefix.is_some()) > 1 {
        die!("Which one? -m, --reset, or --prefix?");
    }

    // Prefix should not start with a directory separator
    if prefix.as_ref().is_some_and(|p| p.starts_with(b"/")) {
        die!("Invalid prefix, prefix cannot start with '/'");
    }

    repo.settings_mut().command_requires_full_index = false;

    let mut lock_file = LockFile::new();
    repo.hold_locked_index(&mut lock_file, LOCK_DIE_ON_ERROR);

    // NEEDSWORK
    //
    // The old index should be read anyway even if we're going to destroy all index
    // entries because we still need to preserve certain information such as index
    // version or split-index mode.
    let index = repo.index();
    let has_prefix = prefix.is_some();
    let merges = reset || merge.get() || has_prefix;
    if merges && repo.read_index_unmerged() != 0 && !reset {
        die!("You need to resolve your current index first");
    }
    index.resolve_undo_clear();

    let mut trees = Vec::new();
    for arg in &args[..argc] {
        let Some(oid) = repo_get_oid(repo, arg) else { die!("Not a valid object name {}", b(arg)) };
        if trees.len() >= MAX_UNPACK_TREES {
            die!("I cannot read more than {} trees", MAX_UNPACK_TREES);
        }
        match parse_tree_indirect(repo, &oid) {
            Some(tree) => trees.push(tree),
            None => die!("failed to unpack tree object {}", b(arg)),
        }
    }
    if trees.is_empty() && !read_empty.get() && !merges {
        warning!("read-tree: emptying the index with no arguments is deprecated; use --empty");
    } else if !trees.is_empty() && read_empty.get() {
        die!("passing trees as arguments contradicts --empty");
    }

    if index_only && update {
        die!("-u and -i at the same time makes no sense");
    }
    if (update || index_only) && !merges {
        die!("{} is meaningless without -m, --reset, or --prefix", if update { "-u" } else { "-i" });
    }
    if merges && !index_only {
        setup_work_tree(repo);
    }

    if skip_sparse_checkout.get() {
        index.ensure_full_index();
    }

    let mut opts = UnpackTreesOptions::new(index.clone());
    opts.dst_index = Some(index.clone());
    opts.merge = merges;
    opts.update = update;
    opts.index_only = index_only;
    opts.trivial_merges_only = trivial_merges_only.get();
    opts.verbose_update = verbose_update.get() != 0;
    opts.aggressive = aggressive.get();
    opts.skip_sparse_checkout = skip_sparse_checkout;
    opts.quiet = quiet.get() != 0;
    opts.dry_run = dry_run.get();
    opts.debug_unpack = debug_unpack.get();
    opts.prefix = prefix;
    opts.super_prefix = super_prefix.into_inner();
    if reset {
        opts.reset = UnpackReset::OverwriteUntracked;
    }

    if merges {
        opts.func = Some(match trees.len() {
            0 => die!("you must specify at least one tree to merge"),
            1 if has_prefix => Box::new(bind_merge),
            1 => Box::new(oneway_merge),
            2 => {
                opts.initial_checkout = index.is_unborn();
                Box::new(twoway_merge)
            }
            _ => Box::new(threeway_merge),
        });
        opts.head_idx = if trees.len() >= 3 { trees.len() - 1 } else { 1 };
    }
    if opts.debug_unpack {
        opts.func = Some(Box::new(debug_merge));
    }

    // If we're going to prime_cache_tree later, skip cache tree update
    let prime = trees.len() == 1 && !has_prefix;
    opts.skip_cache_tree_update = prime;

    *index.cache_tree.borrow_mut() = None;
    let mut buffers = Vec::new();
    for tree in &trees {
        if tree.parse(repo) < 0 {
            return 128;
        }
        buffers.push(tree.buffer().unwrap_or_default());
    }
    let t: Vec<TreeDesc<'_>> = buffers.iter().map(|buf| TreeDesc::new(repo.hash_algo(), buf)).collect();
    if unpack_trees(&t, &opts) != 0 {
        return 128;
    }

    if opts.debug_unpack || opts.dry_run {
        return 0; // do not write the index out
    }

    // When reading only one tree (either the most basic form, "-m ent" or "--reset
    // ent" form), we can obtain a fully valid cache-tree because the index must
    // match exactly what came from the tree.
    if prime {
        index.prime_cache_tree(repo, trees[0]);
    }

    if !index.write_locked(&mut lock_file, COMMIT_LOCK) {
        die!("unable to write new index file");
    }
    0
}
