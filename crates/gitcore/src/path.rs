//! Path manipulation. Ported from path.c.

use crate::abspath::{is_absolute_path, is_dir_sep, offset_1st_component, realpath_forgiving};
use crate::ctype::isdigit;
use crate::lockfile::LOCK_SUFFIX;
use crate::repository::Repository;
use crate::strbuf;
use crate::usage::{b, errno, set_errno};
use crate::wrapper::*;
use std::borrow::Cow;

/// `cleanup_path()`: drops a leading `./` and the slashes after it.
pub fn cleanup_path(path: &mut Vec<u8>) {
    if path.starts_with(b"./") {
        let n = 1 + path[1..].iter().take_while(|&&c| c == b'/').count();
        path.drain(..n);
    }
}

/// `mkpathdup(fmt, ...)`.
#[macro_export]
macro_rules! mkpath {
    ($($a:tt)*) => {{
        let mut p = $crate::xstrfmt!($($a)*);
        $crate::path::cleanup_path(&mut p);
        p
    }};
}

/// Whether `buf` is `dir` or lies below it; `dir` has no trailing slash.
pub fn dir_prefix(buf: &[u8], dir: &[u8]) -> bool {
    buf.strip_prefix(dir).is_some_and(|rest| rest.first().is_none_or(|&c| is_dir_sep(c)))
}

fn at(s: &[u8], i: usize) -> u8 {
    s.get(i).copied().unwrap_or(0)
}

/// `relative_path()`: gives `path` as relative to `prefix`.
pub fn relative_path<'a>(path: &'a [u8], prefix: Option<&[u8]>) -> Cow<'a, [u8]> {
    let prefix = prefix.unwrap_or(b"");
    if path.is_empty() {
        return Cow::Borrowed(b"./");
    }
    if prefix.is_empty() || is_absolute_path(path) != is_absolute_path(prefix) {
        return Cow::Borrowed(path);
    }
    let sep = |s: &[u8], i: usize| is_dir_sep(at(s, i));
    let (mut i, mut j, mut prefix_off, mut in_off) = (0, 0, 0, 0);
    while i < prefix.len() && j < path.len() && prefix[i] == path[j] {
        if sep(prefix, i) {
            while sep(prefix, i) {
                i += 1;
            }
            while sep(path, j) {
                j += 1;
            }
            prefix_off = i;
            in_off = j;
        } else {
            i += 1;
            j += 1;
        }
    }
    if i >= prefix.len() && prefix_off < prefix.len() {
        if j >= path.len() {
            // path="/a/b", prefix="/a/b"
            in_off = path.len();
        } else if sep(path, j) {
            // path="/a/b/c", prefix="/a/b"
            while sep(path, j) {
                j += 1;
            }
            in_off = j;
        } else {
            // path="/a/bbb/c", prefix="/a/b"
            i = prefix_off;
        }
    } else if j >= path.len() && in_off < path.len() && sep(prefix, i) {
        // path="/a/b", prefix="/a/b/c/"
        while sep(prefix, i) {
            i += 1;
        }
        in_off = path.len();
    }
    let rest = &path[in_off..];
    if i >= prefix.len() {
        return Cow::Borrowed(if rest.is_empty() { b"./" } else { rest });
    }
    let mut out = Vec::new();
    while i < prefix.len() {
        if sep(prefix, i) {
            out.extend_from_slice(b"../");
            while sep(prefix, i) {
                i += 1;
            }
            continue;
        }
        i += 1;
    }
    if prefix.last() != Some(&b'/') {
        out.extend_from_slice(b"../");
    }
    out.extend_from_slice(rest);
    Cow::Owned(out)
}

/// `remove_leading_path()`: a simpler relative path that never goes up.
pub fn remove_leading_path(path: &[u8], prefix: Option<&[u8]>) -> Vec<u8> {
    let Some(prefix) = prefix.filter(|p| !p.is_empty()) else { return path.to_vec() };
    let (mut i, mut j) = (0, 0);
    while i < prefix.len() {
        if is_dir_sep(prefix[i]) {
            if !is_dir_sep(at(path, j)) {
                return path.to_vec();
            }
            while is_dir_sep(at(prefix, i)) {
                i += 1;
            }
            while is_dir_sep(at(path, j)) {
                j += 1;
            }
            continue;
        } else if at(path, j) != prefix[i] {
            return path.to_vec();
        }
        i += 1;
        j += 1;
    }
    if j < path.len() && !is_dir_sep(prefix[i - 1]) && !is_dir_sep(path[j]) {
        return path.to_vec();
    }
    while is_dir_sep(at(path, j)) {
        j += 1;
    }
    if j == path.len() { b".".to_vec() } else { path[j..].to_vec() }
}

