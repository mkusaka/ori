//! Values of `pull.rebase`, `branch.<name>.rebase` etc. Ported from rebase.c.

use crate::parse::git_parse_maybe_bool;
use crate::usage::b;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default)]
pub enum RebaseType {
    Invalid = -1,
    #[default]
    False,
    True,
    Merges,
    Interactive,
}

/// Unrecognised values yield [`RebaseType::Invalid`], which traditionally is
/// treated the same way as `False`: whoever cares if (any) rebase is requested
/// should compare with `>= RebaseType::True`.
pub fn rebase_parse_value(value: Option<&[u8]>) -> RebaseType {
    match git_parse_maybe_bool(value) {
        Some(false) => return RebaseType::False,
        Some(true) => return RebaseType::True,
        None => {}
    }
    let value = value.unwrap_or_default();
    match value {
        b"merges" | b"m" => return RebaseType::Merges,
        b"interactive" | b"i" => return RebaseType::Interactive,
        b"preserve" | b"p" => {
            error!("{}: 'preserve' superseded by 'merges'", b(value));
        }
        _ => {}
    }
    RebaseType::Invalid
}
