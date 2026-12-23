//! `git archive`. Ported from builtin/archive.c, which is
//! Copyright (c) 2006 Franck Bui-Huu
//! Copyright (c) 2006 Rene Scharfe

use crate::archive::{init_archivers, write_archive};
use crate::parse_options::*;
use crate::repository::Repository;
use crate::wrapper::{close, xopen};
use std::cell::RefCell;

fn create_output_file(output_file: &[u8]) {
    let output_fd = xopen(output_file, libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC, 0o666);
    if output_fd != 1 {
        // SAFETY: takes no pointers.
        if unsafe { libc::dup2(output_fd, 1) } < 0 {
            die_errno!("could not redirect output");
        }
        close(output_fd);
    }
}

/// Placeholder until remote.c and transport.c are ported.
fn run_remote_archiver() -> i32 {
    die!("not ported: git archive --remote");
}

const PARSE_OPT_KEEP_ALL: u32 =
    PARSE_OPT_KEEP_DASHDASH | PARSE_OPT_KEEP_ARGV0 | PARSE_OPT_KEEP_UNKNOWN_OPT | PARSE_OPT_NO_INTERNAL_HELP;

pub fn cmd_archive(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: Option<&'static Repository>) -> i32 {
    let output: RefCell<OptString> = RefCell::new(None);
    let remote: RefCell<OptString> = RefCell::new(None);
    let exec: RefCell<OptString> = RefCell::new(Some(b"git-upload-archive".to_vec()));
    let local_opts = [
        opt_filename(b'o', "output", &output, "write the archive to this file"),
        opt_string(0, "remote", &remote, "repo", "retrieve the archive from remote repository <repo>"),
        opt_string(0, "exec", &exec, "command", "path to the remote git-upload-archive command"),
    ];
    parse_options(&mut args, prefix, &local_opts, &[] as &[&str], PARSE_OPT_KEEP_ALL);

    init_archivers();

    let output = output.take();
    if let Some(output) = &output {
        create_output_file(output);
    }
    if remote.borrow().is_some() {
        return run_remote_archiver();
    }
    write_archive(args, prefix, repo, output.as_deref(), false)
}
