//! `git write-tree`. Ported from builtin/write-tree.c.
//
// Copyright (C) Linus Torvalds, 2005

use crate::cache_tree::{WRITE_TREE_IGNORE_CACHE_TREE, WRITE_TREE_MISSING_OK, WriteTreeError};
use crate::config::repo_config;
use crate::environment::git_default_config;
use crate::parse_options::*;
use crate::repository::{Repository, the_repository};
use crate::usage::b;
use std::cell::{Cell, RefCell};

const USAGE: &[&str] = &["git write-tree [--missing-ok] [--prefix=<prefix>/]"];

pub fn cmd_write_tree(
    mut args: Vec<Vec<u8>>,
    cmd_prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let r = the_repository();
    let flags = Cell::new(0u32);
    let tree_prefix: RefCell<OptString> = RefCell::default();
    let me = "git-write-tree";
    let options = [
        opt_bit(0, "missing-ok", &flags, "allow missing objects", WRITE_TREE_MISSING_OK),
        opt_string(0, "prefix", &tree_prefix, "<prefix>/", "write tree object for a subdirectory <prefix>"),
        opt_bit(0, "ignore-cache-tree", &flags, "only useful for debugging", WRITE_TREE_IGNORE_CACHE_TREE)
            .flags(PARSE_OPT_HIDDEN | PARSE_OPT_NOARG),
    ];
    repo_config(Some(r), &mut |var, value, kvi| git_default_config(var, value, kvi));
    parse_options(&mut args, cmd_prefix, &options, USAGE, 0);

    r.settings_mut().command_requires_full_index = false;

    let tree_prefix = tree_prefix.borrow();
    match r.index().write_as_tree(r.index_file(), flags.get(), tree_prefix.as_deref()) {
        Ok(oid) => printf!("{}\n", oid),
        Err(WriteTreeError::UnmergedIndex) => die!("{}: error building trees", me),
        Err(WriteTreeError::PrefixError) => {
            die!("{}: prefix {} not found", me, b(tree_prefix.as_deref().unwrap_or(b"(null)")))
        }
    }
    0
}
