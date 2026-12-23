//! Recursive file name detection with exclude files, index knowledge etc.
//! Ported from dir.c. The untracked cache is in [`untracked`].
//!
//! Copyright (C) Linus Torvalds, 2005-2006
//!                Junio Hamano, 2005-2006

mod untracked;

pub use untracked::*;

use crate::abspath::{is_dir_sep, is_directory, realpath};
use crate::cstdlib::{at, c_str};
use crate::ctype::{is_glob_special, isdigit, isspace};
use crate::environment::{fspathcmp, fspatheq, fspathncmp};
use crate::hash::ObjectId;
use crate::hashmap::{HashMap, memihash, strhash};
use crate::object::ObjectType;
use crate::path::{relative_path, repo_git_path, safe_create_leading_directories};
use crate::pathspec::{
    PATHSPEC_ALL_MAGIC, PATHSPEC_EXCLUDE, PATHSPEC_GLOB, PATHSPEC_ICASE, PATHSPEC_MAXDEPTH, PATHSPEC_ONESTAR, Pathspec,
    PathspecItem, match_pathspec_attrs,
};
use crate::read_cache::IndexState;
use crate::refs::repo_resolve_gitlink_ref;
use crate::repository::{Repository, the_repository};
use crate::setup::{have_repository, is_nonbare_repository_dir, original_cwd};
use crate::statinfo::StatData;
use crate::strbuf;
use crate::submodule::{is_submodule_active, submodule_name_to_gitdir};
use crate::submodule_config::submodule_from_path;
use crate::symlinks::has_symlink_leading_path;
use crate::trace2;
use crate::usage::{b, errno};
use crate::utf8::skip_utf8_bom;
use crate::wildmatch::{WM_CASEFOLD, WM_PATHNAME, wildmatch};
use crate::wrapper::*;
use std::rc::Rc;

/// The maximum size of a pattern/exclude file. If the file exceeds this size
/// we will ignore it.
const PATTERN_MAX_FILE_SIZE: usize = 100 * 1024 * 1024;

/// Tells [`read_directory`] how a file or directory should be treated. Values
/// are ordered by significance, e.g. if a directory contains both excluded and
/// untracked files, it is listed as untracked.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum PathTreatment {
    None,
    Recurse,
    Excluded,
    Untracked,
}

/// A directory entry; `d_type` is `DT_UNKNOWN` if the filesystem does not tell.
pub struct DirEntry {
    pub name: Vec<u8>,
    pub d_type: u8,
}

/// An open directory; `DIR *`.
pub struct Dir(std::ptr::NonNull<libc::DIR>);

/// `opendir()`; fails with errno set.
pub fn read_dir(path: &[u8]) -> Option<Dir> {
    // SAFETY: the path is NUL-terminated.
    std::ptr::NonNull::new(unsafe { libc::opendir(cstr(path).as_ptr()) }).map(Dir)
}

/// `readdir_skip_dot_and_dotdot()`
impl Iterator for Dir {
    type Item = DirEntry;
    fn next(&mut self) -> Option<DirEntry> {
        loop {
            crate::usage::set_errno(0);
            // SAFETY: the stream is open; the entry is copied before the next
            // call, and its name is NUL-terminated.
            let entry = unsafe {
                let de = libc::readdir(self.0.as_ptr());
                if de.is_null() {
                    return None;
                }
                let name = std::ffi::CStr::from_ptr((&raw const (*de).d_name).cast()).to_bytes().to_vec();
                DirEntry { name, d_type: (*de).d_type }
            };
            if !is_dot_or_dotdot(&entry.name) {
                return Some(entry);
            }
        }
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        // SAFETY: opened by opendir() and closed only here.
        unsafe { libc::closedir(self.0.as_ptr()) };
    }
}

/// The names in the work tree, which are precomposed if so configured.
pub(crate) fn read_worktree_dir(path: &[u8]) -> Option<impl Iterator<Item = DirEntry> + use<>> {
    let precompose = crate::precompose_utf8::precompose_entry_name;
    Some(read_dir(path)?.map(move |e| DirEntry { name: precompose(e.name), d_type: e.d_type }))
}

pub fn is_dot_or_dotdot(name: &[u8]) -> bool {
    name == b"." || name == b".."
}

/// Calls `f` for each regular file below `path`, until it returns non-zero.
pub fn for_each_file_in_dir(path: &mut Vec<u8>, f: &mut dyn FnMut(&[u8]) -> i32) -> i32 {
    let Some(dir) = read_worktree_dir(path) else { return 0 };
    let baselen = path.len();
    let mut res = 0;
    for e in dir {
        // As in C, the path is reset only after the entry was looked at.
        let dtype = get_dtype(&e, path, false);
        path.truncate(baselen);
        path.extend_from_slice(&e.name);
        if dtype == libc::DT_REG {
            res = f(path);
        } else if dtype == libc::DT_DIR {
            path.push(b'/');
            res = for_each_file_in_dir(path, f);
        }
        if res != 0 {
            break;
        }
    }
    res
}

pub fn count_slashes(s: &[u8]) -> usize {
    s.iter().filter(|&&c| c == b'/').count()
}

/// Whether one path is the other or a directory that contains it.
pub fn paths_collide(a: &[u8], b: &[u8]) -> bool {
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    if short.len() == long.len() {
        return fspatheq(short, long);
    }
    is_dir_sep(long[short.len()]) && fspathncmp(short, long, short.len()).is_eq()
}

/// Matches with the first `prefix` bytes taken literally.
pub fn git_fnmatch(item: &PathspecItem, mut pattern: &[u8], mut string: &[u8], prefix: usize) -> bool {
    if prefix > 0 {
        if !item.eq_n(pattern, string, prefix) {
            return false;
        }
        pattern = &pattern[prefix..];
        string = &string[prefix..];
    }
    if item.flags & PATHSPEC_ONESTAR != 0 {
        let pattern = &pattern[1..];
        return string.len() >= pattern.len() && item.eq(pattern, &string[string.len() - pattern.len()..]);
    }
    let casefold = if item.magic & PATHSPEC_ICASE != 0 { WM_CASEFOLD } else { 0 };
    // Without :(glob), the wildcards also match slashes.
    let pathname = if item.magic & PATHSPEC_GLOB != 0 { WM_PATHNAME } else { 0 };
    wildmatch(pattern, string, pathname | casefold)
}

fn fnmatch_icase_mem(pattern: &[u8], string: &[u8], mut flags: u32) -> bool {
    if the_repository().ignore_case() {
        flags |= WM_CASEFOLD;
    }
    wildmatch(pattern, string, flags)
}

/// The length of the common prefix, and the item it can be taken from.
fn common_prefix_len(pathspec: &Pathspec) -> (usize, Option<usize>) {
    // ":(icase)path" is treated as a pathspec full of wildcard. In other
    // words, only prefix is considered common prefix. If the pathspec is
    // abc/foo abc/bar, running in subdir xyz, the common prefix is still xyz,
    // not xyz/abc as in non-:(icase).
    pathspec.guard(PATHSPEC_ALL_MAGIC);

    let mut first = None;
    let mut max = 0;
    for (n, item) in pathspec.items.iter().enumerate() {
        if item.magic & PATHSPEC_EXCLUDE != 0 {
            continue;
        }
        let first = *first.get_or_insert(n);
        let item_len = if item.magic & PATHSPEC_ICASE != 0 { item.prefix } else { item.nowildcard_len };
        let (mut i, mut len) = (0, 0);
        while i < item_len && (n == first || i < max) {
            let c = item.match_[i];
            if c != at(&pathspec.items[first].match_, i) {
                break;
            }
            i += 1;
            if c == b'/' {
                len = i;
            }
        }
        if n == first || len < max {
            max = len;
            if max == 0 {
                break;
            }
        }
    }
    (max, first)
}

/// The longest leading path common among all pathspec items that are not
/// excluded.
pub fn common_prefix(pathspec: &Pathspec) -> Option<&[u8]> {
    let (len, item) = common_prefix_len(pathspec);
    (len > 0).then(|| &pathspec.items[item.expect("an item with a prefix")].match_[..len])
}

/// Fills `dir` with the untracked and/or ignored files; returns the length of
/// the common prefix of the pathspec.
pub fn fill_directory(dir: &mut DirStruct, istate: &IndexState, pathspec: &Pathspec) -> usize {
    let exclusive_flags = DIR_SHOW_IGNORED | DIR_SHOW_IGNORED_TOO;
    if dir.flags & exclusive_flags == exclusive_flags {
        BUG!("DIR_SHOW_IGNORED and DIR_SHOW_IGNORED_TOO are exclusive");
    }
    // Use the common prefix for the pathspec to optimize the directory walk.
    let prefix = common_prefix(pathspec).unwrap_or_default();
    read_directory(dir, istate, prefix, Some(pathspec));
    prefix.len()
}

pub fn within_depth(name: &[u8], depth: i32, max_depth: i32) -> bool {
    depth as i64 + count_slashes(name) as i64 <= i64::from(max_depth)
}

/// Reads the blob with the given OID, and appends a trailing LF if the last
/// line doesn't have one. Updates `oid_stat` with the OID.
fn do_read_blob(oid: &ObjectId, oid_stat: Option<&mut OidStat>) -> Option<Vec<u8>> {
    let (type_, mut data) = the_repository().objects().read_object(oid)?;
    if type_ != ObjectType::Blob {
        return None;
    }
    if let Some(oid_stat) = oid_stat {
        oid_stat.stat = StatData::default();
        oid_stat.oid = *oid;
    }
    if !data.is_empty() {
        strbuf::complete(&mut data, b'\n');
    }
    Some(data)
}

const DO_MATCH_EXCLUDE: u32 = 1 << 0;
const DO_MATCH_DIRECTORY: u32 = 1 << 1;
const DO_MATCH_LEADING_PATHSPEC: u32 = 1 << 2;

pub const MATCHED_RECURSIVELY: i32 = 1;
pub const MATCHED_RECURSIVELY_LEADING_PATHSPEC: i32 = 2;
pub const MATCHED_FNMATCH: i32 = 3;
pub const MATCHED_EXACTLY: i32 = 4;

