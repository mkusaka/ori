//! `git verify-commit`. Ported from builtin/verify-commit.c.
//
// Copyright (c) 2014 Michael J Gruber <git@drmicha.warpmail.net>

use crate::commit::check_commit_signature;
use crate::config::repo_config;
use crate::environment::git_default_config;
use crate::gpg_interface::{GPG_VERIFY_RAW, GPG_VERIFY_VERBOSE, SignatureCheck};
use crate::object_name::repo_get_oid;
use crate::parse_options::*;
use crate::parse_options_cb::opt_verbose;
use crate::repository::{Repository, the_repository};
use crate::usage::b;
use std::cell::Cell;

const USAGE: &[&str] = &["git verify-commit [-v | --verbose] [--raw] <commit>..."];

fn verify_commit(r: &'static Repository, name: &[u8], flags: u32) -> bool {
    let Some(oid) = repo_get_oid(r, name) else {
        error!("commit '{}' not found.", b(name));
        return false;
    };
    let Some(obj) = r.parse_object(&oid) else {
        error!("{}: unable to read file.", b(name));
        return false;
    };
    let Some(commit) = obj.as_commit() else {
        error!("{}: cannot verify a non-commit object of type {}.", b(name), obj.type_().name());
        return false;
    };
    let mut signature_check = SignatureCheck::default();
    let good = check_commit_signature(commit, &mut signature_check);
    signature_check.print(flags);
    good
}

pub fn cmd_verify_commit(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let r = the_repository();
    let verbose = Cell::new(0i32);
    let flags = Cell::new(0u32);
    let options = [
        opt_verbose(&verbose, "print commit contents"),
        opt_bit(0, "raw", &flags, "print raw gpg status output", GPG_VERIFY_RAW),
    ];
    repo_config(Some(r), &mut |var, value, kvi| git_default_config(var, value, kvi));
    if parse_options(&mut args, prefix, &options, USAGE, PARSE_OPT_KEEP_ARGV0) <= 1 {
        usage_with_options(USAGE, &options);
    }
    let mut flags = flags.get();
    if verbose.get() != 0 {
        flags |= GPG_VERIFY_VERBOSE;
    }

    // sometimes the program was terminated because this signal
    // was received in the process of writing the gpg input:
    // SAFETY: ignoring a signal installs no handler.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
    let mut had_error = 0;
    for name in &args[1..] {
        if !verify_commit(r, name, flags) {
            had_error = 1;
        }
    }
    had_error
}
