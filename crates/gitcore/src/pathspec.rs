//! Pathspecs. Only the types and inline functions of pathspec.h so far; parsing
//! and matching against the index are pending.

/// Pathspec magic
pub const PATHSPEC_FROMTOP: u32 = 1 << 0;
pub const PATHSPEC_MAXDEPTH: u32 = 1 << 1;
pub const PATHSPEC_LITERAL: u32 = 1 << 2;
pub const PATHSPEC_GLOB: u32 = 1 << 3;
pub const PATHSPEC_ICASE: u32 = 1 << 4;
pub const PATHSPEC_EXCLUDE: u32 = 1 << 5;
pub const PATHSPEC_ATTR: u32 = 1 << 6;
pub const PATHSPEC_ALL_MAGIC: u32 = (1 << 7) - 1;

/// In [`PathspecItem::flags`]: the pattern is `*` followed by a literal string.
pub const PATHSPEC_ONESTAR: u32 = 1;

/// `struct pathspec`
#[derive(Clone, Debug, Default)]
pub struct Pathspec {
    pub has_wildcard: bool,
    pub recursive: bool,
    pub recurse_submodules: bool,
    /// The union of the magic of all items.
    pub magic: u32,
    /// -1 for no limit.
    pub max_depth: i32,
    pub items: Vec<PathspecItem>,
}

/// `struct pathspec_item`
#[derive(Clone, Debug, Default)]
pub struct PathspecItem {
    pub match_: Vec<u8>,
    pub original: Vec<u8>,
    pub magic: u32,
    pub prefix: usize,
    pub nowildcard_len: usize,
    pub flags: u32,
    pub attr_match: Vec<AttrMatch>,
}

/// `struct attr_match`: `attr` is the corresponding item of `attr_check`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttrMatch {
    pub attr: Vec<u8>,
    pub mode: AttrMatchMode,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttrMatchMode {
    Set,
    Unset,
    Value(Vec<u8>),
    Unspecified,
}

impl Pathspec {
    /// `GUARD_PATHSPEC()`
    pub fn guard(&self, mask: u32) {
        if self.magic & !mask != 0 {
            BUG!("unsupported magic {:x}", self.magic & !mask);
        }
    }
}

impl PathspecItem {
    /// `!ps_strcmp()`
    pub fn eq(&self, s1: &[u8], s2: &[u8]) -> bool {
        if self.magic & PATHSPEC_ICASE != 0 { s1.eq_ignore_ascii_case(s2) } else { s1 == s2 }
    }

    /// `!ps_strncmp()`
    pub fn eq_n(&self, s1: &[u8], s2: &[u8], n: usize) -> bool {
        self.eq(&s1[..n.min(s1.len())], &s2[..n.min(s2.len())])
    }
}