/// Does the given pathspec match the given name?  A match is found if
///
/// (1) the pathspec string is leading directory of 'name' ("RECURSIVELY"), or
/// (2) the pathspec string has a leading part matching 'name' ("LEADING"), or
/// (3) the pathspec string is a wildcard and matches 'name' ("WILDCARD"), or
/// (4) the pathspec string is exactly the same as 'name' ("EXACT").
///
/// Return value tells which case it was (1-4), or 0 when there is no match.
///
/// It may be instructive to look at a small table of concrete examples
/// to understand the differences between 1, 2, and 4:
///
/// ```text
///                              Pathspecs
///                |    a/b    |   a/b/    |   a/b/c
///          ------+-----------+-----------+------------
///          a/b   |  EXACT    |  EXACT[1] | LEADING[2]
///  Names   a/b/  | RECURSIVE |   EXACT   | LEADING[2]
///          a/b/c | RECURSIVE | RECURSIVE |   EXACT
/// ```
///
/// [1] Only if DO_MATCH_DIRECTORY is passed; otherwise, this is NOT a match.
/// [2] Only if DO_MATCH_LEADING_PATHSPEC is passed; otherwise, not a match.
///
/// `full_name` may be longer than `namelen`; the wildcards see all of it.
fn match_pathspec_item(
    istate: Option<&IndexState>,
    item: &PathspecItem,
    prefix: usize,
    full_name: &[u8],
    namelen: usize,
    flags: u32,
) -> i32 {
    // The part of the prefix has been compared by the caller. Do not trust it
    // when :(icase) is involved: suppose the pathspec is 'foo' and '../bar'
    // running from subdir 'xyz'. The common prefix will be empty, and there
    // may be xyz/foo _and_ XYZ/foo. The user does not want XYZ/foo, only the
    // "foo" part should be case-insensitive.
    if item.prefix > 0 && item.magic & PATHSPEC_ICASE != 0 && !full_name.starts_with(&item.match_[..item.prefix]) {
        return 0;
    }

    if !item.attr_match.is_empty() {
        let Some(istate) = istate else { BUG!("magic PATHSPEC_ATTR requires an index") };
        if !match_pathspec_attrs(istate, &full_name[..namelen], item) {
            return 0;
        }
    }

    let match_ = &item.match_[prefix..];
    let name = &full_name[prefix..];
    // Without its trailing slash a directory may be shorter than the prefix.
    let namelen = namelen.saturating_sub(prefix);
    let matchlen = match_.len();
    let has_wildcard = item.nowildcard_len < item.match_.len();
    let nowildcard_len = item.nowildcard_len.saturating_sub(prefix);

    // If the match was just the prefix, we matched.
    if match_.is_empty() {
        return MATCHED_RECURSIVELY;
    }

    if matchlen <= namelen && item.eq_n(match_, name, matchlen) {
        if matchlen == namelen {
            return MATCHED_EXACTLY;
        }
        if match_[matchlen - 1] == b'/' || name[matchlen] == b'/' {
            return MATCHED_RECURSIVELY;
        }
    } else if flags & DO_MATCH_DIRECTORY != 0
        && match_[matchlen - 1] == b'/'
        && namelen == matchlen - 1
        && item.eq_n(match_, name, namelen)
    {
        return MATCHED_EXACTLY;
    }

    if has_wildcard && git_fnmatch(item, match_, name, nowildcard_len) {
        return MATCHED_FNMATCH;
    }

    // Perform checks to see if "name" is a leading string of the pathspec.
    if flags & DO_MATCH_LEADING_PATHSPEC != 0 && flags & DO_MATCH_EXCLUDE == 0 {
        // name is a literal prefix of the pathspec
        let offset = usize::from(namelen > 0 && name[namelen - 1] == b'/');
        if namelen < matchlen && match_[namelen - offset] == b'/' && item.eq_n(match_, name, namelen) {
            return MATCHED_RECURSIVELY_LEADING_PATHSPEC;
        }
        // name doesn't match up to the first wild character
        if has_wildcard && !item.eq_n(match_, name, nowildcard_len) {
            return 0;
        }
        // name has no wildcard, and it didn't match as a leading pathspec so
        // return.
        if !has_wildcard {
            return 0;
        }
        // Here is where we would perform a wildmatch to check if "name" can be
        // matched as a directory (or a prefix) against the pathspec. Since
        // wildmatch doesn't have this capability at the present we have to
        // punt and say that it is a match, potentially returning a false
        // positive.
        return MATCHED_RECURSIVELY_LEADING_PATHSPEC;
    }
    0
}

/// Must only be called by [`match_pathspec_with_flags`]; otherwise pathspecs
/// like ':!unwanted_path' risk being ignored.
///
/// Returns the nature of the closest (i.e. most specific) match of the name to
/// any of the pathspecs. Each element of `seen` is updated in the same way
/// for one item, so that those which stay zero after all names were tried did
/// not match anything.
fn do_match_pathspec(
    istate: Option<&IndexState>,
    ps: &Pathspec,
    name: &[u8],
    namelen: usize,
    prefix: usize,
    mut seen: Option<&mut [u8]>,
    flags: u32,
) -> i32 {
    ps.guard(PATHSPEC_ALL_MAGIC);
    let limited = ps.recursive && ps.magic & PATHSPEC_MAXDEPTH != 0 && ps.max_depth != -1;
    if ps.items.is_empty() {
        if !limited {
            return MATCHED_RECURSIVELY;
        }
        return if within_depth(&name[..namelen], 0, ps.max_depth) { MATCHED_EXACTLY } else { 0 };
    }

    let mut retval = 0;
    for (i, item) in ps.items.iter().enumerate().rev() {
        if (flags & DO_MATCH_EXCLUDE != 0) != (item.magic & PATHSPEC_EXCLUDE != 0) {
            continue;
        }
        if let Some(seen) = seen.as_deref_mut() {
            if i32::from(seen[i]) == MATCHED_EXACTLY && item.nowildcard_len == item.match_.len() {
                continue;
            }
            // Make exclude patterns optional and never report "pathspec
            // ':(exclude)foo' matches no files".
            if item.magic & PATHSPEC_EXCLUDE != 0 {
                seen[i] = MATCHED_FNMATCH as u8;
            }
        }
        let mut how = match_pathspec_item(istate, item, prefix, name, namelen, flags);
        if limited && how != 0 && how != MATCHED_FNMATCH {
            let mut below = name[prefix..namelen].get(item.match_.len()..).unwrap_or_default();
            below = below.strip_prefix(b"/").unwrap_or(below);
            how = if within_depth(below, 0, ps.max_depth) { MATCHED_EXACTLY } else { 0 };
        }
        if how != 0 {
            retval = retval.max(how);
            if let Some(seen) = seen.as_deref_mut() {
                seen[i] = seen[i].max(how as u8);
            }
        }
    }
    retval
}

fn match_pathspec_with_flags(
    istate: Option<&IndexState>,
    ps: &Pathspec,
    name: &[u8],
    namelen: usize,
    prefix: usize,
    mut seen: Option<&mut [u8]>,
    flags: u32,
) -> i32 {
    let positive = do_match_pathspec(istate, ps, name, namelen, prefix, seen.as_deref_mut(), flags);
    if ps.magic & PATHSPEC_EXCLUDE == 0 || positive == 0 {
        return positive;
    }
    match do_match_pathspec(istate, ps, name, namelen, 0, seen, flags | DO_MATCH_EXCLUDE) {
        0 => positive,
        _ => 0,
    }
}

/// How `name` matches: 0 or one of the `MATCHED_*` values. The first `prefix`
/// bytes are known to match.
pub fn match_pathspec(
    istate: Option<&IndexState>,
    ps: &Pathspec,
    name: &[u8],
    prefix: usize,
    seen: Option<&mut [u8]>,
    is_dir: bool,
) -> i32 {
    let flags = if is_dir { DO_MATCH_DIRECTORY } else { 0 };
    match_pathspec_with_flags(istate, ps, name, name.len(), prefix, seen, flags)
}

/// If `is_dir`, also matches the directories that lead to the pathspec.
pub fn match_leading_pathspec(
    istate: Option<&IndexState>,
    ps: &Pathspec,
    name: &[u8],
    prefix: usize,
    seen: Option<&mut [u8]>,
    is_dir: bool,
) -> i32 {
    let flags = if is_dir { DO_MATCH_DIRECTORY | DO_MATCH_LEADING_PATHSPEC } else { 0 };
    match_pathspec_with_flags(istate, ps, name, name.len(), prefix, seen, flags)
}

/// Matches an element of `dir.entries` or `dir.ignored`.
pub fn dir_path_match(
    istate: &IndexState,
    name: &[u8],
    pathspec: &Pathspec,
    prefix: usize,
    seen: Option<&mut [u8]>,
) -> i32 {
    let has_trailing_dir = name.last() == Some(&b'/');
    let namelen = name.len() - usize::from(has_trailing_dir);
    let flags = if has_trailing_dir { DO_MATCH_DIRECTORY } else { 0 };
    match_pathspec_with_flags(Some(istate), pathspec, name, namelen, prefix, seen, flags)
}

/// Check if a submodule is a superset of the pathspec.
pub fn submodule_path_match(istate: &IndexState, ps: &Pathspec, submodule_name: &[u8], seen: Option<&mut [u8]>) -> i32 {
    match_leading_pathspec(Some(istate), ps, submodule_name, 0, seen, true)
}

/// Reports the items that did not match anything; returns their number.
pub fn report_path_error(ps_matched: &[u8], pathspec: &Pathspec) -> i32 {
    let mut errors = 0;
    for (item, _) in pathspec.items.iter().zip(ps_matched).filter(|(_, matched)| **matched == 0) {
        // The caller might have fed identical pathspec twice. Do not barf on
        // such a mistake.
        let mut others = pathspec.items.iter().zip(ps_matched);
        if others.any(|(other, matched)| *matched != 0 && other.original == item.original) {
            continue;
        }
        error!("pathspec '{}' did not match any file(s) known to git", b(&item.original));
        errors += 1;
    }
    errors
}

/// The length of the "simple" part of a path match limiter.
pub fn simple_length(match_: &[u8]) -> usize {
    match_.iter().position(|&c| is_glob_special(c)).unwrap_or(match_.len())
}

pub fn no_wildcard(string: &[u8]) -> bool {
    simple_length(string) == string.len()
}

pub const PATTERN_FLAG_NODIR: u32 = 1;
pub const PATTERN_FLAG_ENDSWITH: u32 = 4;
pub const PATTERN_FLAG_MUSTBEDIR: u32 = 8;
pub const PATTERN_FLAG_NEGATIVE: u32 = 16;

/// Returns the pattern without '!' and the trailing slash, the flags and the
/// length of the part before the first wildcard.
pub fn parse_path_pattern(pattern: &[u8]) -> (&[u8], u32, usize) {
    let mut flags = 0;
    let mut p = pattern;
    if let Some(rest) = p.strip_prefix(b"!") {
        flags |= PATTERN_FLAG_NEGATIVE;
        p = rest;
    }
    let nowildcardlen = simple_length(p);
    if p.first() == Some(&b'*') && no_wildcard(&p[1..]) {
        flags |= PATTERN_FLAG_ENDSWITH;
    }
    if let Some(rest) = p.strip_suffix(b"/") {
        flags |= PATTERN_FLAG_MUSTBEDIR;
        p = rest;
    }
    if !p.contains(&b'/') {
        flags |= PATTERN_FLAG_NODIR;
    }
    // This may have counted the trailing slash.
    (p, flags, nowildcardlen.min(p.len()))
}

/// `struct path_pattern`
#[derive(Debug)]
pub struct PathPattern {
    pub pattern: Vec<u8>,
    pub nowildcardlen: usize,
    /// The directory of the file, with a trailing slash unless empty.
    pub base: Rc<[u8]>,
    pub flags: u32,
    /// Counting starts from 1 for line numbers in ignore files, and from -1
    /// decrementing for patterns from the command line.
    pub srcpos: i32,
    /// `pattern->pl->src`
    pub src: Option<Rc<[u8]>>,
}

/// A set of directories of cone mode patterns, as "/dir/subdir". The same one
/// can be added multiple times.
#[derive(Default, Debug)]
pub struct ConeSet(HashMap<Vec<u8>>);

impl ConeSet {
    /// `fspathhash()`
    fn hash(path: &[u8]) -> u32 {
        if the_repository().ignore_case() { memihash(path) } else { strhash(path) }
    }

    fn find(&self, path: &[u8]) -> Option<u32> {
        let icase = the_repository().ignore_case();
        self.0.find(ConeSet::hash(path), |_, p| if icase { p.eq_ignore_ascii_case(path) } else { p == path })
    }

    pub fn add(&mut self, path: Vec<u8>) {
        self.0.add(ConeSet::hash(&path), path);
    }

    fn remove(&mut self, path: &[u8]) {
        if let Some(id) = self.find(path) {
            self.0.remove(id);
        }
    }

    /// `hashmap_contains_path()`
    pub fn contains(&self, path: &[u8]) -> bool {
        self.find(path).is_some()
    }

