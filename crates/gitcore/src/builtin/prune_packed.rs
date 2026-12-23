//! `git prune-packed`. Ported from builtin/prune-packed.c.

use crate::pager::isatty;
use crate::parse_options::*;
use crate::prune_packed::{PRUNE_PACKED_DRY_RUN, PRUNE_PACKED_VERBOSE, prune_packed_objects};
use crate::repository::{Repository, the_repository};
use std::cell::Cell;

const USAGE: &[&str] = &["git prune-packed [-n | --dry-run] [-q | --quiet]"];

pub fn cmd_prune_packed(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let opts = Cell::new(if isatty(2) { PRUNE_PACKED_VERBOSE } else { 0 });
    let options = [
        opt_bit(b'n', "dry-run", &opts, "dry run", PRUNE_PACKED_DRY_RUN),
        opt_negbit(b'q', "quiet", &opts, "be quiet", PRUNE_PACKED_VERBOSE),
    ];
    if parse_options(&mut args, prefix, &options, USAGE, 0) > 0 {
        usage_msg_opt(format_args!("too many arguments"), USAGE, &options);
    }
    prune_packed_objects(the_repository(), opts.get());
    0
}
