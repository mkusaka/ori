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

/// A directory entry; `d_type` is `libc::DT_UNKNOWN` if the filesystem does not
/// tell.
pub struct DirEntry {
    pub name: Vec<u8>,
    pub d_type: u8,
}

/// An open directory; `DIR *`.
pub struct Dir(std::ptr::NonNull<libc::DIR>);

/// `opendir()`; fails with errno set.
pub fn read_dir(path: &[u8]) -> Option<Dir> {
    // SAFETY: the path is NUL-terminated.
    std::ptr::NonNull::new(unsafe { libc::opendir(crate::wrapper::cstr(path).as_ptr()) }).map(Dir)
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
            if entry.name != b"." && entry.name != b".." {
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
