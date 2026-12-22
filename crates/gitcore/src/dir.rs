//! Directory helpers. Ported from dir.c; the traversal is not ported yet.

use crate::abspath::is_dir_sep;
use crate::environment::fspatheq;
use crate::repository::the_repository;
use crate::setup::original_cwd;
use crate::usage::errno;
use crate::wrapper::*;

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

/// `get_dtype()`: the type of an entry of the directory `path`, which ends with
/// a slash. It is looked up if the filesystem does not tell, or if the entry is
/// a symbolic link to follow.
pub fn get_dtype(e: &DirEntry, path: &[u8], follow_symlink: bool) -> u8 {
    if e.d_type != libc::DT_UNKNOWN && !(follow_symlink && e.d_type == libc::DT_LNK) {
        return e.d_type;
    }
    let path = [path, &e.name].concat();
    match if follow_symlink { stat(&path) } else { lstat(&path) } {
        Some(st) if s_isreg(st.st_mode) => libc::DT_REG,
        Some(st) if s_isdir(st.st_mode) => libc::DT_DIR,
        Some(st) if s_islnk(st.st_mode) => libc::DT_LNK,
        _ => e.d_type,
    }
}

/// If a non-directory is found, stop and return an error. Some empty
/// directories might already have been removed.
pub const REMOVE_DIR_EMPTY_ONLY: u32 = 0o1;
/// Skip Git work trees without considering it an error.
pub const REMOVE_DIR_KEEP_NESTED_GIT: u32 = 0o2;
/// Remove the contents of the directory, but leave the directory itself.
pub const REMOVE_DIR_KEEP_TOPLEVEL: u32 = 0o4;
/// Remove the original working directory of the process, too.
pub const REMOVE_DIR_PURGE_ORIGINAL_CWD: u32 = 0x08;

/// `kept_up` is set if it is not an error that the directory was not removed.
fn remove_dir_recurse(path: &[u8], mut flag: u32, kept_up: &mut bool) -> i32 {
    let keep_toplevel = flag & REMOVE_DIR_KEEP_TOPLEVEL != 0;
    if flag & REMOVE_DIR_KEEP_NESTED_GIT != 0
        && crate::refs::repo_resolve_gitlink_ref(the_repository(), path, b"HEAD").is_some()
    {
        // Do not descend and nuke a nested git work tree.
        *kept_up = true;
        return 0;
    }
    flag &= !REMOVE_DIR_KEEP_TOPLEVEL;
    let Some(dir) = read_dir(path) else {
        return match errno() {
            libc::ENOENT if !keep_toplevel => 0,
            // An empty directory could be removable even if it is unreadable.
            libc::EACCES if !keep_toplevel => rmdir(path),
            _ => -1,
        };
    };
    let mut ret = 0;
    let mut kept_down = false;
    for e in dir {
        let mut child = path.to_vec();
        crate::strbuf::complete(&mut child, b'/');
        child.extend_from_slice(&e.name);
        let removed = match lstat(&child) {
            // It disappeared, which is what we wanted anyway.
            None => errno() == libc::ENOENT,
            Some(st) if s_isdir(st.st_mode) => remove_dir_recurse(&child, flag, &mut kept_down) == 0,
            Some(_) => flag & REMOVE_DIR_EMPTY_ONLY == 0 && (unlink(&child) == 0 || errno() == libc::ENOENT),
        };
        if !removed {
            ret = -1;
            break;
        }
    }
    if ret == 0 && !keep_toplevel && !kept_down {
        if flag & REMOVE_DIR_PURGE_ORIGINAL_CWD == 0 && original_cwd().as_deref() == Some(path) {
            return -1;
        }
        return if rmdir(path) == 0 || errno() == libc::ENOENT { 0 } else { -1 };
    }
    // Report that it is not an error that we did not remove our directory.
    *kept_up = ret == 0;
    ret
}

/// Removes `path` and its contents; `flag` is a combination of `REMOVE_DIR_*`.
/// Returns 0 on success.
pub fn remove_dir_recursively(path: &[u8], flag: u32) -> i32 {
    remove_dir_recurse(path, flag, &mut false)
}

/// Removes a file and all parent directories that become empty. A missing file
/// is not an error.
pub fn remove_path(name: &[u8]) -> i32 {
    if unlink(name) != 0 && !is_missing_file_error(errno()) {
        return -1;
    }
    let mut dirs = name;
    while let Some(slash) = dirs.iter().rposition(|&c| c == b'/') {
        dirs = &dirs[..slash];
        if original_cwd().as_deref() == Some(dirs) || rmdir(dirs) != 0 {
            break;
        }
    }
    0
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
