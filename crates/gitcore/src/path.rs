//! Path manipulation that does not depend on a repository. Ported from
//! path.c.

use crate::abspath::{is_absolute_path, is_dir_sep, offset_1st_component, realpath_forgiving};
use crate::ctype::isdigit;
use crate::wrapper::{getenv, xgetcwd};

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
pub fn relative_path(path: &[u8], prefix: Option<&[u8]>) -> Vec<u8> {
    let prefix = prefix.unwrap_or(b"");
    if path.is_empty() {
        return b"./".to_vec();
    }
    if prefix.is_empty() || is_absolute_path(path) != is_absolute_path(prefix) {
        return path.to_vec();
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
        return if rest.is_empty() { b"./".to_vec() } else { rest.to_vec() };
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
    out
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

/// `normalize_path_copy_len()`: purely textual normalization. `None` if a
/// `..` would climb above the start. `prefix_len` shrinks when `..` eats into
/// the already normalized prefix.
pub fn normalize_path_len(src: &[u8], mut prefix_len: Option<&mut usize>) -> Option<Vec<u8>> {
    let root = offset_1st_component(src);
    let mut dst = src[..root].to_vec();
    let skip = |mut i: usize| {
        while is_dir_sep(at(src, i)) {
            i += 1;
        }
        i
    };
    let mut i = skip(root);
    loop {
        let mut up_one = false;
        if at(src, i) == b'.' {
            if i + 1 >= src.len() {
                i += 1;
            } else if is_dir_sep(src[i + 1]) {
                i = skip(i + 2);
                continue;
            } else if src[i + 1] == b'.' {
                if i + 2 >= src.len() {
                    i += 2;
                    up_one = true;
                } else if is_dir_sep(src[i + 2]) {
                    i = skip(i + 3);
                    up_one = true;
                }
            }
        }
        if !up_one {
            while i < src.len() && !is_dir_sep(src[i]) {
                dst.push(src[i]);
                i += 1;
            }
            if i >= src.len() {
                return Some(dst);
            }
            dst.push(b'/');
            i = skip(i);
            continue;
        }
        // Strip the last component; dst[root..] is empty or ends with '/'.
        if dst.len() <= root + 1 {
            return None;
        }
        dst.pop();
        while dst.len() > root && dst.last() != Some(&b'/') {
            dst.pop();
        }
        if let Some(p) = prefix_len.as_deref_mut() {
            *p = (*p).min(dst.len() - root);
        }
    }
}

pub fn normalize_path(src: &[u8]) -> Option<Vec<u8>> {
    normalize_path_len(src, None)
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
    use crate::usage::b;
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
            relative_path(&absolute(path), Some(&absolute(&prefix)))
        }
        PathFormat::RelativeIfShared => relative_path(path, prefix),
        PathFormat::Canonical => realpath_forgiving(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            assert_eq!(String::from_utf8(got).unwrap(), want, "{path} from {prefix}");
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