    /// `hashmap_contains_parent()`: whether it has a directory that leads to
    /// `path`.
    pub fn contains_parent(&self, path: &[u8]) -> bool {
        let mut buffer = Vec::with_capacity(path.len() + 1);
        if path.first() != Some(&b'/') {
            buffer.push(b'/');
        }
        buffer.extend_from_slice(path);
        while let Some(slash_pos @ 1..) = buffer.iter().rposition(|&c| c == b'/') {
            buffer.truncate(slash_pos);
            if self.contains(&buffer) {
                return true;
            }
        }
        false
    }

    pub fn iter(&self) -> impl Iterator<Item = &[u8]> {
        self.0.iter().map(|(_, path)| &path[..])
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// `struct pattern_list`: the patterns of one file, or from another source
/// such as the command line. They are used from the last to the first.
#[derive(Default, Debug)]
pub struct PatternList {
    /// Origin of the patterns.
    pub src: Option<Rc<[u8]>>,
    pub patterns: Vec<Rc<PathPattern>>,
    /// While scanning the patterns, we attempt to match them with the
    /// sparse-checkout "cone mode"; if that works, the directories are also in
    /// the sets below.
    pub use_cone_patterns: bool,
    pub full_cone: bool,
    /// Directories whose contents are included recursively.
    pub recursive_hashmap: ConeSet,
    /// Directories from which only the direct files are included.
    pub parent_hashmap: ConeSet,
}

/// Removes backslashes, and "/*" at the end.
fn dup_and_filter_pattern(pattern: &[u8]) -> Vec<u8> {
    let mut result = Vec::with_capacity(pattern.len());
    let mut read = pattern.iter();
    while let Some(&(mut c)) = read.next() {
        if c == b'\\' {
            // A backslash at the end stays out as well.
            match read.next() {
                Some(&next) => c = next,
                None => break,
            }
        }
        result.push(c);
    }
    if result.len() > 2 && result.ends_with(b"/*") {
        result.truncate(result.len() - 2);
    }
    result
}

impl PatternList {
    /// Returns whether the pattern fits the cone mode.
    fn add_cone_pattern(&mut self, given: &PathPattern) -> bool {
        let pattern = &given.pattern[..];
        let negative = given.flags & PATTERN_FLAG_NEGATIVE != 0;
        let mustbedir = given.flags & PATTERN_FLAG_MUSTBEDIR != 0;

        if negative && mustbedir && pattern == b"/*" {
            self.full_cone = false;
            return true;
        }
        if given.flags == 0 && pattern == b"/*" {
            self.full_cone = true;
            return true;
        }
        if pattern.len() < 2
            || pattern[0] != b'/'
            || pattern.windows(2).any(|w| w == b"**")
            || (!mustbedir && pattern != b"/*")
        {
            warning!("unrecognized pattern: '{}'", b(pattern));
            return false;
        }

        for cur in 1..pattern.len() {
            let (prev, c, next) = (pattern[cur - 1], pattern[cur], at(pattern, cur + 1));
            // Watch for glob characters '*', '\', '[', '?', but only if they
            // are not escaped. Allow the initial '\', and a '*' that follows
            // the last '/'.
            if is_glob_special(c)
                && prev != b'\\'
                && !(c == b'\\' && is_glob_special(next))
                && !(prev == b'/' && c == b'*' && next == 0)
            {
                warning!("unrecognized pattern: '{}'", b(pattern));
                return false;
            }
        }

        if pattern.len() > 2 && pattern.ends_with(b"/*") {
            if !negative {
                warning!("unrecognized pattern: '{}'", b(pattern));
                return false;
            }
            let truncated = dup_and_filter_pattern(pattern);
            if !self.recursive_hashmap.contains(&truncated) {
                // We did not see the "parent" included.
                warning!("unrecognized negative pattern: '{}'", b(pattern));
                return false;
            }
            self.recursive_hashmap.remove(&truncated);
            self.parent_hashmap.add(truncated);
            return true;
        }

        if negative {
            warning!("unrecognized negative pattern: '{}'", b(pattern));
            return false;
        }

        let translated = dup_and_filter_pattern(pattern);
        let repeated = self.parent_hashmap.contains(&translated);
        self.recursive_hashmap.add(translated);
        if repeated {
            // We already included this at the parent level.
            warning!("your sparse-checkout file may have issues: pattern '{}' is repeated", b(pattern));
        }
        !repeated
    }

    /// `add_pattern()`
    pub fn add_pattern(&mut self, string: &[u8], base: &Rc<[u8]>, srcpos: i32) {
        let (pattern, flags, nowildcardlen) = parse_path_pattern(string);
        let pattern = Rc::new(PathPattern {
            pattern: pattern.to_vec(),
            nowildcardlen,
            base: base.clone(),
            flags,
            srcpos,
            src: self.src.clone(),
        });
        self.patterns.push(pattern.clone());
        if self.use_cone_patterns && !self.add_cone_pattern(&pattern) {
            warning!("disabling cone pattern matching");
            self.recursive_hashmap = ConeSet::default();
            self.parent_hashmap = ConeSet::default();
            self.use_cone_patterns = false;
        }
    }

    /// `add_patterns_from_buffer()`: adds the lines that end with a LF.
    pub fn add_from_buffer(&mut self, mut buf: &[u8], base: &Rc<[u8]>) {
        self.recursive_hashmap = ConeSet::default();
        self.parent_hashmap = ConeSet::default();
        skip_utf8_bom(&mut buf);
        let mut lineno = 0;
        while let Some(end) = buf.iter().position(|&c| c == b'\n') {
            let entry = &buf[..end];
            buf = &buf[end + 1..];
            lineno += 1;
            if !entry.is_empty() && entry[0] != b'#' {
                let entry = c_str(entry.strip_suffix(b"\r").unwrap_or(entry));
                self.add_pattern(trim_trailing_spaces(entry), base, lineno);
            }
        }
    }

    /// `add_patterns_from_file_to_list()`: reads patterns from a file, or if
    /// it does not exist from the index, if given. Fails if there is neither.
    pub fn add_from_file(&mut self, fname: &[u8], base: &[u8], istate: Option<&IndexState>, flags: u32) -> bool {
        self.add_patterns(fname, &base.into(), istate, flags, None)
    }

    /// `add_patterns_from_blob_to_list()`
    pub fn add_from_blob(&mut self, oid: &ObjectId, base: &[u8]) -> bool {
        let Some(buf) = do_read_blob(oid, None) else { return false };
        if buf.is_empty() {
            return true;
        }
        if buf.len() > PATTERN_MAX_FILE_SIZE {
            warning!("ignoring excessively large pattern blob: {}", oid);
            return false;
        }
        self.add_from_buffer(&buf, &base.into());
        true
    }

    /// Fills `oid_stat`, if given, with the object ID and the stat data of the
    /// file. If it is valid, it must be about the same file.
    fn add_patterns(
        &mut self,
        fname: &[u8],
        base: &Rc<[u8]>,
        istate: Option<&IndexState>,
        flags: u32,
        oid_stat: Option<&mut OidStat>,
    ) -> bool {
        let fd = if flags & PATTERN_NOFOLLOW != 0 {
            open_nofollow(fname, libc::O_RDONLY)
        } else {
            open(fname, libc::O_RDONLY, 0)
        };
        let st = if fd < 0 { None } else { fstat(fd) };
        let buf = if let Some(st) = st {
            let size = st.st_size as usize;
            if size == 0 {
                close(fd);
                if let Some(oid_stat) = oid_stat {
                    let oid = *the_repository().hash_algo().empty_blob();
                    *oid_stat = OidStat { stat: StatData::new(&st), oid, valid: true };
                }
                return true;
            }
            let mut buf = vec![0; size];
            let complete = read_in_full(fd, &mut buf) == size as isize;
            close(fd);
            if !complete {
                return false;
            }
            buf.push(b'\n');
            if let Some(oid_stat) = oid_stat {
                let racy = |sd: &StatData| istate.map_or_else(|| sd.compare(&st), |i| i.match_stat_data_racy(sd, &st));
                if !oid_stat.valid || racy(&oid_stat.stat) != 0 {
                    let indexed = istate.and_then(|istate| {
                        let ce = istate.ce(istate.name_pos(fname).ok()?);
                        let same = ce.stage() == 0
                            && ce.uptodate()
                            && !crate::convert::would_convert_to_git(Some(istate), fname);
                        same.then(|| ce.oid())
                    });
                    oid_stat.oid = indexed.unwrap_or_else(|| {
                        crate::object_file::hash_object_file(the_repository().hash_algo(), &buf, ObjectType::Blob)
                    });
                }
                oid_stat.stat = StatData::new(&st);
                oid_stat.valid = true;
            }
            buf
        } else {
            if fd < 0 {
                warn_on_fopen_errors(fname);
            } else {
                close(fd);
            }
            // The file may be in the index but not in a sparse work tree.
            let blob = istate.and_then(|istate| {
                let ce = istate.ce(istate.name_pos(fname).ok()?);
                if ce.skip_worktree() { do_read_blob(&ce.oid(), oid_stat) } else { None }
            });
            match blob {
                None => return false,
                Some(buf) if buf.is_empty() => return true,
                Some(buf) => buf,
            }
        };

        if buf.len() > PATTERN_MAX_FILE_SIZE {
            warning!("ignoring excessively large pattern file: {}", b(fname));
            return false;
        }
        self.add_from_buffer(&buf, base);
        true
    }
}

fn trim_trailing_spaces(buf: &[u8]) -> &[u8] {
    let mut last_space = None;
    let mut p = 0;
    while p < buf.len() {
        match buf[p] {
            b' ' => _ = last_space.get_or_insert(p),
            b'\\' => {
                p += 1;
                if p == buf.len() {
                    return buf;
                }
                last_space = None;
            }
            _ => last_space = None,
        }
        p += 1;
    }
    &buf[..last_space.unwrap_or(buf.len())]
}

/// Flag of the functions that read patterns.
pub const PATTERN_NOFOLLOW: u32 = 1 << 0;

pub const DIR_SHOW_IGNORED: u32 = 1 << 0;
pub const DIR_SHOW_OTHER_DIRECTORIES: u32 = 1 << 1;
pub const DIR_HIDE_EMPTY_DIRECTORIES: u32 = 1 << 2;
pub const DIR_NO_GITLINKS: u32 = 1 << 3;
pub const DIR_COLLECT_IGNORED: u32 = 1 << 4;
pub const DIR_SHOW_IGNORED_TOO: u32 = 1 << 5;
pub const DIR_COLLECT_KILLED_ONLY: u32 = 1 << 6;
pub const DIR_KEEP_UNTRACKED_CONTENTS: u32 = 1 << 7;
pub const DIR_SHOW_IGNORED_TOO_MODE_MATCHING: u32 = 1 << 8;
pub const DIR_SKIP_NESTED_GIT: u32 = 1 << 9;

pub const EXC_CMDL: usize = 0;
pub const EXC_DIRS: usize = 1;
pub const EXC_FILE: usize = 2;

struct ExcludeStack {
    baselen: usize,
    ucd: Option<NodeId>,
}

/// `struct dir_struct`: options of a traversal, and the paths it found.
#[derive(Default)]
pub struct DirStruct {
    /// `DIR_*`; see dir.h.
    pub flags: u32,
    pub entries: Vec<Vec<u8>>,
    pub ignored: Vec<Vec<u8>>,
    /// Enables the untracked cache if set; must be the one of the index.
    pub untracked: Option<Rc<UntrackedCache>>,
    /// The name of the file to be read in each directory for excluded files
    /// (typically `.gitignore`).
    pub exclude_per_dir: Option<Vec<u8>>,

    /// Patterns from the command line, the per-directory files and the files
    /// that apply everywhere, in this order of precedence.
    exclude_list_group: [Vec<PatternList>; 3],
    /// One for each of the EXC_DIRS pattern lists.
    exclude_stack: Vec<ExcludeStack>,
    /// The pattern that excludes the directory `basebuf`.
    pattern: Option<Rc<PathPattern>>,
    basebuf: Vec<u8>,
    ss_info_exclude: OidStat,
    ss_excludes_file: OidStat,
    unmanaged_exclude_files: u32,
    visited_paths: usize,
    visited_directories: usize,
}

impl DirStruct {
    pub fn new(flags: u32) -> DirStruct {
        DirStruct { flags, ..DirStruct::default() }
    }

    /// `dir_clear()`
    pub fn clear(&mut self) {
        *self = DirStruct::default();
    }

    /// `add_pattern_list()`
    pub fn add_pattern_list(&mut self, group_type: usize, src: Option<&[u8]>) -> &mut PatternList {
        let group = &mut self.exclude_list_group[group_type];
        group.push(PatternList { src: src.map(Rc::from), ..PatternList::default() });
        group.last_mut().expect("just added")
    }

    /// `add_patterns_from_file_1()`: sets up core.excludesfile and
    /// .git/info/exclude.
    fn add_patterns_from_file_1(&mut self, fname: &[u8], oid_stat: Option<&mut OidStat>) {
        // Catch setup_standard_excludes() that's called before dir->untracked
        // is assigned.
        if self.untracked.is_none() {
            self.unmanaged_exclude_files += 1;
        }
        let pl = self.add_pattern_list(EXC_FILE, Some(fname));
        if !pl.add_patterns(fname, &b""[..].into(), None, 0, oid_stat) {
            die!("cannot use {} as an exclude file", b(fname));
        }
    }

    pub fn add_patterns_from_file(&mut self, fname: &[u8]) {
        self.unmanaged_exclude_files += 1; // see validate_untracked_cache()
        self.add_patterns_from_file_1(fname, None);
    }

    pub fn setup_standard_excludes(&mut self) {
        self.exclude_per_dir = Some(b".gitignore".to_vec());
        let repo = the_repository();
        let managed = self.untracked.is_some();

        // core.excludesfile defaulting to $XDG_CONFIG_HOME/git/ignore
        if let Some(file) = repo.excludes_file()
            && access_or_warn(&file, libc::R_OK, false) == 0
        {
            let mut oid_stat = self.ss_excludes_file;
            self.add_patterns_from_file_1(&file, managed.then_some(&mut oid_stat));
            self.ss_excludes_file = oid_stat;
        }

        // per repository user preference
        if have_repository() {
            let path = repo_git_path(repo, "info/exclude");
            if access_or_warn(&path, libc::R_OK, false) == 0 {
                let mut oid_stat = self.ss_info_exclude;
                self.add_patterns_from_file_1(&path, managed.then_some(&mut oid_stat));
                self.ss_info_exclude = oid_stat;
            }
        }
    }

    fn last_matching_pattern_from_lists(
        &self,
        istate: &IndexState,
        pathname: &[u8],
        basename: usize,
        dtype: &mut u8,
    ) -> Option<Rc<PathPattern>> {
        self.exclude_list_group.iter().find_map(|group| {
            group.iter().rev().find_map(|pl| pl.last_matching_pattern(pathname, basename, dtype, istate)).cloned()
        })
    }

    /// Loads the per-directory exclude lists for the directory `base`, which
    /// is empty or ends with a slash.
    fn prep_exclude(&mut self, istate: &IndexState, base: &[u8]) {
        // Pop the exclude lists which originate from directories not in the
        // prefix of the path being checked.
        while let Some(stk) = self.exclude_stack.last() {
            if stk.baselen <= base.len() && self.basebuf[..stk.baselen] == base[..stk.baselen] {
                break;
            }
            self.exclude_stack.pop();
            self.exclude_list_group[EXC_DIRS].pop();
            self.pattern = None;
        }

        // Skip traversing into sub directories if the parent is excluded.
        if self.pattern.is_some() {
            return;
        }

        // Read from the parent directories and push them down.
        let uc = self.untracked.clone();
        let mut current = self.exclude_stack.last().map(|stk| stk.baselen);
        self.basebuf.truncate(current.unwrap_or(0));
        let mut untracked = match self.exclude_stack.last() {
            _ if uc.is_none() => None,
            Some(stk) => stk.ucd,
            None => uc.as_ref().and_then(|uc| uc.root()),
        };

        while current.is_none_or(|c| c < base.len()) {
            let start = current.unwrap_or(0);
            let baselen = if current.is_none() {
                0
            } else {
                let Some(len) = base[start + 1..].iter().position(|&c| c == b'/') else {
                    die!("oops in prep_exclude");
                };
                let baselen = start + 1 + len + 1;
                untracked = uc.as_ref().and_then(|uc| uc.lookup(untracked, &base[start..baselen]));
                baselen
            };
            let stk = ExcludeStack { baselen, ucd: untracked };
            self.exclude_list_group[EXC_DIRS].push(PatternList::default());
            self.basebuf.extend_from_slice(&base[start..baselen]);

            // Abort if the directory is excluded.
            if baselen > 0 {
                let mut dt = libc::DT_DIR;
                let pattern =
                    self.last_matching_pattern_from_lists(istate, &self.basebuf[..baselen - 1], start, &mut dt);
                self.pattern = pattern.filter(|p| p.flags & PATTERN_FLAG_NEGATIVE == 0);
                if self.pattern.is_some() {
                    self.exclude_stack.push(stk);
                    return;
                }
            }

            // Try to read per-directory file.
            let mut oid_stat = OidStat::default();
            if let Some(exclude_per_dir) = &self.exclude_per_dir
                // If we know that no files have been added in this directory
                // and .gitignore does not exist before, then we can skip
                // loading it.
                && untracked.is_none_or(|ud| {
                    uc.as_ref().is_none_or(|uc| uc.with(ud, |d| !d.valid || !d.exclude_oid.is_null()))
                })
            {
                let src: Rc<[u8]> = [&self.basebuf[..], exclude_per_dir].concat().into();
                let pl = self.exclude_list_group[EXC_DIRS].last_mut().expect("just added");
                pl.src = Some(src.clone());
                let oid_stat = untracked.is_some().then_some(&mut oid_stat);
                pl.add_patterns(&src, &src[..baselen].into(), Some(istate), PATTERN_NOFOLLOW, oid_stat);
            }
            if let (Some(uc), Some(ud)) = (&uc, untracked) {
                uc.update_exclude_oid(ud, &oid_stat.oid);
            }
            self.exclude_stack.push(stk);
            current = Some(baselen);
        }
        self.basebuf.truncate(base.len());
    }

    /// Loads the exclude lists for the directory containing `pathname`, then
    /// scans all exclude lists to determine whether `pathname` is excluded.
    /// Returns the element which matched, or `None` for undecided.
    pub fn last_matching_pattern(
        &mut self,
        istate: &IndexState,
        pathname: &[u8],
        dtype: &mut u8,
    ) -> Option<Rc<PathPattern>> {
        let basename = pathname.iter().rposition(|&c| c == b'/').map_or(0, |i| i + 1);
        self.prep_exclude(istate, &pathname[..basename]);
        if self.pattern.is_some() {
            return self.pattern.clone();
        }
        self.last_matching_pattern_from_lists(istate, pathname, basename, dtype)
    }

    pub fn is_excluded(&mut self, istate: &IndexState, pathname: &[u8], dtype: &mut u8) -> bool {
        self.last_matching_pattern(istate, pathname, dtype).is_some_and(|p| p.flags & PATTERN_FLAG_NEGATIVE == 0)
    }

    fn add_name(&mut self, istate: &IndexState, pathname: &[u8]) {
        if istate.file_exists(pathname, the_repository().ignore_case()).is_none() {
            self.entries.push(pathname.to_vec());
        }
    }

    /// `dir_add_ignored()`; returns whether the path was added.
    pub fn add_ignored(&mut self, istate: &IndexState, pathname: &[u8]) -> bool {
        let other = istate.name_is_other(pathname);
        if other {
            self.ignored.push(pathname.to_vec());
        }
        other
    }
}

/// `prefix` is the length of the literal part of the pattern.
pub fn match_basename(basename: &[u8], pattern: &[u8], prefix: usize, flags: u32) -> bool {
    if prefix == pattern.len() {
        fspatheq(pattern, basename)
    } else if flags & PATTERN_FLAG_ENDSWITH != 0 {
        // "*literal" matching against "fooliteral"
        let literal = &pattern[1..];
        literal.len() <= basename.len() && fspatheq(literal, &basename[basename.len() - literal.len()..])
    } else {
        fnmatch_icase_mem(pattern, basename, 0)
    }
}

/// Matches with the pattern relative to the directory `base`, which has no
/// trailing slash.
pub fn match_pathname(pathname: &[u8], base: &[u8], mut pattern: &[u8], mut prefix: usize) -> bool {
    if let Some(rest) = pattern.strip_prefix(b"/") {
        pattern = rest;
        prefix -= 1;
    }
    if pathname.len() < base.len() + 1
        || (!base.is_empty() && pathname[base.len()] != b'/')
        || fspathncmp(pathname, base, base.len()).is_ne()
    {
        return false;
    }
    let mut name = if base.is_empty() { pathname } else { &pathname[base.len() + 1..] };

    if prefix > 0 {
        // If the non-wildcard part is longer than the remaining pathname,
        // surely it cannot match.
        if prefix > name.len() || fspathncmp(pattern, name, prefix).is_ne() {
            return false;
        }
        // If the whole pattern did not have a wildcard, then our prefix match
        // is all we need; we do not need to call wildmatch at all.
        if pattern.len() == prefix && name.len() == prefix {
            return true;
        }
        // Retain one character of the prefix, which lets wildmatch distinguish
        // the start of a directory component correctly.
        pattern = &pattern[prefix - 1..];
        name = &name[prefix - 1..];
    }
    fnmatch_icase_mem(pattern, name, WM_PATHNAME)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PatternMatch {
    Undecided,
    NotMatched,
    Matched,
    MatchedRecursive,
}

impl PatternList {
    /// `last_matching_pattern_from_list()`: the first match (i.e. the last on
    /// the list), if any, determines the fate. `dtype` is determined if it
    /// matters.
    fn last_matching_pattern(
        &self,
        pathname: &[u8],
        basename: usize,
        dtype: &mut u8,
        istate: &IndexState,
    ) -> Option<&Rc<PathPattern>> {
        self.patterns.iter().rev().find(|pattern| {
            if pattern.flags & PATTERN_FLAG_MUSTBEDIR != 0 {
                *dtype = resolve_dtype(*dtype, istate, pathname);
                if *dtype != libc::DT_DIR {
                    return false;
                }
            }
            if pattern.flags & PATTERN_FLAG_NODIR != 0 {
                return match_basename(&pathname[basename..], &pattern.pattern, pattern.nowildcardlen, pattern.flags);
            }
            let base = pattern.base.strip_suffix(b"/").unwrap_or(&pattern.base);
            match_pathname(pathname, base, &pattern.pattern, pattern.nowildcardlen)
        })
    }

    /// `path_matches_pattern_list()`; `basename` is the offset of the last
    /// component. `dtype` is not used in cone mode.
    pub fn path_matches(&self, pathname: &[u8], basename: usize, dtype: &mut u8, istate: &IndexState) -> PatternMatch {
        if !self.use_cone_patterns {
            return match self.last_matching_pattern(pathname, basename, dtype, istate) {
                None => PatternMatch::Undecided,
                Some(p) if p.flags & PATTERN_FLAG_NEGATIVE != 0 => PatternMatch::NotMatched,
                Some(_) => PatternMatch::Matched,
            };
        }
        if self.full_cone {
            return PatternMatch::Matched;
        }

        let mut parent_pathname = [b"/", pathname].concat();
        let slash_pos = parent_pathname.iter().rposition(|&c| c == b'/').expect("just added");
        // Directory entries are matched if and only if a file contained
        // immediately within them is matched, so create a fake file name.
        if slash_pos == parent_pathname.len() - 1 {
            parent_pathname.push(b'-');
        }

        if self.recursive_hashmap.contains(&parent_pathname) {
            return PatternMatch::MatchedRecursive;
        }
        // Include every file in root.
        if slash_pos == 0 {
            return PatternMatch::Matched;
        }
        if self.parent_hashmap.contains(&parent_pathname[..slash_pos]) {
            return PatternMatch::Matched;
        }
        if self.recursive_hashmap.contains_parent(pathname) {
            return PatternMatch::MatchedRecursive;
        }
        PatternMatch::NotMatched
    }
}

pub fn get_sparse_checkout_filename() -> Vec<u8> {
    repo_git_path(the_repository(), "info/sparse-checkout")
}

pub fn get_sparse_checkout_patterns() -> Option<PatternList> {
    let use_cone_patterns = the_repository().cfg().core_sparse_checkout_cone.get();
    let mut pl = PatternList { use_cone_patterns, ..PatternList::default() };
    pl.add_from_file(&get_sparse_checkout_filename(), b"", None, 0).then_some(pl)
}

/// `init_sparse_checkout_patterns()`; `None` if there are none to be applied.
pub fn sparse_checkout_patterns(istate: &IndexState) -> Option<Rc<PatternList>> {
    if !the_repository().cfg().apply_sparse_checkout.get() {
        return None;
    }
    if let Some(pl) = &*istate.sparse_checkout_patterns.borrow() {
        return Some(pl.clone());
    }
    let pl = Rc::new(get_sparse_checkout_patterns()?);
    *istate.sparse_checkout_patterns.borrow_mut() = Some(pl.clone());
    Some(pl)
}

fn path_in_sparse_checkout_1(path: &[u8], istate: &IndexState, require_cone_mode: bool) -> bool {
    // We default to accepting a path if the path is empty, there are no
    // patterns, or the patterns are of the wrong type.
    if path.is_empty() {
        return true;
    }
    let Some(pl) = sparse_checkout_patterns(istate).filter(|pl| !require_cone_mode || pl.use_cone_patterns) else {
        return true;
    };

    // If undecided, use the match from the parent dir (recursively), or fall
    // back to "not matched" at the topmost level. Cone mode always decides.
    let mut dtype = libc::DT_REG;
    let mut end = path.len();
    while end > 0 {
        let slash = path[..end - 1].iter().rposition(|&c| c == b'/').unwrap_or(0);
        let basename = if slash > 0 { slash + 1 } else { 0 };
        match pl.path_matches(&path[..end], basename, &mut dtype, istate) {
            PatternMatch::Undecided => {}
            m => return m != PatternMatch::NotMatched,
        }
        dtype = libc::DT_DIR;
        end = slash;
    }
    false
}

pub fn path_in_sparse_checkout(path: &[u8], istate: &IndexState) -> bool {
    path_in_sparse_checkout_1(path, istate, false)
}

pub fn path_in_cone_mode_sparse_checkout(path: &[u8], istate: &IndexState) -> bool {
    path_in_sparse_checkout_1(path, istate, true)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExistStatus {
    Nonexistent,
    Directory,
    Gitdir,
}

/// `dirname` has no trailing slash.
fn directory_exists_in_index(istate: &IndexState, dirname: &[u8]) -> ExistStatus {
    // Do not use the alphabetically sorted index to look up the directory name
    // if it is case insensitive; instead, use the directory hash.
    if the_repository().ignore_case() {
        if istate.dir_find(dirname).is_some() {
            return ExistStatus::Directory;
        }
        return match istate.file_exists(dirname, true) {
            Some(ce) if ce.is_gitlink() => ExistStatus::Gitdir,
            _ => ExistStatus::Nonexistent,
        };
    }

    // The index sorts alphabetically by entry name, which means that a gitlink
    // sorts as '\0' at the end, while a directory (which is defined not as an
    // entry, but as the files it contains) will sort with the '/' at the end.
    let start = istate.name_pos(dirname).unwrap_or_else(|pos| pos);
    for pos in start..istate.nr() {
        let ce = istate.ce(pos);
        let Some(rest) = ce.name().strip_prefix(dirname) else { break };
        match rest.first() {
            Some(b'/') => return ExistStatus::Directory,
            None if ce.is_gitlink() => return ExistStatus::Gitdir,
            Some(c) if *c > b'/' => break,
            _ => {}
        }
    }
    ExistStatus::Nonexistent
}

fn dir_match(istate: &IndexState, pathspec: &Pathspec, dirname: &[u8]) -> i32 {
    match_pathspec_with_flags(Some(istate), pathspec, dirname, dirname.len(), 0, None, DO_MATCH_LEADING_PATHSPEC)
}

/// Whether `dirname` is a nested repo by confirming that it is a nonbare
/// repository, and not an immediate parent of our gitdir, which could occur if
/// the git_dir or worktree location was manually configured by the user; see
/// t2205 testcases 1-3 for examples where this matters.
fn is_nested_repo(dirname: &[u8]) -> bool {
    is_nonbare_repository_dir(dirname) && realpath(&[dirname, b".git"].concat()) != realpath(the_repository().git_dir())
}

/// When we find a directory when traversing the filesystem, we have three
/// distinct cases:
///
///  - ignore it
///  - see it as a directory
///  - recurse into it
///
/// and which one we choose depends on a combination of existing git index
/// contents and the flags passed into the directory traversal routine.
///
/// Case 1: If we *already* have entries in the index under that directory
/// name, we always recurse into the directory to see all the files.
///
/// Case 2: If we *already* have that directory name as a gitlink, we always
/// continue to see it as a gitlink, regardless of whether there is an actual
/// git directory there or not (it might not be checked out as a subproject!)
///
/// Case 3: if we didn't have it in the index previously, we have a few
/// sub-cases:
///
///  (a) if DIR_SHOW_OTHER_DIRECTORIES flag is set, we show it as just a
///      directory, unless DIR_HIDE_EMPTY_DIRECTORIES is also true, in which
///      case we need to check if it contains any untracked and / or ignored
///      files.
///  (b) if it looks like a git directory and we don't have the
///      DIR_NO_GITLINKS flag, then we treat it as a gitlink, and show it as a
///      directory.
///  (c) otherwise, we recurse into it.
///
/// WARNING: From this function, you can return Recurse or you can call
/// read_directory_recursive() (or neither), but you CAN'T DO BOTH.
fn treat_directory(
    dir: &mut DirStruct,
    istate: &IndexState,
    untracked: Option<NodeId>,
    dirname: &[u8],
    baselen: usize,
    excluded: bool,
    pathspec: Option<&Pathspec>,
) -> PathTreatment {
    match directory_exists_in_index(istate, &dirname[..dirname.len() - 1]) {
        ExistStatus::Directory => return PathTreatment::Recurse,
        ExistStatus::Gitdir => return PathTreatment::None,
        ExistStatus::Nonexistent => {}
    }

    // We don't want to descend into paths that don't match the necessary
    // patterns. If excluded, then we know we matched the exclusion patterns so
    // as an optimization we can skip checking for matching patterns.
    let mut matches_how = 0;
    if let Some(pathspec) = pathspec.filter(|_| !excluded) {
        matches_how = dir_match(istate, pathspec, dirname);
        if matches_how == 0 {
            return PathTreatment::None;
        }
    }

    let flags = dir.flags;
    let has = |flag: u32| flags & flag != 0;
    if (has(DIR_SKIP_NESTED_GIT) || !has(DIR_NO_GITLINKS)) && is_nested_repo(dirname) {
        if has(DIR_SKIP_NESTED_GIT) {
            return PathTreatment::None;
        }
        if let Some(pathspec) = pathspec.filter(|_| matches_how == 0) {
            matches_how = dir_match(istate, pathspec, dirname);
            if matches_how == 0 {
                return PathTreatment::None;
            }
        }
        if matches_how == MATCHED_RECURSIVELY_LEADING_PATHSPEC {
            return PathTreatment::None;
        }
        return if excluded { PathTreatment::Excluded } else { PathTreatment::Untracked };
    }

    let ignored_matching = has(DIR_SHOW_IGNORED_TOO) && has(DIR_SHOW_IGNORED_TOO_MODE_MATCHING);
    if !has(DIR_SHOW_OTHER_DIRECTORIES) {
        if !excluded || !ignored_matching {
            return PathTreatment::Recurse;
        }
        // This is an excluded directory and we are showing ignored paths that
        // match an exclude pattern. Show it unless it is empty and we are not
        // showing empty directories.
        if !has(DIR_HIDE_EMPTY_DIRECTORIES)
            || read_directory_recursive(dir, istate, dirname, untracked, true, true, pathspec)
                == PathTreatment::Excluded
        {
            return PathTreatment::Excluded;
        }
        return PathTreatment::None;
    }

    // If we have a pathspec which could match something _below_ this directory
    // (e.g. when checking 'subdir/' having a pathspec like
    // 'subdir/some/deep/path/file' or 'subdir/widget-*.c'), then we need to
    // recurse.
    if matches_how == MATCHED_RECURSIVELY_LEADING_PATHSPEC {
        return PathTreatment::Recurse;
    }

    // Special cases for where this directory is excluded/ignored. If we're not
    // hiding empty directories, or want only what matches a pattern, there is
    // no need to recurse into it.
    if excluded && (!has(DIR_HIDE_EMPTY_DIRECTORIES) || ignored_matching) {
        return PathTreatment::Excluded;
    }

    // Otherwise, we only need to recurse into untracked directories to
    // determine if there are ignored entries below, or if the directory is
    // empty.
    if !excluded && !has(DIR_SHOW_IGNORED | DIR_SHOW_IGNORED_TOO | DIR_HIDE_EMPTY_DIRECTORIES) {
        return PathTreatment::Untracked;
    }

    // Even if we don't want to know all the paths under an untracked or ignored
    // directory, we may still need to go into the directory to determine if it
    // is empty (because with DIR_HIDE_EMPTY_DIRECTORIES, an empty directory
    // should be None instead of Excluded or Untracked).
    let check_only = has(DIR_HIDE_EMPTY_DIRECTORIES) && !has(DIR_SHOW_IGNORED_TOO);

    // However, there's another optimization possible as a subset of check_only,
    // based on the cases we have to consider:
    //   A) Directory matches no exclude patterns:
    //     * Directory is empty => None
    //     * Directory has an untracked file under it => Untracked
    //     * Directory has only ignored files under it => Excluded
    //   B) Directory matches an exclude pattern:
    //     * Directory is empty => None
    //     * Directory has an untracked file under it => Excluded
    //     * Directory has only ignored files under it => Excluded
    // In case A, we can exit as soon as we've found an untracked file but
    // otherwise have to walk all files. In case B, though, we can stop at the
    // first file we find under the directory.
    let stop_early = check_only && excluded;

    // If /every/ file within an untracked directory is ignored, then we want to
    // treat the directory as ignored (for e.g. status --porcelain), without
    // listing the individual ignored files underneath. To do so, we'll save the
    // current number of them, and pop all the ones added after it if it turns
    // out the entire directory is ignored. Also, when DIR_SHOW_IGNORED_TOO and
    // !DIR_KEEP_UNTRACKED_CONTENTS then we don't want to show untracked paths so
    // will need to pop all those off the last after we traverse.
    let old_ignored_nr = dir.ignored.len();
    let old_untracked_nr = dir.entries.len();

    // Actually recurse into dirname now, we'll fixup the state later.
    let untracked = dir.untracked.as_ref().and_then(|uc| uc.lookup(untracked, &dirname[baselen..]));
    let mut state = read_directory_recursive(dir, istate, dirname, untracked, check_only, stop_early, pathspec);

    // There are a variety of reasons we may need to fixup the state...
    if state == PathTreatment::Excluded {
        // All paths under dirname were ignored. With --ignored=matching, we
        // want the subpaths INSTEAD of the directory itself, and otherwise just
        // the directory.
        if ignored_matching {
            state = PathTreatment::None;
        } else {
            dir.ignored.truncate(old_ignored_nr);
        }
    }

    // We may need to ignore some of the untracked paths we found while
    // traversing subdirectories.
    if has(DIR_SHOW_IGNORED_TOO) && !has(DIR_KEEP_UNTRACKED_CONTENTS) {
        dir.entries.truncate(old_untracked_nr);
    }

    // If there is nothing under the current directory and we are not hiding
    // empty directories, then we need to report on the untracked or ignored
    // status of the directory itself.
    if state == PathTreatment::None && !has(DIR_HIDE_EMPTY_DIRECTORIES) {
        state = if excluded { PathTreatment::Excluded } else { PathTreatment::Untracked };
    }
    state
}

/// This is an inexact early pruning of any recursive directory reading - if the
/// path cannot possibly be in the pathspec, return true, and we'll skip it
/// early.
fn simplify_away(path: &[u8], pathspec: Option<&Pathspec>) -> bool {
    let Some(pathspec) = pathspec.filter(|ps| !ps.items.is_empty()) else { return false };
    pathspec.guard(PATHSPEC_ALL_MAGIC);
    !pathspec.items.iter().any(|item| item.eq_n(&item.match_, path, item.nowildcard_len.min(path.len())))
}

/// Whether an excluded path could contain something that matches a pathspec:
/// it is mentioned explicitly, or it is a directory prefix of some element.
fn exclude_matches_pathspec(path: &[u8], pathspec: Option<&Pathspec>) -> bool {
    let Some(pathspec) = pathspec.filter(|ps| !ps.items.is_empty()) else { return false };
    pathspec.guard(PATHSPEC_ALL_MAGIC);
    pathspec.items.iter().any(|item| {
        let len = item.nowildcard_len;
        (len == path.len() || (len > path.len() && item.match_[path.len()] == b'/'))
            && item.eq_n(&item.match_, path, path.len())
    })
}

fn get_index_dtype(istate: &IndexState, path: &[u8]) -> u8 {
    if let Some(ce) = istate.file_exists(path, false) {
        // Nobody actually cares about the difference between DT_LNK and DT_REG.
        let dtype = if ce.is_gitlink() { libc::DT_DIR } else { libc::DT_REG };
        return if ce.uptodate() { dtype } else { libc::DT_UNKNOWN };
    }

    // Try to look it up as a directory.
    let Err(start) = istate.name_pos(path) else { return libc::DT_UNKNOWN };
    for pos in start..istate.nr() {
        let ce = istate.ce(pos);
        let Some(rest) = ce.name().strip_prefix(path) else { break };
        match at(rest, 0).cmp(&b'/') {
            std::cmp::Ordering::Less => continue,
            std::cmp::Ordering::Equal if ce.uptodate() => return libc::DT_DIR,
            _ => break,
        }
    }
    libc::DT_UNKNOWN
}

fn mode_to_dtype(st: &Stat) -> u8 {
    match st.st_mode {
        m if s_isreg(m) => libc::DT_REG,
        m if s_isdir(m) => libc::DT_DIR,
        m if s_islnk(m) => libc::DT_LNK,
        _ => libc::DT_UNKNOWN,
    }
}

/// The type of an entry of the directory `path`, which ends with a slash. Falls
/// back on `[l]stat` results if unknown, or for a symlink to be followed.
pub fn get_dtype(e: &DirEntry, path: &[u8], follow_symlink: bool) -> u8 {
    if e.d_type != libc::DT_UNKNOWN && !(follow_symlink && e.d_type == libc::DT_LNK) {
        return e.d_type;
    }
    let path = [path, &e.name].concat();
    match if follow_symlink { stat(&path) } else { lstat(&path) } {
        None => e.d_type,
        Some(st) => match mode_to_dtype(&st) {
            libc::DT_UNKNOWN => e.d_type,
            dtype => dtype,
        },
    }
}

fn resolve_dtype(dtype: u8, istate: &IndexState, path: &[u8]) -> u8 {
    if dtype != libc::DT_UNKNOWN {
        return dtype;
    }
    match get_index_dtype(istate, path) {
        libc::DT_UNKNOWN => lstat(path).map_or(libc::DT_UNKNOWN, |st| mode_to_dtype(&st)),
        dtype => dtype,
    }
}

/// `struct cached_dir`: an open directory, or its contents from the untracked
/// cache.
#[derive(Default)]
struct CachedDir {
    fdir: Option<Dir>,
    untracked: Option<NodeId>,
    nr_files: usize,
    nr_dirs: usize,
    /// The current item, one of these three.
    d_name: Option<Vec<u8>>,
    file: Vec<u8>,
    ucd: Option<NodeId>,
    d_type: u8,
}

/// WARNING: From this function, you can return Recurse or you can call
/// read_directory_recursive() (or neither), but you CAN'T DO BOTH.
fn treat_path_fast(
    dir: &mut DirStruct,
    cdir: &CachedDir,
    istate: &IndexState,
    path: &mut Vec<u8>,
    baselen: usize,
    pathspec: Option<&Pathspec>,
) -> PathTreatment {
    path.truncate(baselen);
    let Some(ucd) = cdir.ucd else {
        path.extend_from_slice(&cdir.file);
        return PathTreatment::Untracked;
    };
    let uc = dir.untracked.clone().expect("reading from the cache");
    let check_only = uc.with(ucd, |d| {
        path.extend_from_slice(&d.name);
        d.check_only
    });
    // treat_path() does this before it calls treat_directory()
    strbuf::complete(path, b'/');
    if check_only {
        // check_only is set as a result of treat_directory() getting to its
        // bottom. Verify again the same set of directories with check_only set.
        return read_directory_recursive(dir, istate, path, Some(ucd), true, false, pathspec);
    }
    // We get Recurse in the first run when directory_exists_in_index() returns
    // Nonexistent. We are sure that new changes in the index does not impact
    // the outcome. Return now.
    PathTreatment::Recurse
}

fn treat_path(
    dir: &mut DirStruct,
    untracked: Option<NodeId>,
    cdir: &CachedDir,
    istate: &IndexState,
    path: &mut Vec<u8>,
    baselen: usize,
    pathspec: Option<&Pathspec>,
) -> PathTreatment {
    let Some(d_name) = &cdir.d_name else {
        return treat_path_fast(dir, cdir, istate, path, baselen, pathspec);
    };
    if is_dot_or_dotdot(d_name) || fspathcmp(d_name, b".git").is_eq() {
        return PathTreatment::None;
    }
    path.truncate(baselen);
    path.extend_from_slice(d_name);
    if simplify_away(path, pathspec) {
        return PathTreatment::None;
    }

    let mut dtype = resolve_dtype(cdir.d_type, istate, path);

    // Always exclude indexed files.
    let has_path_in_index = istate.file_exists(path, the_repository().ignore_case()).is_some();
    if dtype != libc::DT_DIR && has_path_in_index {
        return PathTreatment::None;
    }

    // When we are looking at a directory P in the working tree, there are three
    // cases:
    //
    // (1) P exists in the index. Everything inside the directory P in the
    // working tree needs to go when P is checked out from the index.
    //
    // (2) P does not exist in the index, but there is P/Q in the index. We know
    // P will stay a directory when we check out the contents of the index, but
    // we do not know yet if there is a directory P/Q in the working tree to be
    // killed, so we need to recurse.
    //
    // (3) P does not exist in the index, and there is no P/Q in the index to
    // require P to be a directory, either. Only in this case, we know that
    // everything inside P will not be killed without recursing.
    if dir.flags & DIR_COLLECT_KILLED_ONLY != 0
        && dtype == libc::DT_DIR
        && !has_path_in_index
        && directory_exists_in_index(istate, path) == ExistStatus::Nonexistent
    {
        return PathTreatment::None;
    }

    let excluded = dir.is_excluded(istate, path, &mut dtype);

    // Excluded? If we don't explicitly want to show ignored files, ignore it.
    if excluded && dir.flags & (DIR_SHOW_IGNORED | DIR_SHOW_IGNORED_TOO) == 0 {
        return PathTreatment::Excluded;
    }

    match dtype {
        // WARNING: Do not ignore/amend the return value from treat_directory(),
        // and especially do not change it to return Recurse as that can cause
        // exponential slowdown. Instead, modify treat_directory() to return the
        // right value.
        libc::DT_DIR => {
            path.push(b'/');
            treat_directory(dir, istate, untracked, path, baselen, excluded, pathspec)
        }
        libc::DT_REG | libc::DT_LNK => {
            if pathspec.is_some_and(|ps| match_pathspec(Some(istate), ps, path, 0, None, false) == 0) {
                PathTreatment::None
            } else if excluded {
                PathTreatment::Excluded
            } else {
                PathTreatment::Untracked
            }
        }
        _ => PathTreatment::None,
    }
}

fn path_or_dot(path: &[u8]) -> &[u8] {
    if path.is_empty() { b"." } else { path }
}

/// Whether the cached contents of the directory `untracked` can be used.
fn valid_cached_dir(
    dir: &mut DirStruct,
    untracked: Option<NodeId>,
    istate: &IndexState,
    path: &[u8],
    check_only: bool,
) -> bool {
    let (Some(untracked), Some(uc)) = (untracked, dir.untracked.clone()) else { return false };

    // With fsmonitor, we can trust the untracked cache's valid field.
    istate.refresh_fsmonitor();
    let valid = uc.with(untracked, |d| d.valid);
    if !(uc.use_fsmonitor.get() && valid) {
        let Some(st) = lstat(path_or_dot(path)) else {
            uc.with_mut(untracked, |d| d.stat_data = StatData::default());
            return false;
        };
        let stat_data = uc.with(untracked, |d| d.stat_data);
        if !valid || istate.match_stat_data_racy(&stat_data, &st) != 0 {
            uc.with_mut(untracked, |d| d.stat_data = StatData::new(&st));
            return false;
        }
    }
    if uc.with(untracked, |d| d.check_only) != check_only {
        return false;
    }

    // prep_exclude will be called eventually on this directory, but it's called
    // much later in last_matching_pattern(). We need it now to determine the
    // validity of the cache for this path. The next calls will be nearly no-op,
    // the way prep_exclude() is designed.
    let mut base = path.to_vec();
    if !base.is_empty() {
        strbuf::complete(&mut base, b'/');
    }
    dir.prep_exclude(istate, &base);

    // Hopefully prep_exclude() haven't invalidated this entry...
    uc.with(untracked, |d| d.valid)
}

impl CachedDir {
    /// `open_cached_dir()`
    fn open(
        dir: &mut DirStruct,
        untracked: Option<NodeId>,
        istate: &IndexState,
        path: &[u8],
        check_only: bool,
    ) -> Option<CachedDir> {
        let mut cdir = CachedDir { untracked, ..CachedDir::default() };
        if valid_cached_dir(dir, untracked, istate, path, check_only) {
            return Some(cdir);
        }
        let c_path = path_or_dot(path);
        cdir.fdir = read_dir(c_path);
        if cdir.fdir.is_none() {
            warning_errno!("could not open directory '{}'", b(c_path));
        }
        if let (Some(uc), Some(untracked)) = (&dir.untracked, untracked) {
            uc.invalidate_directory(untracked);
            uc.count_opened();
        }
        cdir.fdir.is_some().then_some(cdir)
    }

    /// `read_cached_dir()`; false at the end.
    fn read(&mut self, uc: Option<&UntrackedCache>) -> bool {
        if let Some(fdir) = &mut self.fdir {
            let de = fdir.next();
            self.d_type = de.as_ref().map_or(libc::DT_UNKNOWN, |de| de.d_type);
            self.d_name = de.map(|de| crate::precompose_utf8::precompose_entry_name(de.name));
            return self.d_name.is_some();
        }
        let (Some(uc), Some(untracked)) = (uc, self.untracked) else { return false };
        self.ucd = uc.next_recurse_dir(untracked, &mut self.nr_dirs);
        if self.ucd.is_some() {
            return true;
        }
        let file = uc.with(untracked, |d| d.untracked.get(self.nr_files).cloned());
        self.nr_files += 1;
        let more = file.is_some();
        self.file = file.unwrap_or_default();
        more
    }
}

fn add_path_to_appropriate_result_list(
    dir: &mut DirStruct,
    untracked: Option<NodeId>,
    cdir: &CachedDir,
    istate: &IndexState,
    path: &[u8],
    baselen: usize,
    pathspec: Option<&Pathspec>,
    state: PathTreatment,
) {
    match state {
        PathTreatment::Excluded => {
            if dir.flags & DIR_SHOW_IGNORED != 0 {
                dir.add_name(istate, path);
            } else if dir.flags & DIR_SHOW_IGNORED_TOO != 0
                || (dir.flags & DIR_COLLECT_IGNORED != 0 && exclude_matches_pathspec(path, pathspec))
            {
                dir.add_ignored(istate, path);
            }
        }
        PathTreatment::Untracked if dir.flags & DIR_SHOW_IGNORED == 0 => {
            dir.add_name(istate, path);
            if cdir.fdir.is_some() {
                add_untracked(dir, untracked, &path[baselen..]);
            }
        }
        _ => {}
    }
}

fn add_untracked(dir: &DirStruct, untracked: Option<NodeId>, name: &[u8]) {
    if let (Some(uc), Some(untracked)) = (&dir.untracked, untracked) {
        uc.with_mut(untracked, |d| d.untracked.push(name.to_vec()));
    }
}

/// Read a directory tree. We currently ignore anything but directories, regular
/// files and symlinks. That's because git doesn't handle them at all yet. Maybe
/// that will change some day.
///
/// Also, we ignore the name ".git" (even if it is not a directory). That likely
/// will not change.
///
/// If `stop_at_first_file` is specified, Excluded is returned to signal that a
/// file was found. This is the least significant value that indicates that a
/// file was encountered that does not depend on the order of whether an
/// untracked or excluded path was encountered first.
///
/// Returns the most significant value encountered in the scan.
///
/// WARNING: Do NOT recurse unless Recurse is returned from treat_path().
/// Recursing on any other return value can result in exponential slowdown.
fn read_directory_recursive(
    dir: &mut DirStruct,
    istate: &IndexState,
    base: &[u8],
    untracked: Option<NodeId>,
    check_only: bool,
    stop_at_first_file: bool,
    pathspec: Option<&Pathspec>,
) -> PathTreatment {
    let mut dir_state = PathTreatment::None;
    let mut path = base.to_vec();
    let baselen = base.len();

    let Some(mut cdir) = CachedDir::open(dir, untracked, istate, &path, check_only) else { return dir_state };
    dir.visited_directories += 1;
    if let (Some(uc), Some(ud)) = (&dir.untracked, untracked) {
        uc.with_mut(ud, |d| d.check_only = check_only);
    }

    while cdir.read(dir.untracked.as_deref()) {
        // Check how the file or directory should be treated.
        let mut state = treat_path(dir, untracked, &cdir, istate, &mut path, baselen, pathspec);
        dir.visited_paths += 1;
        dir_state = dir_state.max(state);

        // Recurse into subdir if instructed by treat_path.
        if state == PathTreatment::Recurse {
            let ud = dir.untracked.as_ref().and_then(|uc| uc.lookup(untracked, &path[baselen..]));
            let subdir_state =
                read_directory_recursive(dir, istate, &path, ud, check_only, stop_at_first_file, pathspec);
            dir_state = dir_state.max(subdir_state);

            // Do NOT special case dirs.
            if pathspec.is_some_and(|ps| match_pathspec(Some(istate), ps, &path, 0, None, false) == 0) {
                state = PathTreatment::None;
            }
        }

        if check_only {
            // Signal that a file was found with a consistent value, regardless
            // of whether an ignored or excluded file happened to be encountered
            // first. An ancestor directory has matched an exclude pattern, so
            // any found files will be excluded.
            if stop_at_first_file && dir_state >= PathTreatment::Excluded {
                dir_state = PathTreatment::Excluded;
                break;
            }
            // Abort early if maximum state has been reached.
            if dir_state == PathTreatment::Untracked {
                if cdir.fdir.is_some() {
                    add_untracked(dir, untracked, &path[baselen..]);
                }
                break;
            }
            continue;
        }
        add_path_to_appropriate_result_list(dir, untracked, &cdir, istate, &path, baselen, pathspec, state);
    }

    // We have gone through this directory; mark it valid.
    if let (Some(uc), Some(ud)) = (&dir.untracked, untracked) {
        uc.with_mut(ud, |d| {
            d.valid = true;
            d.recurse = true;
        });
    }
    dir_state
}

/// `check_dir_entry_contains()`: whether `out` strictly contains `in_`.
pub fn check_dir_entry_contains(out: &[u8], in_: &[u8]) -> bool {
    out.len() < in_.len() && out.last() == Some(&b'/') && in_.starts_with(out)
}

fn treat_leading_path(dir: &mut DirStruct, istate: &IndexState, path: &[u8], pathspec: Option<&Pathspec>) -> bool {
    // For each directory component of path, we are going to check whether that
    // path is relevant given the pathspec. For example, if path is
    //    foo/bar/baz/
    // then we will ask treat_path() whether we should go into foo, then whether
    // we should go into bar, then whether baz is relevant. Checking each is
    // important because e.g. if path is
    //    .git/info/
    // then we need to check .git to know we shouldn't traverse it.
    // If the return from treat_path() is:
    //    * None, for any path, we return false.
    //    * Recurse, for all path components, we return true
    //    * <anything else> for some intermediate component, we make sure to add
    //        that path to the relevant list but return false signifying that we
    //        shouldn't recurse into it.
    let mut path = path;
    while let Some(rest) = path.strip_suffix(b"/") {
        path = rest;
    }
    if path.is_empty() {
        return true;
    }

    let mut cdir = CachedDir { d_type: libc::DT_DIR, ..CachedDir::default() };
    let mut state = PathTreatment::None;
    let mut sb;
    let mut baselen = 0;
    loop {
        let prevlen = baselen + usize::from(baselen > 0);
        baselen = path[prevlen..].iter().position(|&c| c == b'/').map_or(path.len(), |i| prevlen + i);
        sb = path[..baselen].to_vec();
        if !is_directory(&sb) {
            break;
        }
        sb.truncate(prevlen);
        cdir.d_name = Some(path[prevlen..baselen].to_vec());
        state = treat_path(dir, None, &cdir, istate, &mut sb, prevlen, pathspec);
        if state != PathTreatment::Recurse || path.len() <= baselen {
            break;
        }
    }
    add_path_to_appropriate_result_list(dir, None, &cdir, istate, &sb, baselen, pathspec, state);
    state == PathTreatment::Recurse
}

fn emit_traversal_statistics(dir: &DirStruct, repo: &Repository, path: &[u8]) {
    if !trace2::is_enabled() {
        return;
    }
    trace2::data_string("read_directory", Some(repo), "path", path);
    let data = |key, value| trace2::data_intmax("read_directory", Some(repo), key, value);
    data("directories-visited", dir.visited_directories as i64);
    data("paths-visited", dir.visited_paths as i64);
    let Some(uc) = &dir.untracked else { return };
    data("node-creation", uc.dir_created.get().into());
    data("gitignore-invalidation", uc.gitignore_invalidated.get().into());
    data("directory-invalidation", uc.dir_invalidated.get().into());
    data("opendir", uc.dir_opened.get().into());
}

/// Fills `dir.entries` and `dir.ignored` with what is below `path`, which is
/// empty or ends with a slash; returns the number of the former.
pub fn read_directory(dir: &mut DirStruct, istate: &IndexState, path: &[u8], pathspec: Option<&Pathspec>) -> usize {
    trace2::region_enter("dir", "read_directory", Some(istate.repo));
    dir.visited_paths = 0;
    dir.visited_directories = 0;
    if has_symlink_leading_path(path) {
        trace2::region_leave("dir", "read_directory", Some(istate.repo));
        return dir.entries.len();
    }

    let untracked = validate_untracked_cache(dir, path.len(), pathspec, istate);
    if untracked.is_none() {
        // Make sure untracked cache code path is disabled, e.g.
        // prep_exclude().
        dir.untracked = None;
    }
    if path.is_empty() || treat_leading_path(dir, istate, path, pathspec) {
        read_directory_recursive(dir, istate, path, untracked, false, false, pathspec);
    }
    dir.entries.sort();
    dir.ignored.sort();
    emit_traversal_statistics(dir, istate.repo, path);
    trace2::region_leave("dir", "read_directory", Some(istate.repo));
    finish_untracked_cache(dir, istate);
    dir.entries.len()
}

/// Given two normalized paths, the offset in `subdir` at which the path
/// relative to `dir` starts, or `None` if it lies outside.
pub fn dir_inside_of(subdir: &[u8], dir: &[u8]) -> Option<usize> {
    let n = subdir.iter().zip(dir).take_while(|(a, b)| fspatheq(&[**a], &[**b])).count();
    let (rest_sub, rest_dir) = (&subdir[n..], &dir[n..]);
    // hel[p]/me vs hel[l]/yeah
    if !rest_dir.is_empty() {
        return None;
    }
    let Some(&next) = rest_sub.first() else { return Some(n) };
    // foo/[b]ar vs foo/[]
    if n > 0 && is_dir_sep(dir[n - 1]) {
        return is_dir_sep(subdir[n - 1]).then_some(n);
    }
    // foo[/]bar vs foo[]
    is_dir_sep(next).then_some(n + 1)
}

pub fn is_inside_dir(dir: &[u8]) -> bool {
    dir_inside_of(&xgetcwd(), dir).is_some()
}

pub fn is_empty_dir(path: &[u8]) -> bool {
    read_dir(path).is_some_and(|mut dir| dir.next().is_none())
}

/// Retrieve the "humanish" basename of the given Git URL.
///
/// For example:
/// ```text
/// /path/to/repo.git => "repo"
/// host.xz:foo/.git => "foo"
/// http://example.com/user/bar.baz => "bar.baz"
/// ```
pub fn git_url_basename(repo: &[u8], is_bundle: bool, is_bare: bool) -> Vec<u8> {
    // Skip scheme.
    let mut s = repo.windows(3).position(|w| w == b"://").map_or(repo, |i| &repo[i + 3..]);

    // Skip authentication data. The stripping does happen greedily, such that
    // we strip up to the last '@' inside the host part.
    let host = s.iter().position(|&c| is_dir_sep(c)).unwrap_or(s.len());
    if let Some(at) = s[..host].iter().rposition(|&c| c == b'@') {
        s = &s[at + 1..];
    }

    // Strip trailing spaces, slashes and /.git
    while let Some((&c, rest)) = s.split_last()
        && (is_dir_sep(c) || isspace(c))
    {
        s = rest;
    }
    if s.len() > 5 && s.ends_with(b"/.git") {
        s = &s[..s.len() - 5];
        while let Some((&c, rest)) = s.split_last()
            && is_dir_sep(c)
        {
            s = rest;
        }
    }

    // Strip trailing port number if we've got only a hostname (that is, there
    // is no dir separator but a colon). This check is required such that we do
    // not strip URI's like '/foo/bar:2222.git', which should result in a dir
    // '2222' being guessed due to backwards compatibility.
    if !s.contains(&b'/') {
        let digits = s.iter().rev().take_while(|&&c| isdigit(c)).count();
        if let Some(rest) = s[..s.len() - digits].strip_suffix(b":") {
            s = rest;
        }
    }

    // Find last component. To remain backwards compatible we also regard colons
    // as path separators, such that cloning a repository 'foo:bar.git' would
    // result in a directory 'bar' being guessed.
    let start = s.iter().rposition(|&c| is_dir_sep(c) || c == b':').map_or(0, |i| i + 1);
    s = &s[start..];

    // Strip .{bundle,git}.
    s = s.strip_suffix(if is_bundle { &b".bundle"[..] } else { b".git" }).unwrap_or(s);
    if s.is_empty() || s == b"/" {
        die!("No directory name could be guessed.\nPlease specify a directory on the command line");
    }
    let mut dir = s.to_vec();
    if is_bare {
        dir.extend_from_slice(b".git");
    }

    // Replace sequences of 'control' characters and whitespace with one ascii
    // space, remove leading and trailing spaces.
    let mut out = Vec::with_capacity(dir.len());
    let mut prev_space = true; // Strip leading whitespace.
    for mut ch in dir {
        if ch < b' ' {
            ch = b' ';
        }
        if isspace(ch) && prev_space {
            continue;
        }
        prev_space = isspace(ch);
        out.push(ch);
    }
    if !out.is_empty() && prev_space {
        out.pop();
    }
    out
}

pub fn strip_dir_trailing_slashes(dir: &mut Vec<u8>) {
    while dir.len() > 1 && is_dir_sep(dir[dir.len() - 1]) {
        dir.pop();
    }
}

/// Remove only empty directories.
pub const REMOVE_DIR_EMPTY_ONLY: u32 = 1;
/// Leave any .git directories alone.
pub const REMOVE_DIR_KEEP_NESTED_GIT: u32 = 2;
/// Remove the contents only.
pub const REMOVE_DIR_KEEP_TOPLEVEL: u32 = 4;
/// Remove the original working directory of the process, too.
pub const REMOVE_DIR_PURGE_ORIGINAL_CWD: u32 = 8;

fn is_original_cwd(path: &[u8]) -> bool {
    original_cwd().is_some_and(|cwd| cwd == path)
}

fn remove_dir_recurse(path: &mut Vec<u8>, mut flag: u32, kept_up: Option<&mut bool>) -> i32 {
    let keep_toplevel = flag & REMOVE_DIR_KEEP_TOPLEVEL != 0;
    if flag & REMOVE_DIR_KEEP_NESTED_GIT != 0 && repo_resolve_gitlink_ref(the_repository(), path, b"HEAD").is_some() {
        // Do not descend and nuke a nested git work tree.
        if let Some(kept_up) = kept_up {
            *kept_up = true;
        }
        return 0;
    }

    flag &= !REMOVE_DIR_KEEP_TOPLEVEL;
    let Some(dir) = read_worktree_dir(path) else {
        return match errno() {
            libc::ENOENT if !keep_toplevel => 0,
            // An empty dir could be removable even if it is unreadable.
            libc::EACCES if !keep_toplevel => rmdir(path),
            _ => -1,
        };
    };
    let original_len = path.len();
    strbuf::complete(path, b'/');
    let len = path.len();
    let mut kept_down = false;
    let mut ret = 0;
    for e in dir {
        path.truncate(len);
        path.extend_from_slice(&e.name);
        let removed = match lstat(path) {
            // The file disappeared, which is what we wanted anyway.
            None => errno() == libc::ENOENT,
            Some(st) if s_isdir(st.st_mode) => remove_dir_recurse(path, flag, Some(&mut kept_down)) == 0,
            Some(_) => flag & REMOVE_DIR_EMPTY_ONLY == 0 && (unlink(path) == 0 || errno() == libc::ENOENT),
        };
        if !removed {
            // Path too long, stat fails, or non-directory still exists.
            ret = -1;
            break;
        }
    }
    path.truncate(original_len);

    if ret == 0 && !keep_toplevel && !kept_down {
        if flag & REMOVE_DIR_PURGE_ORIGINAL_CWD == 0 && is_original_cwd(path) {
            return -1; // Do not remove current working directory.
        }
        return if rmdir(path) == 0 || errno() == libc::ENOENT { 0 } else { -1 };
    }
    if let Some(kept_up) = kept_up {
        // Report the uplevel that it is not an error that we did not rmdir()
        // our directory.
        *kept_up = ret == 0;
    }
    ret
}

/// Remove path and its contents, recursively. `flag` is a combination of the
/// `REMOVE_DIR_*` constants. Returns 0 on success, -1 on error; in the latter
/// case, part of the contents may be gone.
pub fn remove_dir_recursively(path: &[u8], flag: u32) -> i32 {
    remove_dir_recurse(&mut path.to_vec(), flag, None)
}

/// Removes a file, and its parent directories if they become empty.
pub fn remove_path(name: &[u8]) -> i32 {
    if unlink(name) != 0 && !is_missing_file_error(errno()) {
        return -1;
    }
    let mut dirs = name;
    while let Some(slash) = dirs.iter().rposition(|&c| c == b'/') {
        dirs = &dirs[..slash];
        if is_original_cwd(dirs) || rmdir(dirs) != 0 {
            break;
        }
    }
    0
}

/// Points the .git file of a work tree and core.worktree of its repository at
/// each other.
pub fn connect_work_tree_and_git_dir(work_tree: &[u8], git_dir: &[u8], recurse_into_nested: bool) {
    let repo = the_repository();
    // Prepare .git file and config file.
    let gitfile = [work_tree, b"/.git"].concat();
    let cfg = [git_dir, b"/config"].concat();
    for file in [&gitfile, &cfg] {
        if safe_create_leading_directories(Some(repo), file).is_err() {
            die!("could not create directories for {}", b(file));
        }
    }
    let git_dir = realpath(git_dir);
    let work_tree = realpath(work_tree);

    // Write .git file.
    write_file_buf(&gitfile, &xstrfmt!("gitdir: {}\n", b(&relative_path(&git_dir, Some(&work_tree)))));
    // Update core.worktree setting.
    let value = relative_path(&work_tree, Some(&git_dir));
    crate::config::repo_config_set_in_file(repo, &cfg, b"core.worktree", Some(&value));

    if recurse_into_nested {
        connect_wt_gitdir_in_nested(&work_tree, &git_dir);
    }
}

fn connect_wt_gitdir_in_nested(sub_worktree: &[u8], sub_gitdir: &[u8]) {
    // If the submodule has no working tree, we can ignore it.
    let Some(subrepo) = crate::repository::Repository::open(sub_gitdir, Some(sub_worktree)) else { return };
    subrepo.read_index();
    let index = subrepo.index();
    // TODO: audit for interaction with sparse-index.
    index.ensure_full_index();
    let mut paths: Vec<Vec<u8>> =
        index.entries().iter().filter(|ce| ce.is_gitlink()).map(|ce| ce.name().to_vec()).collect();
    // Skip entries with the same name in different stages
    // to make sure an entry is returned only once.
    paths.dedup();
    for path in paths {
        let Some(sub) = submodule_from_path(subrepo, None, &path) else { continue };
        if !is_submodule_active(subrepo, &path) {
            // .gitmodules broken or inactive sub
            continue;
        }
        let sub_wt = [sub_worktree, b"/", sub.path()].concat();
        connect_work_tree_and_git_dir(&sub_wt, &submodule_name_to_gitdir(subrepo, &sub.name), true);
    }
    subrepo.clear();
}

/// Migrate the git directory of the given path from `old_git_dir` to
/// `new_git_dir`.
pub fn relocate_gitdir(path: &[u8], old_git_dir: &[u8], new_git_dir: &[u8]) {
    if rename(old_git_dir, new_git_dir) < 0 {
        die_errno!("could not migrate git directory from '{}' to '{}'", b(old_git_dir), b(new_git_dir));
    }
    connect_work_tree_and_git_dir(path, new_git_dir, false);
}

/// Either kind of slash, as `is_xplatform_dir_sep()`.
fn starts_with_dots(path: &[u8], dots: &[u8], xplatform: bool) -> bool {
    let c = path.strip_prefix(dots).map_or(0, |rest| at(rest, 0));
    if xplatform { c == b'/' || c == b'\\' } else { is_dir_sep(c) }
}

pub fn starts_with_dot_slash_native(path: &[u8]) -> bool {
    starts_with_dots(path, b".", false)
}

pub fn starts_with_dot_dot_slash_native(path: &[u8]) -> bool {
    starts_with_dots(path, b"..", false)
}

/// Independent of the platform.
pub fn starts_with_dot_slash(path: &[u8]) -> bool {
    starts_with_dots(path, b".", true)
}

/// Independent of the platform.
pub fn starts_with_dot_dot_slash(path: &[u8]) -> bool {
    starts_with_dots(path, b"..", true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inside_of() {
        assert_eq!(dir_inside_of(b"/a/b", b"/a"), Some(3));
        assert_eq!(dir_inside_of(b"/a/b", b"/a/"), Some(3));
        assert_eq!(dir_inside_of(b"/a/b", b"/"), Some(1));
        assert_eq!(dir_inside_of(b"/a", b"/a"), Some(2));
        assert_eq!(dir_inside_of(b"/ab", b"/a"), None);
        assert_eq!(dir_inside_of(b"/a", b"/a/b"), None);
    }

    #[test]
    fn within_depth_table() {
        for (path, expect) in [
            ("", [true, true, true, false]),
            ("file", [true, true, true, false]),
            ("a", [true, true, true, false]),
            ("a/file", [false, true, false, false]),
            ("a/b", [false, true, false, false]),
            ("a/b/file", [false, false, false, false]),
        ] {
            let limits = [(0, 0), (0, 1), (1, 1), (1, 0)];
            assert_eq!(limits.map(|(depth, max)| within_depth(path.as_bytes(), depth, max)), expect, "{path}");
        }
    }

    #[test]
    fn common_prefix_skips_excluded_pathspec_items() {
        let item = |path: &str, magic| PathspecItem {
            match_: path.into(),
            magic,
            nowildcard_len: path.len(),
            ..PathspecItem::default()
        };
        let items = vec![item("unrelated/path", PATHSPEC_EXCLUDE), item("foo/bar", 0), item("foo/baz", 0)];
        let pathspec = Pathspec { items, magic: PATHSPEC_EXCLUDE, ..Pathspec::default() };
        assert_eq!(common_prefix(&pathspec), Some(&b"foo/"[..]));
    }
}
