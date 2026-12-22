//! Directory helpers. Ported from dir.c; the traversal is not ported yet.

use crate::abspath::is_dir_sep;
use crate::environment::fspatheq;
use crate::wrapper::xgetcwd;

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
}
