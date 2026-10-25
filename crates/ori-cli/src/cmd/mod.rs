pub mod branch;
pub mod config;
pub mod history_commands;
pub mod object_commands;
pub mod options;
pub mod plumbing;
pub mod ref_commands;
pub mod rev_parse;
pub mod revision_names;
pub mod symbolic_ref;
pub mod tree_commands;

use ori_core::{Error, Result};
use std::ffi::OsString;

pub fn dispatch(command: &str, args: &[OsString]) -> Result<()> {
    match command {
        "branch" => branch::run(args),
        "cat-file" => plumbing::cat_file(args),
        "commit-tree" => tree_commands::commit_tree(args),
        "config" => config::run(args),
        "describe" => revision_names::describe(args),
        "hash-object" => plumbing::hash_object(args),
        "init" => plumbing::init(args),
        "log" => history_commands::log(args, false),
        "merge-base" => history_commands::merge_base(args),
        "ls-tree" => tree_commands::ls_tree(args),
        "mktag" => tree_commands::mktag(args),
        "mktree" => tree_commands::mktree(args),
        "name-rev" => revision_names::name_rev(args),
        "rev-list" => history_commands::rev_list(args),
        "rev-parse" => rev_parse::run(args),
        "show" => history_commands::log(args, true),
        "show-ref" => plumbing::show_ref(args),
        "symbolic-ref" => symbolic_ref::run(args),
        "update-ref" => ref_commands::update_ref(args),
        _ => Err(Error::Exit(
            1,
            format!("git: '{command}' is not a git command. See 'git --help'."),
        )),
    }
}
