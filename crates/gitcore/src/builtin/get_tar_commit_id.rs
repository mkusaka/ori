//! `git get-tar-commit-id`. Ported from builtin/get-tar-commit-id.c.
//!
//! Copyright (c) 2005, 2006 Rene Scharfe

use crate::hash::HashAlgo;
use crate::repository::Repository;
use crate::usage::{set_errno, show_usage_if_asked};
use crate::wrapper::{read_in_full, write_in_full};

const USAGE: &str = "git get-tar-commit-id";

const RECORDSIZE: usize = 512;
/// ustar header + extended global header content
const HEADERSIZE: usize = 2 * RECORDSIZE;
/// The offset of `typeflag` in `struct ustar_header`.
const TYPEFLAG: usize = 156;
const TYPEFLAG_GLOBAL_HEADER: u8 = b'g';

/// The "<id>\n" of a header record "<length> comment=<id>\n".
fn comment(content: &[u8]) -> Option<&[u8]> {
    let (len, end) = crate::cstdlib::strtol(content);
    if end == 0 {
        return None;
    }
    let len = usize::try_from(len).ok()?;
    let comment = content[end..].strip_prefix(b" comment=")?;
    let len = len.checked_sub(content.len() - comment.len())?;
    if len % 2 == 0 || HashAlgo::by_length((len - 1) / 2).is_none() {
        return None;
    }
    comment.get(..len)
}

pub fn cmd_get_tar_commit_id(
    args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    if prefix.is_some_and(|p| !p.is_empty()) {
        BUG!("unexpected prefix in builtin");
    }
    show_usage_if_asked(&args, USAGE);
    if args.len() != 1 {
        usagef!("{}", USAGE);
    }

    let mut buffer = [0; HEADERSIZE];
    set_errno(0);
    let n = read_in_full(0, &mut buffer);
    if n < 0 {
        die_errno!("git get-tar-commit-id: read error");
    }
    if n as usize != HEADERSIZE {
        die_errno!("git get-tar-commit-id: EOF before reading tar header");
    }
    if buffer[TYPEFLAG] != TYPEFLAG_GLOBAL_HEADER {
        return 1;
    }
    let Some(comment) = comment(&buffer[RECORDSIZE..]) else { return 1 };
    if !write_in_full(1, comment) {
        die_errno!("git get-tar-commit-id: write error");
    }
    0
}