/// `normalize_path_copy_len()` with the same source and destination: purely
/// textual normalization. `false` if a `..` would climb above the start, with
/// the path as far as it was overwritten. `prefix_len` shrinks when `..` eats
/// into the already normalized prefix.
fn normalize_path_copy_len(path: &mut Vec<u8>, mut prefix_len: Option<&mut usize>) -> bool {
    let skip = |path: &[u8], mut i: usize| {
        while is_dir_sep(at(path, i)) {
            i += 1;
        }
        i
    };
    let root = offset_1st_component(path);
    // The bytes before `dst` are written; it never passes `i`, where they are read.
    let mut dst = root;
    let mut i = skip(path, root);
    loop {
        let mut up_one = false;
        if at(path, i) == b'.' {
            if i + 1 >= path.len() {
                i += 1;
            } else if is_dir_sep(path[i + 1]) {
                i = skip(path, i + 2);
                continue;
            } else if path[i + 1] == b'.' {
                if i + 2 >= path.len() {
                    i += 2;
                    up_one = true;
                } else if is_dir_sep(path[i + 2]) {
                    i = skip(path, i + 3);
                    up_one = true;
                }
            }
        }
        if !up_one {
            while i < path.len() && !is_dir_sep(path[i]) {
                path[dst] = path[i];
                dst += 1;
                i += 1;
            }
            if i >= path.len() {
                path.truncate(dst);
                return true;
            }
            path[dst] = b'/';
            dst += 1;
            i = skip(path, i);
            continue;
        }
        // Strip the last component; path[root..dst] is empty or ends with '/'.
        if dst <= root + 1 {
            return false;
        }
        dst -= 1;
        while dst > root && path[dst - 1] != b'/' {
            dst -= 1;
        }
        if let Some(p) = prefix_len.as_deref_mut() {
            *p = (*p).min(dst - root);
        }
    }
}

pub fn normalize_path_len(src: &[u8], prefix_len: Option<&mut usize>) -> Option<Vec<u8>> {
    let mut path = src.to_vec();
    normalize_path_copy_len(&mut path, prefix_len).then_some(path)
}

pub fn normalize_path(src: &[u8]) -> Option<Vec<u8>> {
    normalize_path_len(src, None)
}

/// For the callers that go on with whatever is in the buffer after a failure.
pub fn normalize_path_in_place(path: &mut Vec<u8>) {
    normalize_path_copy_len(path, None);
}

/// `longest_ancestor_length()`: `None` if no prefix is an ancestor.
pub fn longest_ancestor_length(path: &[u8], prefixes: &[Vec<u8>]) -> Option<usize> {
    if path == b"/" {
        return None;
    }
    prefixes
        .iter()
        .map(|p| p.strip_suffix(b"/").unwrap_or(p))
        .filter(|p| path.strip_prefix(*p).is_some_and(|rest| rest.len() > 1 && rest[0] == b'/'))
        .map(<[u8]>::len)
        .max()
}

fn chomp_trailing_dir_sep(path: &[u8], mut len: usize) -> usize {
    while len > 0 && is_dir_sep(path[len - 1]) {
        len -= 1;
    }
    len
}

/// `strip_path_suffix()`: the part before `suffix`, matched by whole
/// components.
pub fn strip_path_suffix<'a>(path: &'a [u8], suffix: &[u8]) -> Option<&'a [u8]> {
    let (mut p, mut s) = (path.len(), suffix.len());
    while s > 0 {
        if p == 0 {
            return None;
        }
        if is_dir_sep(path[p - 1]) {
            if !is_dir_sep(suffix[s - 1]) {
                return None;
            }
            p = chomp_trailing_dir_sep(path, p);
            s = chomp_trailing_dir_sep(suffix, s);
        } else {
            p -= 1;
            s -= 1;
            if path[p] != suffix[s] {
                return None;
            }
        }
    }
    if p > 0 && !is_dir_sep(path[p - 1]) {
        return None;
    }
    Some(&path[..chomp_trailing_dir_sep(path, p)])
}

