//! `git apply`. Ported from builtin/apply.c.

use crate::apply::{ApplyState, apply_parse_options};
use crate::hash::HashAlgo;
use crate::repository::{Repository, the_repository};
use crate::stdio;
use std::cell::Cell;

const APPLY_USAGE: &[&str] = &["git apply [<options>] [<patch>...]"];

pub fn cmd_apply(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: Option<&'static Repository>) -> i32 {
    let (force_apply, options) = (Cell::new(false), Cell::new(0));
    let Some(mut state) = ApplyState::new(the_repository(), prefix) else { stdio::exit(128) };

    // We could to redo the "apply.c" machinery to make this
    // arbitrary fallback unnecessary, but it is dubious that it
    // is worth the effort.
    // cf. https://lore.kernel.org/git/xmqqcypfcmn4.fsf@gitster.g/
    if the_repository().hash_algo_opt().is_none() {
        the_repository().set_hash_algo(HashAlgo::Sha1);
    }

    apply_parse_options(&mut args, &mut state, &force_apply, &options, APPLY_USAGE);

    if let Some(repo) = repo {
        repo.settings_mut().command_requires_full_index = false;
    }

    if !state.check_options(force_apply.get()) {
        stdio::exit(128);
    }
    state.apply_all_patches(&args, options.get())
}
