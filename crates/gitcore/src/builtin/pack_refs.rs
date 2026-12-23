//! `git pack-refs`. Ported from builtin/pack-refs.c.

use crate::pack_refs::pack_refs_core;
use crate::repository::{Repository, the_repository};

pub fn cmd_pack_refs(args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: Option<&'static Repository>) -> i32 {
    let usage = &[concat!("git pack-refs ", crate::pack_refs_opts!())];
    pack_refs_core(args, prefix, repo.unwrap_or_else(the_repository), usage)
}
