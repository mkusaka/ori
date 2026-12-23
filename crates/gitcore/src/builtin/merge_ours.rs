//! `git merge-ours`: pretends to have resolved the heads, but declares our
//! tree to trump everybody else. Ported from builtin/merge-ours.c.
//!
//! Copyright (c) 2007 Thomas Harning Jr
//! Original: Original Copyright (c) 2005 Junio C Hamano

use crate::config::repo_config;
use crate::diff_lib::index_differs_from;
use crate::environment::git_default_config;
use crate::repository::{Repository, the_repository};
use crate::usage::show_usage_if_asked;

const BUILTIN_MERGE_OURS_USAGE: &str = "git merge-ours <base>... -- HEAD <remote>...";

pub fn cmd_merge_ours(args: Vec<Vec<u8>>, _prefix: Option<&'static [u8]>, repo: Option<&'static Repository>) -> i32 {
    show_usage_if_asked(&args, BUILTIN_MERGE_OURS_USAGE);
    let repo = repo.unwrap_or_else(the_repository);
    repo_config(Some(repo), &mut git_default_config);
    repo.settings_mut().command_requires_full_index = false;

    // The contents of the current index becomes the tree we
    // commit.  The index must match HEAD, or this merge cannot go
    // through.
    repo.read_index();
    if index_differs_from(repo, b"HEAD", None, false) { 2 } else { 0 }
}
