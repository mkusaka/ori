//! `git verify-pack`. Ported from builtin/verify-pack.c.

use crate::config::repo_config;
use crate::environment::git_default_config;
use crate::parse_options::*;
use crate::repository::{Repository, the_repository};
use crate::run_command::{ChildProcess, run_command};
use crate::usage::b;
use std::cell::{Cell, RefCell};

const VERIFY_PACK_VERBOSE: u32 = 1;
const VERIFY_PACK_STAT_ONLY: u32 = 2;

const USAGE: &[&str] = &["git verify-pack [-v | --verbose] [-s | --stat-only] [--] <pack>.idx..."];

fn verify_one_pack(path: &[u8], flags: u32, hash_algo: Option<&[u8]>) -> bool {
    let verbose = flags & VERIFY_PACK_VERBOSE != 0;
    let stat_only = flags & VERIFY_PACK_STAT_ONLY != 0;

    let mut index_pack = ChildProcess { git_cmd: true, ..ChildProcess::default() };
    index_pack.arg("index-pack").arg(match (stat_only, verbose) {
        (true, _) => "--verify-stat-only",
        (_, true) => "--verify-stat",
        _ => "--verify",
    });
    if let Some(hash_algo) = hash_algo {
        index_pack.arg(xstrfmt!("--object-format={}", b(hash_algo)));
    }

    // In addition to "foo.pack" we accept "foo.idx" and "foo";
    // normalize these forms to "foo.pack" for "index-pack --verify".
    let base = path.strip_suffix(b".idx");
    let arg = if base.is_none() && path.ends_with(b".pack") {
        path.to_vec()
    } else {
        [base.unwrap_or(path), b".pack"].concat()
    };
    index_pack.arg(&arg);

    let ok = run_command(&mut index_pack) == 0;
    if !ok && (verbose || stat_only) {
        printf!("{}: bad\n", b(&arg));
    } else if verbose && !stat_only {
        printf!("{}: ok\n", b(&arg));
    }
    ok
}

pub fn cmd_verify_pack(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let flags = Cell::new(0u32);
    let object_format: RefCell<OptString> = RefCell::default();
    let options = [
        opt_bit(b'v', "verbose", &flags, "verbose", VERIFY_PACK_VERBOSE),
        opt_bit(b's', "stat-only", &flags, "show statistics only", VERIFY_PACK_STAT_ONLY),
        opt_string(0, "object-format", &object_format, "hash", "specify the hash algorithm to use"),
    ];

    repo_config(Some(the_repository()), &mut git_default_config);
    if parse_options(&mut args, prefix, &options, USAGE, 0) < 1 {
        usage_with_options(USAGE, &options);
    }
    let object_format = object_format.borrow();
    args.iter().fold(0, |err, path| err | i32::from(!verify_one_pack(path, flags.get(), object_format.as_deref())))
}