pub fn ends_with_path_components(path: &[u8], components: &[u8]) -> bool {
    strip_path_suffix(path, components).is_some()
}

/// `daemon_avoid_alias()`: true if the path is free of aliasing components.
pub fn daemon_path_is_unaliased(path: &[u8]) -> bool {
    matches!(path.first(), Some(b'/' | b'~'))
        && path[1..].split(|&c| c == b'/').enumerate().all(|(i, comp)| {
            let last = path[1..].split(|&c| c == b'/').count() == i + 1;
            match comp {
                b"" => last,
                b"." | b".." => false,
                _ => true,
            }
        })
}

/// Whether NTFS would treat `name` as the `.git` directory. Backslashes count
/// as separators on every platform, since fsck uses this everywhere.
pub fn is_ntfs_dotgit(name: &[u8]) -> bool {
    let rest = match name {
        [b'.', a, c, d, rest @ ..] if [*a, *c, *d].eq_ignore_ascii_case(b"git") => rest,
        [a, c, d, b'~', b'1', rest @ ..] if [*a, *c, *d].eq_ignore_ascii_case(b"git") => rest,
        _ => return false,
    };
    match rest.iter().find(|&&c| c != b'.' && c != b' ') {
        None => true,
        Some(c) => matches!(c, b'/' | b'\\' | b':'),
    }
}

fn is_ntfs_dot(name: &[u8], dotgit_name: &[u8], short_prefix: &[u8; 6]) -> bool {
    let only_spaces_and_periods =
        |from: usize| name[from..].iter().find(|&&c| c != b' ' && c != b'.').is_none_or(|&c| c == b':');
    let n = dotgit_name.len();
    if name.len() > n && name[0] == b'.' && name[1..=n].eq_ignore_ascii_case(dotgit_name) {
        return only_spaces_and_periods(n + 1);
    }
    // A regular short name: six characters followed by ~1 to ~4.
    if name.len() >= 8
        && name[..6].eq_ignore_ascii_case(&dotgit_name[..6])
        && name[6] == b'~'
        && (b'1'..=b'4').contains(&name[7])
    {
        return only_spaces_and_periods(8);
    }
    // A fall-back short name, using a hash of the long name.
    let mut saw_tilde = false;
    let mut i = 0;
    while i < 8 {
        let c = at(name, i);
        if c == 0 {
            return false;
        } else if saw_tilde {
            if !isdigit(c) {
                return false;
            }
        } else if c == b'~' {
            i += 1;
            if !(b'1'..=b'9').contains(&at(name, i)) {
                return false;
            }
            saw_tilde = true;
        } else if i >= 6 || c & 0x80 != 0 || c.to_ascii_lowercase() != short_prefix[i] {
            return false;
        }
        i += 1;
    }
    only_spaces_and_periods(i.min(name.len()))
}

pub fn is_ntfs_dotgitmodules(name: &[u8]) -> bool {
    is_ntfs_dot(name, b"gitmodules", b"gi7eba")
}

pub fn is_ntfs_dotgitignore(name: &[u8]) -> bool {
    is_ntfs_dot(name, b"gitignore", b"gi250a")
}

pub fn is_ntfs_dotgitattributes(name: &[u8]) -> bool {
    is_ntfs_dot(name, b"gitattributes", b"gi7d29")
}

pub fn is_ntfs_dotmailmap(name: &[u8]) -> bool {
    is_ntfs_dot(name, b"mailmap", b"maba30")
}

pub fn looks_like_command_line_option(s: &[u8]) -> bool {
    s.first() == Some(&b'-')
}

fn xdg_home(var: &str, fallback: &str, subdir: &str, filename: &str) -> Option<Vec<u8>> {
    if let Some(dir) = getenv(var).filter(|d| !d.is_empty()) {
        return Some(mkpath!("{}/{}/{}", b(&dir), subdir, filename));
    }
    getenv("HOME").map(|home| mkpath!("{}/{}/{}/{}", b(&home), fallback, subdir, filename))
}

pub fn xdg_config_home_for(subdir: &str, filename: &str) -> Option<Vec<u8>> {
    xdg_home("XDG_CONFIG_HOME", ".config", subdir, filename)
}

pub fn xdg_config_home(filename: &str) -> Option<Vec<u8>> {
    xdg_config_home_for("git", filename)
}

