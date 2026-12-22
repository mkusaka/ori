//! `git diff`. Ported from builtin/diff.c.
//!
//! Copyright (c) 2006 Junio C Hamano

use crate::config::repo_config;
use crate::diff::*;
use crate::diff_no_index::diff_no_index;
use crate::hash::HashAlgo;
use crate::precompose_utf8::precompose_argv_prefix;
use crate::repository::{Repository, the_repository};
use crate::setup::{path_inside_repo, setup_git_directory_gently};
use crate::wrapper::chdir;

/// Why there is no repository to compare with
#[derive(Clone, Copy, PartialEq, Eq)]
enum NoIndex {
    Explicit,
    Implicit,
}

pub fn cmd_diff(mut args: Vec<Vec<u8>>, _prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let r = the_repository();

    // Were we asked to do --no-index explicitly?
    let mut no_index = None;
    let mut i = 1;
    while let Some(arg) = args.get(i) {
        if arg == b"--" {
            i += 1;
            break;
        }
        if arg == b"--no-index" {
            no_index = Some(NoIndex::Explicit);
        }
        if arg.first() != Some(&b'-') {
            break;
        }
        i += 1;
    }

    let mut nongit = 0;
    let mut prefix = setup_git_directory_gently(r, Some(&mut nongit));
    let nongit = nongit != 0;
    if !nongit {
        r.settings_mut().command_requires_full_index = false;
    }

    // Treat git diff with at least one path outside of the
    // repo the same as if the command would have been executed
    // outside of a git repository. In this case it behaves
    // the same way as "git diff --no-index <a> <b>", which acts
    // as a colourful "diff" replacement.
    let is_outside = |path: &Vec<u8>| !path_inside_repo(r, prefix, path);
    if no_index.is_none() && (nongit || args.len() == i + 2 && args[i..].iter().any(is_outside)) {
        no_index = Some(NoIndex::Implicit);
    }

    // When operating outside of a Git repository we need to have a hash
    // algorithm at hand so that we can generate the blob hashes. We
    // default to SHA1 here, but may eventually want to change this to be
    // configurable via a command line option.
    if nongit {
        r.set_hash_algo(HashAlgo::Sha1);
    }

    init_diff_ui_defaults();
    repo_config(Some(r), &mut git_diff_ui_config);

    // If we are ignoring the fact that our current directory may
    // be part of a working tree controlled by a Git repository to
    // pretend to be a "better GNU diff", we should undo the
    // effect of the setup code that did a chdir() to the top of
    // the working tree. Where we came from is recorded in the
    // prefix.
    if let (Some(_), Some(dir)) = (no_index, prefix) {
        if chdir(dir) != 0 {
            die!("cannot come back to cwd");
        }
        prefix = None;
    }

    prefix = precompose_argv_prefix(&mut args, prefix);

    // Set up defaults that will apply to both no-index and regular diffs.
    let mut diffopt = DiffOptions::new(r);
    init_diffstat_widths(&mut diffopt);
    diffopt.flags.allow_external = true;
    diffopt.flags.allow_textconv = true;

    // If this is a no-index diff, just run it and exit there.
    if let Some(reason) = no_index {
        return diff_no_index(diffopt, prefix, r.hash_algo(), reason == NoIndex::Implicit, args);
    }
    die!("not ported: comparing revisions, the index or the work tree");
}
