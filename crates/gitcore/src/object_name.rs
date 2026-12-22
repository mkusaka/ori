//! Names of objects. Ported from object-name.c; only configuration so far.

use crate::config::config_error_nonbool;
use crate::hash::ObjectId;
use crate::repository::Repository;
use crate::usage::b;
use std::cell::Cell;

/// `core.disambiguate`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum DisambiguateHint {
    #[default]
    None,
    Commit,
    Committish,
    Tree,
    Treeish,
    Blob,
}

thread_local! {
    static DEFAULT_DISAMBIGUATE_HINT: Cell<DisambiguateHint> = const { Cell::new(DisambiguateHint::None) };
}

pub fn default_disambiguate_hint() -> DisambiguateHint {
    DEFAULT_DISAMBIGUATE_HINT.get()
}

pub fn set_disambiguate_hint_config(var: &[u8], value: Option<&[u8]>) -> i32 {
    let Some(value) = value else { return config_error_nonbool(var) };
    DEFAULT_DISAMBIGUATE_HINT.set(match value.to_ascii_lowercase().as_slice() {
        b"none" => DisambiguateHint::None,
        b"commit" => DisambiguateHint::Commit,
        b"committish" => DisambiguateHint::Committish,
        b"tree" => DisambiguateHint::Tree,
        b"treeish" => DisambiguateHint::Treeish,
        b"blob" => DisambiguateHint::Blob,
        _ => return error!("unknown hint type for '{}': {}", b(var), b(value)),
    });
    0
}

pub fn repo_get_oid(_repo: &'static Repository, name: &[u8]) -> Option<ObjectId> {
    die!("not ported: resolving the object name '{}'", b(name))
}

pub fn maybe_die_on_misspelt_object_name(_repo: &'static Repository, name: &[u8], _prefix: Option<&[u8]>) {
    die!("not ported: diagnosing the object name '{}'", b(name))
}

/// Bits of [`InterpretBranchNameOptions::allowed`].
pub const INTERPRET_BRANCH_LOCAL: u32 = 1 << 0;
pub const INTERPRET_BRANCH_REMOTE: u32 = 1 << 1;
pub const INTERPRET_BRANCH_HEAD: u32 = 1 << 2;

#[derive(Clone, Copy, Default)]
pub struct InterpretBranchNameOptions {
    /// Allowable expansions; 0 for any, even outside of these namespaces.
    pub allowed: u32,
    /// Fail instead of dying if there is no upstream or push branch.
    pub nonfatal_dangling_mark: bool,
}

/// Expands `@{-N}`, `@` and `<branch>@{upstream}` or `@{push}` into `buf`.
/// Returns the number of bytes of `name` consumed, 0 if there were not enough
/// switches, or -1 if there is nothing to expand. All of these need an `@`.
pub fn repo_interpret_branch_name(
    _r: &'static Repository,
    name: &[u8],
    _buf: &mut Vec<u8>,
    _options: &InterpretBranchNameOptions,
) -> isize {
    if name.contains(&b'@') {
        die!("not ported: expanding the branch name '{}'", b(name));
    }
    -1
}
