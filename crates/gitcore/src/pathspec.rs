//! Limiting commands to paths. See gitglossary(7) for the syntax. Ported from
//! pathspec.c; the matching itself is in [`crate::dir`].

use crate::abspath::absolute_path;
use crate::attr::{AttrCheck, AttrValue, git_attr, git_check_attr};
use crate::cache_entry::CacheEntry;
use crate::cstdlib::{StrCase, at, c_str, strtol};
use crate::ctype::{is_pathspec_magic, isalnum};
use crate::dir::{
    match_pathspec, no_wildcard, path_in_cone_mode_sparse_checkout, path_in_sparse_checkout, simple_length,
};
use crate::parse::git_env_bool;
use crate::qsort::qsort_by;
use crate::quote::unquote_c_style;
use crate::read_cache::IndexState;
use crate::repository::the_repository;
use crate::setup::prefix_path_gently;
use crate::strbuf;
use crate::string_list::{STRING_LIST_SPLIT_NONEMPTY, StringList};
use crate::symlinks::has_symlink_leading_path;
use crate::usage::b;
use crate::wildmatch::wildmatch;
use std::cell::RefCell;
use std::sync::OnceLock;

// Pathspec magic.
pub const PATHSPEC_FROMTOP: u32 = 1 << 0;
pub const PATHSPEC_MAXDEPTH: u32 = 1 << 1;
pub const PATHSPEC_LITERAL: u32 = 1 << 2;
pub const PATHSPEC_GLOB: u32 = 1 << 3;
pub const PATHSPEC_ICASE: u32 = 1 << 4;
pub const PATHSPEC_EXCLUDE: u32 = 1 << 5;
pub const PATHSPEC_ATTR: u32 = 1 << 6;
pub const PATHSPEC_ALL_MAGIC: u32 = (1 << 7) - 1;

/// Item flag: the pattern consists of one star followed by a literal.
pub const PATHSPEC_ONESTAR: u32 = 1;

// Flags of parse_pathspec().
/// No arguments mean to match the current directory.
pub const PATHSPEC_PREFER_CWD: u32 = 1 << 0;
/// No arguments mean to match everything.
pub const PATHSPEC_PREFER_FULL: u32 = 1 << 1;
/// `max_depth` will be set.
pub const PATHSPEC_MAXDEPTH_VALID: u32 = 1 << 2;
/// Die if a symlink is part of the given path's directory.
pub const PATHSPEC_SYMLINK_LEADING_PATH: u32 = 1 << 3;
pub const PATHSPEC_PREFIX_ORIGIN: u32 = 1 << 4;
pub const PATHSPEC_KEEP_ORDER: u32 = 1 << 5;
/// For the callers that just need pure paths from somewhere else, not from the
/// command line. Global --*-pathspecs options are ignored, and no magic is
/// parsed.
pub const PATHSPEC_LITERAL_PATH: u32 = 1 << 6;
/// For git diff --no-index: operate without a repository or index.
pub const PATHSPEC_NO_REPOSITORY: u32 = 1 << 7;

pub const GIT_LITERAL_PATHSPECS_ENVIRONMENT: &str = "GIT_LITERAL_PATHSPECS";
pub const GIT_GLOB_PATHSPECS_ENVIRONMENT: &str = "GIT_GLOB_PATHSPECS";
pub const GIT_NOGLOB_PATHSPECS_ENVIRONMENT: &str = "GIT_NOGLOB_PATHSPECS";
pub const GIT_ICASE_PATHSPECS_ENVIRONMENT: &str = "GIT_ICASE_PATHSPECS";

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum AttrMatch {
    Set,
    Unset,
    Value(Vec<u8>),
    Unspecified,
}

/// `struct pathspec_item`
#[derive(Default)]
pub struct PathspecItem {
    /// `match`
    pub match_: Vec<u8>,
    pub original: Vec<u8>,
    pub magic: u32,
    pub prefix: usize,
    pub nowildcard_len: usize,
    pub flags: u32,
    pub attr_match: Vec<AttrMatch>,
    /// One attribute for each of `attr_match`.
    pub attr_check: RefCell<Option<AttrCheck>>,
}

