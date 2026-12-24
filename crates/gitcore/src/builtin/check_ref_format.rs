//! `git check-ref-format`. Ported from builtin/check-ref-format.c.
//!
//! GIT - The information manager from hell

use crate::refs::{REFNAME_ALLOW_ONELEVEL, REFNAME_REFSPEC_PATTERN, check_branch_ref, check_refname_format};
use crate::repository::{Repository, the_repository};
use crate::setup::setup_git_directory_gently;
use crate::stdio::puts;
use crate::usage::{b, show_usage_if_asked};

const USAGE: &str = "git check-ref-format [--normalize] [<options>] <refname>
   or: git check-ref-format --branch <branchname-shorthand>";

/// Returns a copy of `refname` but with leading slashes removed and runs
/// of adjacent slashes replaced with single slashes.
///
/// This function is similar to `normalize_path_copy()`, but stripped down
/// to meet check_ref_format's simpler needs.
fn collapse_slashes(refname: &[u8]) -> Vec<u8> {
    let mut ret = Vec::with_capacity(refname.len());
    let mut prev = b'/';
    for &ch in refname {
        if prev == b'/' && ch == prev {
            continue;
        }
        ret.push(ch);
        prev = ch;
    }
    ret
}

fn check_ref_format_branch(arg: &[u8]) -> i32 {
    let r = the_repository();
    setup_git_directory_gently(r, Some(&mut 0));
    let mut sb = Vec::new();
    let is_valid = check_branch_ref(r, &mut sb, arg);
    let Some(name) = sb.strip_prefix(b"refs/heads/").filter(|_| is_valid) else {
        die!(raw "'{}' is not a valid branch name", b(arg));
    };
    printf!("{}\n", b(name));
    0
}

pub fn cmd_check_ref_format(
    args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    if prefix.is_some_and(|p| !p.is_empty()) {
        BUG!("unexpected prefix in builtin");
    }
    show_usage_if_asked(&args, USAGE);

    if args.len() == 3 && args[1] == b"--branch" {
        return check_ref_format_branch(&args[2]);
    }

    let mut normalize = false;
    let mut flags = 0;
    let options = args[1..].iter().take_while(|a| a.first() == Some(&b'-')).count();
    for arg in &args[1..=options] {
        match &arg[..] {
            b"--normalize" | b"--print" => normalize = true,
            b"--allow-onelevel" => flags |= REFNAME_ALLOW_ONELEVEL,
            b"--no-allow-onelevel" => flags &= !REFNAME_ALLOW_ONELEVEL,
            b"--refspec-pattern" => flags |= REFNAME_REFSPEC_PATTERN,
            _ => usagef!("{}", USAGE),
        }
    }
    let [refname] = &args[options + 1..] else { usagef!("{}", USAGE) };

    let refname = if normalize { collapse_slashes(refname) } else { refname.clone() };
    if !check_refname_format(&refname, flags) {
        return 1;
    }
    if normalize {
        puts(&refname);
    }
    0
}