pub fn xdg_cache_home(filename: &str) -> Option<Vec<u8>> {
    xdg_home("XDG_CACHE_HOME", ".cache", "git", filename)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PathFormat {
    Unmodified,
    /// Relative to the prefix, or to the current directory without one.
    Relative,
    /// Relative only if the path shares a root with the prefix.
    RelativeIfShared,
    Canonical,
}

pub fn format_path(path: &[u8], prefix: Option<&[u8]>, format: PathFormat) -> Vec<u8> {
    match format {
        PathFormat::Unmodified => path.to_vec(),
        PathFormat::Relative => {
            let absolute = |p: &[u8]| if is_absolute_path(p) { p.to_vec() } else { realpath_forgiving(p) };
            let prefix = prefix.map_or_else(xgetcwd, <[u8]>::to_vec);
            relative_path(&absolute(path), Some(&absolute(&prefix))).into_owned()
        }
        PathFormat::RelativeIfShared => relative_path(path, prefix).into_owned(),
        PathFormat::Canonical => realpath_forgiving(path),
    }
}

/// Whether `buf` is `dir`, slashes, and then exactly `file`.
fn is_dir_file(buf: &[u8], dir: &[u8], file: &[u8]) -> bool {
    let Some(rest) = buf.strip_prefix(dir) else { return false };
    let slashes = rest.iter().take_while(|&&c| is_dir_sep(c)).count();
    slashes > 0 && &rest[slashes..] == file
}

fn replace_dir(buf: &mut Vec<u8>, mut len: usize, newdir: &[u8]) {
    let need_sep = buf.get(len).is_some_and(|&c| !is_dir_sep(c)) && !newdir.last().is_some_and(|&c| is_dir_sep(c));
    if need_sep {
        len -= 1; // Keep one byte, to be replaced with '/'.
    }
    buf.splice(..len, newdir.iter().copied());
    if need_sep {
        buf[newdir.len()] = b'/';
    }
}

struct CommonDir {
    /// Not considered garbage by `report_linked_checkout_garbage()`.
    ignore_garbage: bool,
    is_dir: bool,
    /// Belongs to the common dir, though it may contain paths that don't.
    is_common: bool,
    path: &'static [u8],
}

const fn common(ignore_garbage: u8, is_dir: u8, is_common: u8, path: &'static str) -> CommonDir {
    CommonDir {
        ignore_garbage: ignore_garbage != 0,
        is_dir: is_dir != 0,
        is_common: is_common != 0,
        path: path.as_bytes(),
    }
}

static COMMON_LIST: [CommonDir; 24] = [
    common(0, 1, 1, "branches"),
    common(0, 1, 1, "common"),
    common(0, 1, 1, "hooks"),
    common(0, 1, 1, "info"),
    common(0, 0, 0, "info/sparse-checkout"),
    common(1, 1, 1, "logs"),
    common(1, 0, 0, "logs/HEAD"),
    common(0, 1, 0, "logs/refs/bisect"),
    common(0, 1, 0, "logs/refs/rewritten"),
    common(0, 1, 0, "logs/refs/worktree"),
    common(0, 1, 1, "lost-found"),
    common(0, 1, 1, "objects"),
    common(0, 1, 1, "refs"),
    common(0, 1, 0, "refs/bisect"),
    common(0, 1, 0, "refs/rewritten"),
    common(0, 1, 0, "refs/worktree"),
    common(0, 1, 1, "remotes"),
    common(0, 1, 1, "worktrees"),
    common(0, 1, 1, "rr-cache"),
    common(0, 1, 1, "svn"),
    common(0, 0, 1, "config"),
    common(1, 0, 1, "gc.pid"),
    common(0, 0, 1, "packed-refs"),
    common(0, 0, 1, "shallow"),
];

/// Whether a path relative to the git directory lives in the common
/// directory.
///
/// Upstream keeps the list in a trie and asks for the longest matching
/// prefix, then for shorter ones as long as the callback answers with a
/// negative value. Its only callback never does, so the longest prefix that
/// ends at a slash or at the end of the path decides.
fn is_common_path(path: &[u8]) -> bool {
    // Consecutive slashes count as one.
    let mut key = path.to_vec();
    key.dedup_by(|a, b| *a == b'/' && *b == b'/');
    COMMON_LIST
        .iter()
        .filter_map(|dir| Some((dir, key.strip_prefix(dir.path)?)))
        .filter(|(_, rest)| matches!(rest.first(), None | Some(b'/')))
        .max_by_key(|(dir, _)| dir.path.len())
        .is_some_and(|(dir, rest)| dir.is_common && (dir.is_dir || rest.is_empty()))
}

fn update_common_dir(buf: &mut Vec<u8>, git_dir_len: usize, common_dir: &[u8]) {
    let has_lock_suffix = buf.ends_with(LOCK_SUFFIX);
    if has_lock_suffix {
        buf.truncate(buf.len() - LOCK_SUFFIX.len());
    }
    if is_common_path(&buf[git_dir_len..]) {
        replace_dir(buf, git_dir_len, common_dir);
    }
    if has_lock_suffix {
        buf.extend_from_slice(LOCK_SUFFIX);
    }
}

/// Paths in a linked worktree's git directory that belong to the common one.
pub fn linked_checkout_garbage(r: &Repository) -> Vec<Vec<u8>> {
    if !r.different_commondir.get() {
        return Vec::new();
    }
    let paths = COMMON_LIST.iter().filter(|p| !p.ignore_garbage);
    paths.map(|p| xstrfmt!("{}/{}", b(r.git_dir()), b(p.path))).filter(|p| file_exists(p)).collect()
}

fn adjust_git_path(repo: &'static Repository, buf: &mut Vec<u8>, git_dir_len: usize) {
    let base = &buf[git_dir_len..];
    if is_dir_file(base, b"info", b"grafts") {
        *buf = repo.graft_file().to_vec();
    } else if base == b"index" {
        *buf = repo.index_file().to_vec();
    } else if dir_prefix(base, b"objects") {
        replace_dir(buf, git_dir_len + 7, repo.objects().source_path());
    } else if let Some(hooks) = repo.hooks_path()
        && dir_prefix(base, b"hooks")
    {
        replace_dir(buf, git_dir_len + 5, hooks);
    } else if repo.different_commondir.get() {
        update_common_dir(buf, git_dir_len, repo.common_dir());
    }
}

fn below(dir: &[u8], rel: &[u8]) -> Vec<u8> {
    let mut buf = dir.to_vec();
    if buf.last().is_some_and(|&c| !is_dir_sep(c)) {
        buf.push(b'/');
    }
    buf.extend_from_slice(rel);
    buf
}

/// `repo_git_path()`: a path below the git directory, adjusted for paths
/// shared between worktrees or set by the environment or configuration.
pub fn repo_git_path(repo: &'static Repository, rel: impl AsRef<[u8]>) -> Vec<u8> {
    let mut buf = below(repo.git_dir(), rel.as_ref());
    let len = buf.len() - rel.as_ref().len();
    adjust_git_path(repo, &mut buf, len);
    cleanup_path(&mut buf);
    buf
}

/// `worktree_git_path()`; `id` is `None` for the main worktree.
pub fn worktree_git_path(repo: &Repository, id: Option<&[u8]>, rel: impl AsRef<[u8]>) -> Vec<u8> {
    let dir = match id {
        None => repo.common_dir().to_vec(),
        Some(id) => repo_common_path(repo, xstrfmt!("worktrees/{}", b(id))),
    };
    let mut buf = below(&dir, rel.as_ref());
    cleanup_path(&mut buf);
    buf
}

/// `repo_worktree_path()`; `None` if the repository has no worktree.
pub fn repo_worktree_path(repo: &Repository, rel: impl AsRef<[u8]>) -> Option<Vec<u8>> {
    let mut buf = below(repo.work_tree()?, rel.as_ref());
    cleanup_path(&mut buf);
    Some(buf)
}

/// `do_submodule_path()` once the submodule's git directory is known.
pub fn submodule_git_path(submodule_git_dir: &[u8], rel: impl AsRef<[u8]>) -> Vec<u8> {
    let mut buf = submodule_git_dir.to_vec();
    strbuf::complete(&mut buf, b'/');
    let len = buf.len();
    buf.extend_from_slice(rel.as_ref());
    let (common_dir, different) = crate::setup::get_common_dir_noenv(&buf[..len]);
    if different {
        update_common_dir(&mut buf, len, &common_dir);
    }
    cleanup_path(&mut buf);
    buf
}

/// `repo_common_path()`: a path below the directory shared by all worktrees.
pub fn repo_common_path(repo: &Repository, rel: impl AsRef<[u8]>) -> Vec<u8> {
    let mut buf = below(repo.common_dir(), rel.as_ref());
    cleanup_path(&mut buf);
    buf
}

fn home_of(username: &[u8]) -> Option<Vec<u8>> {
    let name = cstr(username);
    // SAFETY: the record returned by getpwnam() is copied right away.
    unsafe {
        let pw = libc::getpwnam(name.as_ptr());
        if pw.is_null() || (*pw).pw_dir.is_null() {
            return None;
        }
        Some(std::ffi::CStr::from_ptr((*pw).pw_dir).to_bytes().to_vec())
    }
}

/// `dirname(3)`
pub fn dirname(path: &[u8]) -> &[u8] {
    let path = &path[..path.iter().rposition(|&c| c != b'/').map_or(path.len().min(1), |i| i + 1)];
    let Some(slash) = path.iter().rposition(|&c| c == b'/') else { return b"." };
    let dir = &path[..slash];
    match dir.iter().rposition(|&c| c != b'/') {
        Some(i) => &dir[..=i],
        None => b"/",
    }
}

/// Expands `~`, `~user` and `%(prefix)/` at the start of a path.
pub fn interpolate_path(path: &[u8], real_home: bool) -> Option<Vec<u8>> {
    if let Some(rest) = path.strip_prefix(b"%(prefix)/") {
        return Some(crate::exec_cmd::system_path(rest));
    }
    let Some(rest) = path.strip_prefix(b"~") else { return Some(path.to_vec()) };
    let (username, rest) = rest.split_at(rest.iter().position(|&c| c == b'/').unwrap_or(rest.len()));
    let mut buf = if username.is_empty() {
        let home = getenv("HOME")?;
        if real_home { crate::abspath::realpath(&home) } else { home }
    } else {
        home_of(username)?
    };
    buf.extend_from_slice(rest);
    Some(buf)
}

const S_IFMT: u32 = libc::S_IFMT as u32;

pub fn calc_shared_perm(repo: &'static Repository, mode: u32) -> u32 {
    let shared_repo = repo.shared_repository();
    let mut tweak = shared_repo.unsigned_abs();
    if mode & 0o200 == 0 {
        tweak &= !0o222;
    }
    if mode & 0o100 != 0 {
        // Copy read bits to execute bits.
        tweak |= (tweak & 0o444) >> 2;
    }
    if shared_repo < 0 { (mode & !0o777) | tweak } else { mode | tweak }
}

/// Applies `core.sharedRepository`. Returns -1 if the path cannot be
/// inspected and -2 if its mode cannot be changed.
pub fn adjust_shared_perm(repo: &'static Repository, path: &[u8]) -> i32 {
    if repo.shared_repository() == 0 {
        return 0;
    }
    let Some(st) = lstat(path) else { return -1 };
    let old_mode = u32::from(st.st_mode);
    let mut new_mode = calc_shared_perm(repo, old_mode);
    if s_isdir(st.st_mode) {
        new_mode |= (new_mode & 0o444) >> 2;
        // g+s matters only if access is granted based on group membership.
        if new_mode & 0o60 != 0 {
            new_mode |= libc::S_ISGID as u32;
        }
    }
    if (old_mode ^ new_mode) & !S_IFMT != 0 && chmod(path, new_mode & !S_IFMT) < 0 {
        return -2;
    }
    0
}

pub fn safe_create_dir(repo: &'static Repository, dir: &[u8], share: bool) {
    if mkdir(dir, 0o777) < 0 {
        if errno() != libc::EEXIST {
            eprintf!("{}: {}\n", b(dir), crate::usage::strerror(errno()));
            crate::stdio::exit(1);
        }
    } else if share && adjust_shared_perm(repo, dir) != 0 {
        die!("Could not make {} writable by group", b(dir));
    }
}

pub fn safe_create_dir_in_gitdir(repo: &'static Repository, path: &[u8]) -> i32 {
    if mkdir(path, 0o777) != 0 {
        let saved_errno = errno();
        if saved_errno != libc::EEXIST {
            return -1;
        }
        // A symlink in a worktree set up by git-new-workdir may point at a
        // directory that its original repository does not have yet.
        let created = lstat(path).is_some_and(|st| s_islnk(st.st_mode))
            && strbuf::readlink(path).is_some_and(|dir| is_absolute_path(&dir) && mkdir(&dir, 0o777) == 0);
        if !created {
            set_errno(saved_errno);
            return -1;
        }
    }
    adjust_shared_perm(repo, path)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ScldError {
    Failed,
    Perms,
    Exists,
    /// A directory was removed under us; trying again may help.
    Vanished,
}

/// Creates the directory that is to contain `path`. With a repository,
/// `core.sharedRepository` is honored; working tree files must not do that.
/// On failure `errno` describes the problem.
pub fn safe_create_leading_directories(repo: Option<&'static Repository>, path: &[u8]) -> Result<(), ScldError> {
    let mut next_component = offset_1st_component(path);
    loop {
        let Some(slash) = path[next_component..].iter().position(|&c| is_dir_sep(c)).map(|i| next_component + i) else {
            return Ok(());
        };
        next_component = slash + path[slash..].iter().take_while(|&&c| is_dir_sep(c)).count();
        if next_component == path.len() {
            return Ok(());
        }
        let dir = &path[..slash];
        if let Some(st) = stat(dir) {
            if !s_isdir(st.st_mode) {
                set_errno(libc::ENOTDIR);
                return Err(ScldError::Exists);
            }
        } else if mkdir(dir, 0o777) != 0 {
            let err = errno();
            if err == libc::EEXIST && stat(dir).is_some_and(|st| s_isdir(st.st_mode)) {
                continue; // Somebody created it since we checked.
            }
            return Err(if errno() == libc::ENOENT { ScldError::Vanished } else { ScldError::Failed });
        } else if repo.is_some_and(|r| adjust_shared_perm(r, dir) != 0) {
            return Err(ScldError::Perms);
        }
    }
}

pub fn safe_create_file_with_leading_directories(repo: &'static Repository, path: &[u8]) -> i32 {
    let flags = libc::O_RDWR | libc::O_CREAT | libc::O_EXCL;
    let fd = open(path, flags, 0o600);
    if fd >= 0 {
        return fd;
    }
    let _ = safe_create_leading_directories(Some(repo), path);
    open(path, flags, 0o600)
}

/// `file_exists()` from dir.c.
pub fn file_exists(path: &[u8]) -> bool {
    lstat(path).is_some()
}

pub fn repo_file_exists(repo: &'static Repository, path: &[u8]) -> bool {
    if !repo.is_the_repository() {
        BUG!("do not know how to check file existence in arbitrary repo");
    }
    file_exists(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_paths() {
        for (path, want) in [
            ("a", false),
            ("logstore", false),
            ("logs", true),
            ("logs/", true),
            ("logs/HEAD", false),
            ("logs/HEADS", true),
            ("logs/refs/bisected", true),
            ("logs/refs/bisect", false),
            ("logs//refs//bisect/a", false),
            ("refs/heads/a", true),
            ("refs/bisect/bad", false),
            ("info/sparse-checkout", false),
            ("info/sparse-checkouts", true),
            ("config", true),
            ("config.worktree", false),
            ("config/x", false),
            ("HEAD", false),
        ] {
            assert_eq!(is_common_path(path.as_bytes()), want, "{path}");
        }
    }

    #[test]
    fn replaces_directory() {
        let mut p = b"/r/.git/worktrees/w/objects/ab".to_vec();
        replace_dir(&mut p, 27, b"/alt");
        assert_eq!(p, b"/alt/ab");
        let mut p = b"/w/refs/x".to_vec();
        replace_dir(&mut p, 3, b"/common");
        assert_eq!(p, b"/common/refs/x");
    }

    fn norm(s: &str) -> Option<String> {
        normalize_path(s.as_bytes()).map(|v| String::from_utf8(v).unwrap())
    }

    // The tables below are taken from upstream t0060-path-utils.sh.
    #[test]
    fn normalize_path_table() {
        for (src, want) in [
            ("", Some("")),
            (".", Some("")),
            ("./", Some("")),
            ("./.", Some("")),
            ("./..", None),
            ("../.", None),
            ("./../.././/", None),
            ("dir/..", Some("")),
            ("dir/sub/../..", Some("")),
            ("dir/sub/../../..", None),
            ("dir", Some("dir")),
            ("dir//", Some("dir/")),
            ("./dir", Some("dir")),
            ("dir/.", Some("dir/")),
            ("dir///./", Some("dir/")),
            ("dir//sub/..", Some("dir/")),
            ("dir/sub/../", Some("dir/")),
            ("dir/s1/../s2/", Some("dir/s2/")),
            ("d1/s1///s2/..//../s3/", Some("d1/s3/")),
            ("d1/s1//../s2/../../d2", Some("d2")),
            ("d1/.../d2", Some("d1/.../d2")),
            ("d1/..././../d2", Some("d1/d2")),
            ("/", Some("/")),
            ("//", Some("/")),
            ("///", Some("/")),
            ("/.", Some("/")),
            ("/./", Some("/")),
            ("/./..", None),
            ("/../.", None),
            ("/dir/..", Some("/")),
            ("/dir/sub/../..", Some("/")),
            ("/dir/sub/../../..", None),
            ("/dir//", Some("/dir/")),
            ("/d1/s1//../s2/../../d2", Some("/d2")),
            ("/d1/..././../d2", Some("/d1/d2")),
        ] {
            assert_eq!(norm(src).as_deref(), want, "{src}");
        }
    }

    #[test]
    fn relative_path_table() {
        for (path, prefix, want) in [
            ("/foo/a/b/c/", "/foo/a/b/", "c/"),
            ("/foo/a/b/c/", "/foo/a/b", "c/"),
            ("/foo/a//b//c/", "//foo/a/b//", "c/"),
            ("/foo/a/b", "/foo/a/b", "./"),
            ("/foo/a/b/", "/foo/a/b", "./"),
            ("/foo/a", "/foo/a/b", "../"),
            ("/", "/foo/a/b/", "../../../"),
            ("/foo/a/c", "/foo/a/b/", "../c"),
            ("/foo/a/c", "/foo/a/b", "../c"),
            ("/foo/x/y", "/foo/a/b/", "../../x/y"),
            ("/foo/a/b", "", "/foo/a/b"),
            ("foo/a/b/c/", "foo/a/b/", "c/"),
            ("foo/a/b//c", "foo/a//b", "c"),
            ("foo/a", "foo/a/b", "../"),
            ("foo/x/y", "foo/a/b", "../../x/y"),
            ("foo/a/c", "foo/a/b", "../c"),
            ("foo/a/b", "/foo/x/y", "foo/a/b"),
            ("/foo/a/b", "foo/x/y", "/foo/a/b"),
            ("", "/foo/a/b", "./"),
        ] {
            let got = relative_path(path.as_bytes(), Some(prefix.as_bytes()));
            assert_eq!(String::from_utf8(got.into_owned()).unwrap(), want, "{path} from {prefix}");
        }
    }

    #[test]
    fn ntfs_names() {
        for s in [".git", ".GIT", "git~1", ".git . ", ".git::$INDEX_ALLOCATION/x", ".git\\x", ".git... "] {
            assert!(is_ntfs_dotgit(s.as_bytes()), "{s}");
        }
        for s in [".gitx", "git~2", ".gi", "", "git"] {
            assert!(!is_ntfs_dotgit(s.as_bytes()), "{s}");
        }
        for s in [".gitmodules", ".gitmodules  .", "GITMOD~4", "gi7eba~1", "GI7E~123", "~1000000", ".gitmodules:$DATA"]
        {
            assert!(is_ntfs_dotgitmodules(s.as_bytes()), "{s}");
        }
        for s in
            [".gitmodules x", "GITMOD~5", "GI7EBA~", "GI7EBA~~1", "GI7EBA~X", "GI7EB~01", "GI7D29~1", ".gitmodules/"]
        {
            assert!(!is_ntfs_dotgitmodules(s.as_bytes()), "{s}");
        }
    }

    #[test]
    fn suffixes_and_ancestors() {
        assert_eq!(strip_path_suffix(b"/a/b//c", b"b/c"), Some(&b"/a"[..]));
        assert_eq!(strip_path_suffix(b"/a/b//c//", b"b/c"), None);
        assert_eq!(strip_path_suffix(b"/a/xb/c", b"b/c"), None);
        let ceil = [b"/".to_vec(), b"/foo".to_vec(), b"/fo".to_vec()];
        assert_eq!(longest_ancestor_length(b"/foo/bar", &ceil), Some(4));
        assert_eq!(longest_ancestor_length(b"/foo", &ceil), Some(0));
        assert_eq!(longest_ancestor_length(b"/", &ceil), None);
    }
}