/// `struct pathspec`
#[derive(Default)]
pub struct Pathspec {
    pub items: Vec<PathspecItem>,
    pub has_wildcard: bool,
    pub recursive: bool,
    pub recurse_submodules: bool,
    pub magic: u32,
    pub max_depth: i32,
}

impl Clone for PathspecItem {
    /// `copy_pathspec()`
    fn clone(&self) -> PathspecItem {
        PathspecItem {
            match_: self.match_.clone(),
            original: self.original.clone(),
            attr_match: self.attr_match.clone(),
            attr_check: RefCell::new(self.attr_check.borrow().as_ref().map(AttrCheck::dup)),
            ..*self
        }
    }
}

impl Clone for Pathspec {
    fn clone(&self) -> Pathspec {
        Pathspec { items: self.items.clone(), ..*self }
    }
}

/// `s1` and `s2` up to `n` bytes, or their end.
fn truncated<'a>(s1: &'a [u8], s2: &'a [u8], n: usize) -> (&'a [u8], &'a [u8]) {
    (&s1[..n.min(s1.len())], &s2[..n.min(s2.len())])
}

impl PathspecItem {
    /// `!ps_strncmp()`
    pub(crate) fn eq_n(&self, s1: &[u8], s2: &[u8], n: usize) -> bool {
        let (s1, s2) = truncated(s1, s2, n);
        self.eq(s1, s2)
    }

    /// `!ps_strcmp()`
    pub(crate) fn eq(&self, s1: &[u8], s2: &[u8]) -> bool {
        if self.magic & PATHSPEC_ICASE != 0 { s1.strcaseeq(s2) } else { s1 == s2 }
    }
}

impl Pathspec {
    pub fn nr(&self) -> usize {
        self.items.len()
    }

    /// `GUARD_PATHSPEC()`: dies if there is magic that the caller does not
    /// support.
    pub fn guard(&self, mask: u32) {
        if self.magic & !mask != 0 {
            BUG!("unsupported magic {:x}", self.magic & !mask);
        }
    }
}

