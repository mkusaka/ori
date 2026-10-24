pub mod branch;
pub mod config;
pub mod options;
pub mod plumbing;
pub mod rev_parse;
pub mod symbolic_ref;

use ori_core::{Error, Result};
use std::ffi::OsString;

pub fn dispatch(command: &str, args: &[OsString]) -> Result<()> {
    match command {
        "init" => plumbing::init(args),
        "hash-object" => plumbing::hash_object(args),
        "cat-file" => plumbing::cat_file(args),
        "show-ref" => plumbing::show_ref(args),
        "symbolic-ref" => symbolic_ref::run(args),
        "branch" => branch::run(args),
        "rev-parse" => rev_parse::run(args),
        "config" => config::run(args),
        _ => Err(Error::Exit(
            1,
            format!("git: '{command}' is not a git command. See 'git --help'."),
        )),
    }
}
