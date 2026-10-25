pub mod branch;
pub mod check_ref_format;
pub mod config;
pub mod for_each_ref;
pub mod options;
pub mod pack_refs;
pub mod plumbing;
pub mod reflog;
pub mod refs;
pub mod rev_parse;
pub mod symbolic_ref;
pub mod tag;
pub mod update_ref;

use ori_core::{Error, Result};
use std::ffi::OsString;

pub fn dispatch(command: &str, args: &[OsString]) -> Result<()> {
    match command {
        "branch" => branch::run(args),
        "cat-file" => plumbing::cat_file(args),
        "check-ref-format" => check_ref_format::run(args),
        "config" => config::run(args),
        "for-each-ref" => for_each_ref::run(args),
        "hash-object" => plumbing::hash_object(args),
        "init" => plumbing::init(args),
        "pack-refs" => pack_refs::run(args),
        "reflog" => reflog::run(args),
        "refs" => refs::run(args),
        "rev-parse" => rev_parse::run(args),
        "show-ref" => plumbing::show_ref(args),
        "symbolic-ref" => symbolic_ref::run(args),
        "tag" => tag::run(args),
        "update-ref" => update_ref::run(args),
        _ => Err(Error::Exit(
            1,
            format!("git: '{command}' is not a git command. See 'git --help'."),
        )),
    }
}