/// `ce_path_match()`
pub fn ce_path_match(istate: &IndexState, ce: &CacheEntry, pathspec: &Pathspec, seen: Option<&mut [u8]>) -> i32 {
    let is_dir = ce.is_sparse_dir() || ce.is_gitlink();
    match_pathspec(Some(istate), pathspec, ce.name(), 0, seen, is_dir)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PsSkipWorktreeAction {
    Heed,
    Ignore,
}

/// Sets each element of `seen`, one per pathspec item, to the nature of the
/// closest match in the index, if it is closer than what is already there.
/// Skipped altogether if nothing in `seen` is zero.
pub fn add_pathspec_matches_against_index(
    pathspec: &Pathspec,
    istate: &IndexState,
    seen: &mut [u8],
    sw_action: PsSkipWorktreeAction,
) {
    if !seen.contains(&0) {
        return;
    }
    for i in 0..istate.nr() {
        let ce = istate.ce(i);
        if sw_action == PsSkipWorktreeAction::Ignore
            && (ce.skip_worktree() || !path_in_sparse_checkout(ce.name(), istate))
        {
            continue;
        }
        ce_path_match(istate, &ce, pathspec, Some(seen));
    }
}

pub fn find_pathspecs_matching_against_index(
    pathspec: &Pathspec,
    istate: &IndexState,
    sw_action: PsSkipWorktreeAction,
) -> Vec<u8> {
    let mut seen = vec![0; pathspec.nr()];
    add_pathspec_matches_against_index(pathspec, istate, &mut seen, sw_action);
    seen
}

pub fn find_pathspecs_matching_skip_worktree(pathspec: &Pathspec, istate: &IndexState) -> Vec<u8> {
    let mut seen = vec![0; pathspec.nr()];
    for i in 0..istate.nr() {
        let ce = istate.ce(i);
        if ce.skip_worktree() || !path_in_sparse_checkout(ce.name(), istate) {
            ce_path_match(istate, &ce, pathspec, Some(&mut seen));
        }
    }
    seen
}

struct PathspecMagic {
    bit: u32,
    /// Zero if there is none.
    mnemonic: u8,
    name: &'static [u8],
}

const PATHSPEC_MAGIC: [PathspecMagic; 6] = [
    PathspecMagic { bit: PATHSPEC_FROMTOP, mnemonic: b'/', name: b"top" },
    PathspecMagic { bit: PATHSPEC_LITERAL, mnemonic: 0, name: b"literal" },
    PathspecMagic { bit: PATHSPEC_GLOB, mnemonic: 0, name: b"glob" },
    PathspecMagic { bit: PATHSPEC_ICASE, mnemonic: 0, name: b"icase" },
    PathspecMagic { bit: PATHSPEC_EXCLUDE, mnemonic: b'!', name: b"exclude" },
    PathspecMagic { bit: PATHSPEC_ATTR, mnemonic: 0, name: b"attr" },
];

fn prefix_magic(sb: &mut Vec<u8>, prefixlen: usize, magic: u32, element: &[u8]) {
    // No magic was found in element, just add prefix magic.
    if magic == 0 {
        addf!(*sb, ":(prefix:{})", prefixlen);
        return;
    }
    // Otherwise, the element is known to be correctly formatted.
    if element[1] != b'(' {
        // The shorthand form (e.g. ":!/<match>").
        sb.extend_from_slice(b":(");
        for m in PATHSPEC_MAGIC.iter().filter(|m| magic & m.bit != 0 && m.mnemonic != 0) {
            if sb.last() != Some(&b'(') {
                sb.push(b',');
            }
            sb.extend_from_slice(m.name);
        }
    } else {
        // For the longhand form, copy everything up to the final ')'.
        sb.extend(element.iter().take_while(|&&c| c != b')'));
    }
    addf!(*sb, ",prefix:{})", prefixlen);
}

fn strcspn_escaped(s: &[u8], stop: &[u8]) -> usize {
    let mut i = 0;
    while i < s.len() {
        if s[i] == b'\\' && i + 1 < s.len() {
            i += 2; // Skip the escaped character.
            continue;
        }
        if stop.contains(&s[i]) {
            break;
        }
        i += 1;
    }
    i
}

fn attr_value_unescape(value: &[u8]) -> Vec<u8> {
    let mut ret = Vec::with_capacity(value.len());
    let mut src = value.iter();
    while let Some(&(mut c)) = src.next() {
        if c == b'\\' {
            match src.next() {
                Some(&next) => c = next,
                None => die!("Escape character '\\' not allowed as last character in attr value"),
            }
        }
        if !isalnum(c) && !b",-_".contains(&c) {
            die!("cannot use '{}' for value matching", b(&[c]));
        }
        ret.push(c);
    }
    ret
}

fn parse_pathspec_attr_match(item: &mut PathspecItem, value: &[u8]) {
    if item.attr_check.get_mut().is_some() {
        die!("Only one 'attr:' specification is allowed.");
    }
    if value.is_empty() {
        die!("attr spec must not be empty");
    }
    let mut list: StringList = StringList::new();
    list.split_f(value, b" ", None, STRING_LIST_SPLIT_NONEMPTY);

    let mut check = AttrCheck::new();
    for spec in list.strings() {
        let (name, mode) = match spec[0] {
            b'!' => (&spec[1..], AttrMatch::Unspecified),
            b'-' => (&spec[1..], AttrMatch::Unset),
            _ => match spec.iter().position(|&c| c == b'=') {
                None => (spec, AttrMatch::Set),
                Some(eq) => (&spec[..eq], AttrMatch::Value(attr_value_unescape(&spec[eq + 1..]))),
            },
        };
        let Some(attr) = git_attr(name) else { die!("invalid attribute name {}", b(name)) };
        check.append(attr);
        item.attr_match.push(mode);
    }
    *item.attr_check.get_mut() = Some(check);
}

fn global(cell: &OnceLock<bool>, env: &str) -> bool {
    *cell.get_or_init(|| git_env_bool(env, false))
}

fn get_literal_global() -> bool {
    static LITERAL: OnceLock<bool> = OnceLock::new();
    global(&LITERAL, GIT_LITERAL_PATHSPECS_ENVIRONMENT)
}

fn get_global_magic(element_magic: u32) -> u32 {
    static GLOB: OnceLock<bool> = OnceLock::new();
    static NOGLOB: OnceLock<bool> = OnceLock::new();
    static ICASE: OnceLock<bool> = OnceLock::new();
    let mut global_magic = 0;

    if get_literal_global() {
        global_magic |= PATHSPEC_LITERAL;
    }
    // --glob-pathspec is overridden by :(literal)
    let glob = global(&GLOB, GIT_GLOB_PATHSPECS_ENVIRONMENT);
    if glob && element_magic & PATHSPEC_LITERAL == 0 {
        global_magic |= PATHSPEC_GLOB;
    }
    if glob && global(&NOGLOB, GIT_NOGLOB_PATHSPECS_ENVIRONMENT) {
        die!("global 'glob' and 'noglob' pathspec settings are incompatible");
    }
    if global(&ICASE, GIT_ICASE_PATHSPECS_ENVIRONMENT) {
        global_magic |= PATHSPEC_ICASE;
    }
    if global_magic & PATHSPEC_LITERAL != 0 && global_magic & !PATHSPEC_LITERAL != 0 {
        die!("global 'literal' pathspec setting is incompatible with all other global pathspec settings");
    }
    // --noglob-pathspec adds :(literal) _unless_ :(glob) is specified
    if global(&NOGLOB, GIT_NOGLOB_PATHSPECS_ENVIRONMENT) && element_magic & PATHSPEC_GLOB == 0 {
        global_magic |= PATHSPEC_LITERAL;
    }
    global_magic
}

/// Parses `:(magic,...)`; returns what follows.
fn parse_long_magic<'a>(
    magic: &mut u32,
    prefix_len: &mut Option<usize>,
    item: &mut PathspecItem,
    elem: &'a [u8],
) -> &'a [u8] {
    let mut pos = &elem[2..];
    while !pos.is_empty() && pos[0] != b')' {
        let len = strcspn_escaped(pos, b",)");
        let (word, rest) = pos.split_at(len);
        let all = pos;
        pos = rest.strip_prefix(b",").unwrap_or(rest);
        if word.is_empty() {
            continue;
        }
        if let Some(value) = all.strip_prefix(b"prefix:") {
            let (n, used) = strtol(value);
            *prefix_len = usize::try_from(n as i32).ok();
            if used + 7 != len {
                die!("invalid parameter for pathspec magic 'prefix'");
            }
        } else if all.starts_with(b"attr:") {
            parse_pathspec_attr_match(item, &word[5..]);
            *magic |= PATHSPEC_ATTR;
        } else if let Some(m) = PATHSPEC_MAGIC.iter().find(|m| m.name == word) {
            *magic |= m.bit;
        } else {
            die!("Invalid pathspec magic '{}' in '{}'", b(word), b(elem));
        }
    }
    let Some(rest) = pos.strip_prefix(b")") else {
        die!("Missing ')' at the end of pathspec magic in '{}'", b(elem));
    };
    rest
}

