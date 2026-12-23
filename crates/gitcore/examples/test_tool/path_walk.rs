//! t/helper/test-path-walk.c

use gitcore::dir::PatternList;
use gitcore::list_objects_filter_options::{
    ListObjectsFilterChoice, ListObjectsFilterOptions, opt_parse_list_objects_filter,
};
use gitcore::object::ObjectType;
use gitcore::parse_options::*;
use gitcore::path_walk::{PathWalkInfo, walk_objects_by_path};
use gitcore::repository::the_repository;
use gitcore::revision::{RevInfo, UNINTERESTING, setup_revisions};
use gitcore::usage::b;
use gitcore::{BUG, printf, setup, strbuf, usagef};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const USAGE: &str = "test-tool path-walk <options> -- <revision-options>";

pub fn cmd_path_walk(args: &mut Vec<Vec<u8>>) -> i32 {
    let r = the_repository();
    let [blobs, commits, tags, trees] = std::array::from_fn(|_| Cell::new(true));
    let [prune, edge_aggressive, stdin_pl] = std::array::from_fn(|_| Cell::new(false));
    let pl_sparse_trees = Cell::new(true);
    let filter_options = RefCell::new(ListObjectsFilterOptions::default());
    let options = [
        opt_bool(0, "blobs", &blobs, "toggle inclusion of blob objects"),
        opt_bool(0, "commits", &commits, "toggle inclusion of commit objects"),
        opt_bool(0, "tags", &tags, "toggle inclusion of tag objects"),
        opt_bool(0, "trees", &trees, "toggle inclusion of tree objects"),
        opt_bool(0, "prune", &prune, "toggle pruning of uninteresting paths"),
        opt_bool(0, "edge-aggressive", &edge_aggressive, "toggle aggressive edge walk"),
        opt_bool(0, "stdin-pl", &stdin_pl, "read a pattern list over stdin"),
        opt_bool(0, "pl-sparse-trees", &pl_sparse_trees, "toggle pruning of trees by sparse patterns"),
        opt_parse_list_objects_filter(&filter_options),
    ];

    setup::setup_git_directory(r);
    let mut revs = RevInfo::new(r, None);

    parse_options(args, None, &options, &[USAGE], PARSE_OPT_KEEP_UNKNOWN_OPT | PARSE_OPT_KEEP_ARGV0);
    drop(options);
    if args.len() <= 1 {
        usagef!("{}", USAGE);
    }
    setup_revisions(std::mem::take(args), &mut revs, None);

    // Apply the filter after setup_revisions to avoid the --objects check.
    let filter_options = filter_options.into_inner();
    if filter_options.choice != ListObjectsFilterChoice::Disabled {
        revs.filter = filter_options;
    }

    let mut batch_nr = 0;
    let [mut commit_nr, mut tree_nr, mut blob_nr, mut tag_nr] = [0; 4];
    let mut info = PathWalkInfo::new(&mut revs, |path, oids, ty| {
        *match ty {
            ObjectType::Tree => &mut tree_nr,
            ObjectType::Blob => &mut blob_nr,
            ObjectType::Commit => &mut commit_nr,
            ObjectType::Tag => &mut tag_nr,
            _ => BUG!("we do not understand this type"),
        } += oids.len();

        // This should never be output during tests.
        if oids.is_empty() {
            printf!("{}:{}:{}:EMPTY\n", batch_nr, ty.name(), b(path));
        }
        for oid in oids {
            let uninteresting = r.lookup_unknown_object(oid).has(UNINTERESTING);
            let mark = if uninteresting { ":UNINTERESTING" } else { "" };
            printf!("{}:{}:{}:{}{}\n", batch_nr, ty.name(), b(path), oid, mark);
        }
        batch_nr += 1;
        0
    });
    (info.blobs, info.commits, info.tags, info.trees) = (blobs.get(), commits.get(), tags.get(), trees.get());
    info.prune_all_uninteresting = prune.get();
    info.edge_aggressive = edge_aggressive.get();

    if stdin_pl.get() {
        info.pl_sparse_trees = pl_sparse_trees.get();
        let mut input = Vec::new();
        strbuf::read(&mut input, 0, 0);
        let mut pl = PatternList { use_cone_patterns: true, ..Default::default() };
        pl.add_from_buffer(&input, &Rc::from(&b""[..]));
        info.pl = Some(pl);
    }

    let res = walk_objects_by_path(&mut info);
    drop(info);
    printf!("commits:{}\ntrees:{}\nblobs:{}\ntags:{}\n", commit_nr, tree_nr, blob_nr, tag_nr);
    res
}
