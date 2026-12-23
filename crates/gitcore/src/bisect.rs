//! Finding the commit that introduced a change. Ported from bisect.c.

use crate::path::repo_git_path;
use crate::repository::the_repository;
use crate::strbuf::getwholeline;
use crate::usage::{b, errno};
use crate::wrapper::fopen_read;

/// `read_bisect_terms()`: the terms for bad and good commits.
pub fn read_bisect_terms() -> (Vec<u8>, Vec<u8>) {
    let filename = repo_git_path(the_repository(), "BISECT_TERMS");
    let Some(mut fp) = fopen_read(&filename) else {
        if errno() == libc::ENOENT {
            return (b"bad".to_vec(), b"good".to_vec());
        }
        die_errno!("could not read file '{}'", b(&filename));
    };
    let mut line = |which: &str| {
        let mut term = Vec::new();
        if !getwholeline(&mut term, &mut fp, b'\n') {
            die!("could not read {} term from file '{}'", which, b(&filename));
        }
        term.pop_if(|c| *c == b'\n');
        term
    };
    (line("bad"), line("good"))
}