/// Parses `:/!^`; returns what follows.
fn parse_short_magic<'a>(magic: &mut u32, elem: &'a [u8]) -> &'a [u8] {
    let mut pos = &elem[1..];
    while let Some(&ch) = pos.first()
        && ch != b':'
    {
        if ch == b'^' {
            // Special case alias for '!'.
            *magic |= PATHSPEC_EXCLUDE;
        } else if !is_pathspec_magic(ch) {
            break;
        } else if let Some(m) = PATHSPEC_MAGIC.iter().find(|m| m.mnemonic == ch) {
            *magic |= m.bit;
        } else {
            die!("Unimplemented pathspec magic '{}' in '{}'", b(&[ch]), b(elem));
        }
        pos = &pos[1..];
    }
    pos.strip_prefix(b":").unwrap_or(pos)
}

fn init_pathspec_item(flags: u32, prefix: &[u8], elt: &[u8]) -> PathspecItem {
    let mut item = PathspecItem::default();
    let mut element_magic = 0;
    let mut pathspec_prefix = None;
    let mut copyfrom = elt;

    // PATHSPEC_LITERAL_PATH ignores magic.
    if flags & PATHSPEC_LITERAL_PATH != 0 {
        item.magic = PATHSPEC_LITERAL;
    } else {
        if elt.first() == Some(&b':') && !get_literal_global() {
            copyfrom = if at(elt, 1) == b'(' {
                parse_long_magic(&mut element_magic, &mut pathspec_prefix, &mut item, elt)
            } else {
                parse_short_magic(&mut element_magic, elt)
            };
        }
        item.magic = element_magic | get_global_magic(element_magic);
    }
    let magic = item.magic;

    if pathspec_prefix.is_some() && !prefix.is_empty() {
        BUG!("'prefix' magic is supposed to be used at worktree's root");
    }
    if magic & PATHSPEC_LITERAL != 0 && magic & PATHSPEC_GLOB != 0 {
        die!("{}: 'literal' and 'glob' are incompatible", b(elt));
    }

    // Create the string which will be used for pathspec matching.
    if let Some(prefixlen) = pathspec_prefix {
        item.match_ = copyfrom.to_vec();
        item.prefix = prefixlen;
    } else if magic & PATHSPEC_FROMTOP != 0 {
        item.match_ = copyfrom.to_vec();
    } else {
        let repo = the_repository();
        let path = prefix_path_gently(repo, Some(prefix), Some(&mut item.prefix), copyfrom);
        item.match_ = path.unwrap_or_else(|| {
            if flags & PATHSPEC_NO_REPOSITORY != 0 || !repo.has_git_dir() {
                die!("'{}' is outside the directory tree", b(copyfrom));
            }
            let hint_path = repo.work_tree().unwrap_or_else(|| repo.git_dir());
            die!("{}: '{}' is outside repository at '{}'", b(elt), b(copyfrom), b(&absolute_path(hint_path)))
        });
    }

    // Prefix the pathspec (keep all magic) and assign to original. Useful for
    // passing to another command.
    if flags & PATHSPEC_PREFIX_ORIGIN != 0 && !get_literal_global() {
        // Preserve the actual prefix length of each pattern.
        prefix_magic(&mut item.original, item.prefix, element_magic, elt);
        item.original.extend_from_slice(&item.match_);
    } else {
        item.original = elt.to_vec();
    }

    if magic & PATHSPEC_LITERAL != 0 {
        item.nowildcard_len = item.match_.len();
    } else {
        item.nowildcard_len = simple_length(&item.match_).max(item.prefix);
    }

    if magic & PATHSPEC_GLOB == 0
        && item.match_.get(item.nowildcard_len) == Some(&b'*')
        && no_wildcard(&item.match_[item.nowildcard_len + 1..])
    {
        item.flags |= PATHSPEC_ONESTAR;
    }

    // Sanity checks, pathspec matchers assume these are sane.
    if item.nowildcard_len > item.match_.len() || item.prefix > item.match_.len() {
        BUG!("error initializing pathspec_item");
    }
    item
}

