//! `git stripspace`. Ported from builtin/stripspace.c.

use crate::config::repo_config;
use crate::environment::{comment_line_str, git_default_config};
use crate::parse_options::*;
use crate::repository::{Repository, the_repository};
use crate::setup::setup_git_directory_gently;
use crate::strbuf;
use crate::write_or_die::write_or_die;
use std::cell::Cell;

const USAGE: &[&str] = &["git stripspace [-s | --strip-comments]", "git stripspace [-c | --comment-lines]"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Default,
    StripComments,
    CommentLines,
}

pub fn cmd_stripspace(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let mode = Cell::new(Mode::Default);
    let options = [
        opt_cmdmode(
            b's',
            "strip-comments",
            &mode,
            "skip and remove all lines starting with comment character",
            Mode::StripComments,
        ),
        opt_cmdmode(
            b'c',
            "comment-lines",
            &mode,
            "prepend comment character and space to each line",
            Mode::CommentLines,
        ),
    ];
    if parse_options(&mut args, prefix, &options, USAGE, 0) != 0 {
        usage_with_options(USAGE, &options);
    }

    let mode = mode.get();
    if mode != Mode::Default {
        setup_git_directory_gently(the_repository(), Some(&mut 0));
        repo_config(Some(the_repository()), &mut |var, value, kvi| git_default_config(var, value, kvi));
    }

    let mut buf = Vec::new();
    if strbuf::read(&mut buf, 0, 1024) < 0 {
        die_errno!("could not read the input");
    }

    match mode {
        Mode::Default => strbuf::stripspace(&mut buf, None),
        Mode::StripComments => strbuf::stripspace(&mut buf, Some(&comment_line_str())),
        Mode::CommentLines => {
            let msg = std::mem::take(&mut buf);
            strbuf::add_commented_lines(&mut buf, &msg, &comment_line_str());
        }
    }
    write_or_die(1, &buf);
    0
}
