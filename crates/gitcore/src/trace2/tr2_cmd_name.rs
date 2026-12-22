//! The names of the nested Git commands. Ported from trace2/tr2_cmd_name.c.

use crate::wrapper::{getenv, setenv};

const ENVVAR_PARENT_NAME: &str = "GIT_TRACE2_PARENT_NAME";

/// Appends `name` to the hierarchy of the parent process and exports the
/// result to our own children.
pub fn append_hierarchy(name: &[u8]) -> Vec<u8> {
    let mut hierarchy = getenv(ENVVAR_PARENT_NAME).unwrap_or_default();
    if !hierarchy.is_empty() {
        hierarchy.push(b'/');
    }
    hierarchy.extend_from_slice(name);
    setenv(ENVVAR_PARENT_NAME, &hierarchy);
    hierarchy
}