/// Adds a string for messages (not for parsing) that describes `magic`.
pub fn pathspec_magic_names(magic: u32, out: &mut Vec<u8>) {
    for m in PATHSPEC_MAGIC.iter().filter(|m| magic & m.bit != 0) {
        if !out.is_empty() {
            out.extend_from_slice(b", ");
        }
        if m.mnemonic != 0 {
            addf!(*out, _("'{}' (mnemonic: '{}')"), b(m.name), m.mnemonic as char);
        } else {
            addf!(*out, "'{}'", b(m.name));
        }
    }
}

/// Converts command line arguments to a pathspec. Dies if any magic in
/// `magic_mask` is used, which the caller does not support.
pub fn parse_pathspec<S: AsRef<[u8]>>(magic_mask: u32, flags: u32, prefix: Option<&[u8]>, args: &[S]) -> Pathspec {
    let mut pathspec = Pathspec::default();
    if flags & PATHSPEC_MAXDEPTH_VALID != 0 {
        pathspec.magic |= PATHSPEC_MAXDEPTH;
    }

    // No arguments, no prefix -> no pathspec.
    if args.is_empty() && prefix.is_none() {
        return pathspec;
    }
    if flags & PATHSPEC_PREFER_CWD != 0 && flags & PATHSPEC_PREFER_FULL != 0 {
        BUG!("PATHSPEC_PREFER_CWD and PATHSPEC_PREFER_FULL are incompatible");
    }
    if flags & PATHSPEC_NO_REPOSITORY != 0 && !magic_mask & (PATHSPEC_ATTR | PATHSPEC_FROMTOP) != 0 {
        BUG!("PATHSPEC_NO_REPOSITORY is incompatible with PATHSPEC_ATTR and PATHSPEC_FROMTOP");
    }
    let prefix = prefix.unwrap_or_default();

    // No arguments with prefix -> prefix pathspec.
    if args.is_empty() {
        if flags & PATHSPEC_PREFER_FULL != 0 {
            return pathspec;
        }
        if flags & PATHSPEC_PREFER_CWD == 0 {
            BUG!("PATHSPEC_PREFER_CWD requires arguments");
        }
        pathspec.items.push(PathspecItem {
            match_: prefix.to_vec(),
            original: prefix.to_vec(),
            nowildcard_len: prefix.len(),
            prefix: prefix.len(),
            ..PathspecItem::default()
        });
        return pathspec;
    }

    if args.iter().any(|a| a.as_ref().is_empty()) {
        die!("empty string is not a valid pathspec. please use . instead if you meant to match all paths");
    }

    let mut nr_exclude = 0;
    for entry in args {
        let entry = entry.as_ref();
        let item = init_pathspec_item(flags, prefix, entry);
        if item.magic & PATHSPEC_EXCLUDE != 0 {
            nr_exclude += 1;
        }
        if item.magic & magic_mask != 0 {
            let mut sb = Vec::new();
            pathspec_magic_names(item.magic & magic_mask, &mut sb);
            die!("{}: pathspec magic not supported by this command: {}", b(entry), b(&sb));
        }
        if flags & PATHSPEC_SYMLINK_LEADING_PATH != 0 && has_symlink_leading_path(&item.match_) {
            die!("pathspec '{}' is beyond a symbolic link", b(entry));
        }
        if item.nowildcard_len < item.match_.len() {
            pathspec.has_wildcard = true;
        }
        pathspec.magic |= item.magic;
        pathspec.items.push(item);
    }

    // If everything is an exclude pattern, add one positive pattern that
    // matches everything.
    if nr_exclude == args.len() {
        let prefix = if flags & PATHSPEC_PREFER_CWD == 0 { b"" } else { prefix };
        pathspec.items.push(init_pathspec_item(0, prefix, b"."));
    }

    if pathspec.magic & PATHSPEC_MAXDEPTH != 0 {
        if flags & PATHSPEC_KEEP_ORDER != 0 {
            BUG!("PATHSPEC_MAXDEPTH_VALID and PATHSPEC_KEEP_ORDER are incompatible");
        }
        qsort_by(&mut pathspec.items, |a, b| a.match_.cmp(&b.match_));
    }
    pathspec
}

