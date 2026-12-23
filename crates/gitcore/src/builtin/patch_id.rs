//! `git patch-id`. Ported from builtin/patch-id.c.

use crate::config::{git_config_bool, repo_config};
use crate::cstdlib::{atoi, c_str};
use crate::ctype::isspace;
use crate::diff::flush_one_hunk;
use crate::environment::git_default_config;
use crate::hash::{HashAlgo, HashCtx, MAX_HEXSZ, ObjectId};
use crate::hex::get_oid_hex;
use crate::parse_options::*;
use crate::repository::{Repository, the_repository};
use crate::stdio::stdin;
use crate::strbuf;
use std::cell::Cell;

fn digits(s: &[u8]) -> usize {
    s.iter().take_while(|c| c.is_ascii_digit()).count()
}

/// Reads a count after `@@ -` or `+` and returns it with the rest; `None` if
/// there are no digits.
fn scan_range(q: &[u8], count: &mut i32) -> Option<usize> {
    let mut at = 0;
    let mut n = digits(q);
    if q.get(n) == Some(&b',') {
        at = n + 1;
        *count = atoi(&q[at..]);
        n = digits(&q[at..]);
    } else {
        *count = 1;
    }
    (n != 0).then_some(at + n)
}

fn scan_hunk_header(p: &[u8], before: &mut i32, after: &mut i32) {
    let q = &p[4..];
    let Some(end) = scan_range(q, before) else { return };
    if let Some(r) = q[end..].strip_prefix(b" +") {
        scan_range(r, after);
    }
}

fn find(line: &[u8], from: usize, what: &[u8]) -> Option<usize> {
    line[from..].windows(what.len()).position(|w| w == what).map(|at| from + at)
}

/// Returns how much was hashed, the name found after this patch and the ID.
fn get_one_patchid(line_buf: &mut Vec<u8>, stable: bool, verbatim: bool) -> (usize, ObjectId, ObjectId) {
    let algo = the_repository().hash_algo();
    let mut next_oid = algo.null_oid();
    let mut result = algo.null_oid();
    let mut patchlen = 0;
    let (mut before, mut after) = (-1, -1);
    let mut diff_is_binary = false;
    let (mut pre_oid_str, mut post_oid_str) = (Vec::new(), Vec::new());
    let mut ctx = HashCtx::new(algo);

    while strbuf::getwholeline(line_buf, &mut stdin(), b'\n') {
        let line = c_str(line_buf);
        let first = line.first().copied().unwrap_or(0);

        // Possibly skip over the prefix added by "log" or "format-patch"
        let skipped = line.strip_prefix(b"commit ").or_else(|| line.strip_prefix(b"From "));
        if skipped.is_none() && line.starts_with(b"\\ ") && line.len() > 12 {
            if verbatim {
                ctx.update(line);
            }
            continue;
        }

        if let Some(oid) = get_oid_hex(skipped.unwrap_or(line), algo) {
            next_oid = oid;
            break;
        }

        // Ignore commit comments
        if patchlen == 0 && !line.starts_with(b"diff ") {
            continue;
        }

        // Parsing diff header?
        if before == -1 {
            if line.starts_with(b"GIT binary patch") || line.starts_with(b"Binary files") {
                diff_is_binary = true;
                before = 0;
                ctx.update(&pre_oid_str);
                ctx.update(&post_oid_str);
                if stable {
                    flush_one_hunk(&mut result, &mut ctx);
                }
                continue;
            } else if line.starts_with(b"index ") {
                if let Some(oid1_end) = find(line, 0, b"..") {
                    let oid2 = oid1_end + 2;
                    let oid2_end = find(line, oid1_end, b" ").unwrap_or(line.len() - 1).max(oid2);
                    let copy = |s: &[u8]| s[..s.len().min(MAX_HEXSZ)].to_vec();
                    pre_oid_str = copy(&line[6..oid1_end]);
                    post_oid_str = copy(&line[oid2..oid2_end]);
                }
                continue;
            } else if line.starts_with(b"--- ") {
                before = 1;
                after = 1;
            } else if !first.is_ascii_alphabetic() {
                break;
            }
        }

        if diff_is_binary {
            if line.starts_with(b"diff ") {
                diff_is_binary = false;
                before = -1;
            }
            continue;
        }

        // Looking for a valid hunk header?
        if before == 0 && after == 0 {
            if line.starts_with(b"@@ -") {
                // Parse next hunk, but ignore line numbers.
                scan_hunk_header(line, &mut before, &mut after);
                continue;
            }

            // Split at the end of the patch.
            if !line.starts_with(b"diff ") {
                break;
            }

            // Else we're parsing another header.
            if stable {
                flush_one_hunk(&mut result, &mut ctx);
            }
            before = -1;
            after = -1;
        }

        // If we get here, we're inside a hunk.
        if matches!(first, b'-' | b' ') {
            before -= 1;
        }
        if matches!(first, b'+' | b' ') {
            after -= 1;
        }

        // Add line to hash algo (possibly removing whitespace)
        if verbatim {
            patchlen += line.len();
            ctx.update(line);
        } else {
            let line: Vec<u8> = line.iter().copied().filter(|&c| !isspace(c)).collect();
            patchlen += line.len();
            ctx.update(line);
        }
    }

    flush_one_hunk(&mut result, &mut ctx);
    (patchlen, next_oid, result)
}

fn generate_id_list(stable: bool, verbatim: bool) {
    let mut oid = the_repository().hash_algo().null_oid();
    let mut line_buf = Vec::new();
    while !stdin().eof() {
        let (patchlen, next, result) = get_one_patchid(&mut line_buf, stable, verbatim);
        if patchlen != 0 {
            printf!("{} {}\n", result, oid);
        }
        oid = next;
    }
}

const USAGE: &[&str] = &["git patch-id [--stable | --unstable | --verbatim]"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Configured,
    Unstable,
    Stable,
    Verbatim,
}

pub fn cmd_patch_id(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let r = the_repository();
    // if nothing is set, default to unstable
    let (mut stable, mut verbatim) = (false, false);
    let opts = Cell::new(Mode::Configured);
    let options = [
        opt_cmdmode(0, "unstable", &opts, "use the unstable patch ID algorithm", Mode::Unstable),
        opt_cmdmode(0, "stable", &opts, "use the stable patch ID algorithm", Mode::Stable),
        opt_cmdmode(0, "verbatim", &opts, "don't strip whitespace from the patch", Mode::Verbatim),
    ];
    repo_config(Some(r), &mut |var, value, kvi| {
        match var {
            b"patchid.stable" => stable = git_config_bool(var, value),
            b"patchid.verbatim" => verbatim = git_config_bool(var, value),
            _ => return git_default_config(var, value, kvi),
        }
        0
    });
    // verbatim implies stable
    stable |= verbatim;
    parse_options(&mut args, prefix, &options, USAGE, 0);

    // We rely on `the_hash_algo` to compute patch IDs. This is dubious as
    // it means that the hash algorithm now depends on the object hash of
    // the repository, even though git-patch-id(1) clearly defines that
    // patch IDs always use SHA1.
    //
    // NEEDSWORK: This hack should be removed in favor of converting
    // the code that computes patch IDs to always use SHA1.
    if r.hash_algo_opt().is_none() {
        r.set_hash_algo(HashAlgo::Sha1);
    }
    match opts.get() {
        Mode::Configured => generate_id_list(stable, verbatim),
        Mode::Unstable => generate_id_list(false, false),
        Mode::Stable => generate_id_list(true, false),
        Mode::Verbatim => generate_id_list(true, true),
    }
    0
}
