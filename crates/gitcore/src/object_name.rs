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