/// Like [`parse_pathspec`], with the lines of a file, or stdin if it is "-".
pub fn parse_pathspec_file(
    magic_mask: u32,
    flags: u32,
    prefix: Option<&[u8]>,
    file: &[u8],
    nul_term_line: bool,
) -> Pathspec {
    let mut parsed_file = Vec::new();
    let mut read_all = |fp: &mut crate::stdio::Stream| {
        let mut buf = Vec::new();
        let term = if nul_term_line { 0 } else { b'\n' };
        while if nul_term_line { strbuf::getdelim(&mut buf, fp, term) } else { strbuf::getline(&mut buf, fp) } {
            let line = c_str(&buf);
            if !nul_term_line && line.first() == Some(&b'"') {
                match unquote_c_style(line) {
                    Some((unquoted, _)) => parsed_file.push(c_str(&unquoted).to_vec()),
                    _ => die!("line is badly quoted: {}", b(line)),
                }
            } else {
                parsed_file.push(line.to_vec());
            }
        }
    };
    if file == b"-" {
        read_all(&mut crate::stdio::stdin());
    } else {
        read_all(&mut crate::wrapper::xfopen_read(file));
    }
    parse_pathspec(magic_mask, flags, prefix, &parsed_file)
}

pub fn match_pathspec_attrs(istate: &IndexState, name: &[u8], item: &PathspecItem) -> bool {
    let mut check = item.attr_check.take().unwrap_or_else(|| BUG!("pathspec item without attributes"));
    git_check_attr(Some(istate), name, &mut check);
    let matched = item.attr_match.iter().zip(&check.items).all(|(want, item)| match (&item.value, want) {
        (AttrValue::True, AttrMatch::Set)
        | (AttrValue::False, AttrMatch::Unset)
        | (AttrValue::Unset, AttrMatch::Unspecified) => true,
        (AttrValue::Value(v), AttrMatch::Value(want)) => **v == **want,
        _ => false,
    });
    *item.attr_check.borrow_mut() = Some(check);
    matched
}

