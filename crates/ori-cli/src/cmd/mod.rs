pub mod add;
pub mod branch;
pub mod check_attr;
pub mod check_ignore;
pub mod checkout_index;
pub mod clean;
pub mod config;
pub mod ls_files;
pub mod mv;
pub mod options;
pub mod plumbing;
pub mod read_tree;
pub mod rev_parse;
pub mod rm;
pub mod symbolic_ref;
pub mod update_index;
pub mod worktree;
pub mod write_tree;

use ori_core::{Error, Result};
use std::ffi::OsString;

pub fn dispatch(command: &str, args: &[OsString]) -> Result<()> {
    match command {
        "add" => add::run(args),
        "branch" => branch::run(args),
        "cat-file" => plumbing::cat_file(args),
        "check-attr" => check_attr::run(args),
        "check-ignore" => check_ignore::run(args),
        "checkout-index" => checkout_index::run(args),
        "clean" => clean::run(args),
        "config" => config::run(args),
        "hash-object" => plumbing::hash_object(args),
        "init" => plumbing::init(args),
        "ls-files" => ls_files::run(args),
        "mv" => mv::run(args),
        "read-tree" => read_tree::run(args),
        "rev-parse" => rev_parse::run(args),
        "rm" => rm::run(args),
        "show-ref" => plumbing::show_ref(args),
        "symbolic-ref" => symbolic_ref::run(args),
        "update-index" => update_index::run(args),
        "write-tree" => write_tree::run(args),
        _ => Err(Error::Exit(
            1,
            format!("git: '{command}' is not a git command. See 'git --help'."),
        )),
    }
}
