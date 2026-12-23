//! Stand-ins for functions of submodule.c and submodule-config.c, which nobody
//! has ported yet. Submodules are only updated along with the superproject if
//! that is asked for.

use crate::cache_entry::CacheEntry;
use crate::config::git_config_bool;
use crate::parse::git_parse_maybe_bool;
use crate::repository::Repository;
use crate::usage::b;
use std::cell::Cell;

thread_local! {
    static CONFIG_UPDATE_RECURSE_SUBMODULES: Cell<bool> = const { Cell::new(false) };
}

/// `struct submodule`
pub struct Submodule(());

pub const SUBMODULE_MOVE_HEAD_DRY_RUN: u32 = 1 << 0;
pub const SUBMODULE_MOVE_HEAD_FORCE: u32 = 1 << 1;

pub fn should_update_submodules() -> bool {
    CONFIG_UPDATE_RECURSE_SUBMODULES.get()
}

/// `git_default_submodule_config()` for `submodule.recurse`
pub fn git_default_submodule_config(var: &[u8], value: Option<&[u8]>) -> i32 {
    CONFIG_UPDATE_RECURSE_SUBMODULES.set(git_config_bool(var, value));
    0
}

/// `option_parse_recurse_submodules_worktree_updater()`
pub fn option_parse_recurse_submodules_worktree_updater(long_name: &[u8], arg: Option<&[u8]>, unset: bool) -> i32 {
    let on = !unset
        && arg.is_none_or(|arg| {
            git_parse_maybe_bool(Some(arg)).unwrap_or_else(|| die!("bad {} argument: {}", b(long_name), b(arg)))
        });
    CONFIG_UPDATE_RECURSE_SUBMODULES.set(on);
    0
}

/// The submodule of an entry if it should be updated.
pub fn submodule_from_ce(ce: &CacheEntry) -> Option<Submodule> {
    if !ce.is_gitlink() || !should_update_submodules() {
        return None;
    }
    die!("not ported: submodule_from_path()")
}

pub fn submodule_move_head(
    _path: &[u8],
    _super_prefix: Option<&[u8]>,
    _old_head: Option<&str>,
    _new_head: Option<&str>,
    _flags: u32,
) -> i32 {
    die!("not ported: submodule_move_head()")
}

pub fn is_submodule_populated_gently(_path: &[u8]) -> bool {
    die!("not ported: is_submodule_populated_gently()")
}

pub fn repo_read_gitmodules(_repo: &'static Repository) {
    die!("not ported: repo_read_gitmodules()")
}

pub fn submodule_free(_repo: &'static Repository) {
    die!("not ported: submodule_free()")
}