/// Whether the pathspec has the potential to match partial contents of a
/// sparse directory, so that the index should be expanded. For the sake of
/// simplicity, always true with "magic".
pub fn pathspec_needs_expanded_index(istate: &IndexState, pathspec: &Pathspec) -> bool {
    if !istate.is_sparse() {
        return false;
    }
    if pathspec.magic != 0 {
        return true;
    }
    let mut skip_worktree_seen = None;
    pathspec.items.iter().enumerate().any(|(i, item)| {
        let match_ = &item.match_;
        // If the item has a wildcard, the index should be expanded if it could
        // match a subset of entries inside of a sparse directory (but not the
        // entire directory).
        //
        // If it is a literal path, the index only needs to be expanded if a)
        // it isn't in the sparse checkout cone and b) it doesn't match any
        // sparse directories.
        if item.nowildcard_len < match_.len() {
            // If the pattern is a path inside the cone followed by only
            // wildcards, it cannot match partial sparse directories.
            if match_[item.nowildcard_len..].iter().all(|&c| c == b'*')
                && path_in_cone_mode_sparse_checkout(match_, istate)
            {
                return false;
            }
            (0..istate.nr()).map(|pos| istate.ce(pos)).filter(|ce| ce.is_sparse_dir()).any(|ce| {
                let name = ce.name();
                // Either the sparse directory is the first component of the
                // pathspec, or the part before the wildcard is shorter and the
                // pathspec does not match the whole directory.
                let (s1, s2) = truncated(match_, name, item.nowildcard_len);
                (item.nowildcard_len > name.len() && match_.starts_with(name))
                    || (s1 == s2 && !wildmatch(match_, name, 0))
            })
        } else {
            !path_in_cone_mode_sparse_checkout(match_, istate)
                && skip_worktree_seen.get_or_insert_with(|| find_pathspecs_matching_skip_worktree(pathspec, istate))[i]
                    == 0
        }
    })
}
