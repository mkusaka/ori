//! Cached checks of leading path components. Ported from symlinks.c.

use crate::usage::{b, errno, set_errno};
use crate::wrapper::*;
use std::cell::RefCell;

const FL_DIR: u32 = 1 << 0;
const FL_NOENT: u32 = 1 << 1;
const FL_SYMLINK: u32 = 1 << 2;
const FL_LSTATERR: u32 = 1 << 3;
const FL_ERR: u32 = 1 << 4;
const FL_FULLPATH: u32 = 1 << 5;

#[derive(Default)]
pub struct CacheDef {
    path: Vec<u8>,
    flags: u32,
    track_flags: u32,
    prefix_len_stat_func: usize,
}

thread_local! {
    static DEFAULT_CACHE: RefCell<CacheDef> = RefCell::default();
    static REMOVAL: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Length of the longest common prefix in whole path components, and the
/// position of the slash before it.
fn longest_path_match(a: &[u8], b: &[u8]) -> (usize, usize) {
    let max_len = a.len().min(b.len());
    let (mut match_len, mut prev, mut i) = (0, 0, 0);
    while i < max_len && a[i] == b[i] {
        if a[i] == b'/' {
            prev = match_len;
            match_len = i;
        }
        i += 1;
    }
    if i >= max_len
        && ((a.len() > b.len() && a[b.len()] == b'/')
            || (a.len() < b.len() && b[a.len()] == b'/')
            || a.len() == b.len())
    {
        prev = match_len;
        match_len = i;
    }
    (match_len, prev)
}

impl CacheDef {
    fn reset(&mut self) {
        self.path.clear();
        self.flags = 0;
    }

    /// Returns the length of the path that was checked and its flags.
    fn lstat_cache_matchlen(&mut self, name: &[u8], track_flags: u32, prefix_len_stat_func: usize) -> (usize, u32) {
        let len = name.len();
        let mut match_len;
        let mut last_slash;
        if self.track_flags != track_flags || self.prefix_len_stat_func != prefix_len_stat_func {
            self.reset();
            self.track_flags = track_flags;
            self.prefix_len_stat_func = prefix_len_stat_func;
            match_len = 0;
            last_slash = 0;
        } else {
            let (m, previous_slash) = longest_path_match(name, &self.path);
            match_len = m;
            last_slash = m;
            let excluding = self.flags & track_flags & (FL_NOENT | FL_SYMLINK);
            if track_flags & FL_FULLPATH == 0 && match_len == len {
                match_len = previous_slash;
                last_slash = previous_slash;
            }
            if excluding != 0 && match_len == self.path.len() {
                return (match_len, excluding);
            }
            // The matched part is always a directory.
            if track_flags & FL_DIR != 0 && len == match_len {
                return (match_len, FL_DIR);
            }
        }

        let mut ret_flags = FL_DIR;
        let mut last_slash_dir = last_slash;
        let mut saved_errno = 0;
        while match_len < len {
            match_len += 1;
            while match_len < len && name[match_len] != b'/' {
                match_len += 1;
            }
            if match_len >= len && track_flags & FL_FULLPATH == 0 {
                break;
            }
            last_slash = match_len;
            let part = &name[..last_slash];
            match if last_slash <= prefix_len_stat_func { stat(part) } else { lstat(part) } {
                None => {
                    ret_flags = FL_LSTATERR;
                    saved_errno = errno();
                    if saved_errno == libc::ENOENT {
                        ret_flags |= FL_NOENT;
                    }
                }
                Some(st) if s_isdir(st.st_mode) => {
                    last_slash_dir = last_slash;
                    continue;
                }
                Some(st) => ret_flags = if s_islnk(st.st_mode) { FL_SYMLINK } else { FL_ERR },
            }
            break;
        }

        let save_flags = ret_flags & track_flags & (FL_NOENT | FL_SYMLINK);
        if save_flags != 0 && last_slash > 0 {
            self.path.clear();
            self.path.extend_from_slice(&name[..last_slash]);
            self.flags = save_flags;
        } else if track_flags & FL_DIR != 0 && last_slash_dir > 0 {
            // The components before the one that failed are real directories.
            self.path.clear();
            self.path.extend_from_slice(&name[..last_slash_dir]);
            self.flags = FL_DIR;
        } else {
            self.reset();
        }
        if saved_errno != 0 {
            set_errno(saved_errno);
        }
        (match_len, ret_flags)
    }

    /// `threaded_has_symlink_leading_path()`.
    pub fn has_symlink_leading_path(&mut self, name: &[u8]) -> bool {
        self.lstat_cache_matchlen(name, FL_SYMLINK | FL_DIR, 0).1 & FL_SYMLINK != 0
    }

    fn check_leading_path(&mut self, name: &[u8], warn_on_lstat_err: bool) -> LeadingPath {
        let (match_len, flags) = self.lstat_cache_matchlen(name, FL_SYMLINK | FL_NOENT | FL_DIR, 0);
        if flags & FL_NOENT != 0 {
            return LeadingPath::Missing;
        }
        if flags & FL_DIR != 0 {
            return LeadingPath::Directory;
        }
        if warn_on_lstat_err && flags & FL_LSTATERR != 0 {
            warning_errno!("failed to lstat '{}'", b(&name[..match_len]));
        }
        LeadingPath::Other(match_len)
    }

    fn has_dirs_only_path(&mut self, name: &[u8], prefix_len: usize) -> bool {
        self.lstat_cache_matchlen(name, FL_DIR | FL_FULLPATH, prefix_len).1 & FL_DIR != 0
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LeadingPath {
    /// Some leading component does not exist.
    Missing,
    /// All leading components are directories.
    Directory,
    /// The component of this length is not a directory or not accessible.
    Other(usize),
}

pub fn has_symlink_leading_path(name: &[u8]) -> bool {
    DEFAULT_CACHE.with_borrow_mut(|c| c.has_symlink_leading_path(name))
}

pub fn check_leading_path(name: &[u8], warn_on_lstat_err: bool) -> LeadingPath {
    DEFAULT_CACHE.with_borrow_mut(|c| c.check_leading_path(name, warn_on_lstat_err))
}

/// Whether all components of `name` are directories. Symbolic links are
/// allowed within the first `prefix_len` bytes.
pub fn has_dirs_only_path(name: &[u8], prefix_len: usize) -> bool {
    DEFAULT_CACHE.with_borrow_mut(|c| c.has_dirs_only_path(name, prefix_len))
}

pub fn invalidate_lstat_cache() {
    DEFAULT_CACHE.with_borrow_mut(CacheDef::reset);
}

pub fn lstat_cache_aware_rmdir(path: &[u8]) -> i32 {
    let ret = rmdir(path);
    if ret == 0 {
        invalidate_lstat_cache();
    }
    ret
}

fn is_original_cwd(path: &[u8]) -> bool {
    crate::setup::original_cwd().is_some_and(|c| c == path)
}

fn do_remove_scheduled_dirs(removal: &mut Vec<u8>, new_len: usize) {
    while removal.len() > new_len {
        if is_original_cwd(removal) || lstat_cache_aware_rmdir(removal) != 0 {
            break;
        }
        loop {
            // The byte after the truncated name decides where to stop.
            let last = removal.pop();
            if removal.len() <= new_len || last == Some(b'/') {
                break;
            }
        }
    }
    removal.truncate(new_len);
}

/// Schedules the parent directories of `name` for removal once empty.
pub fn schedule_dir_for_removal(name: &[u8]) {
    if is_original_cwd(name) {
        return;
    }
    REMOVAL.with_borrow_mut(|removal| {
        let (match_len, _) = longest_path_match(name, removal);
        let last_slash = name[match_len..].iter().rposition(|&c| c == b'/').map_or(match_len, |i| match_len + i);
        // Going down another branch: first remove what is above it.
        if match_len < last_slash && match_len < removal.len() {
            do_remove_scheduled_dirs(removal, match_len);
        }
        if match_len < last_slash {
            removal.extend_from_slice(&name[match_len..last_slash]);
        }
    });
}

pub fn remove_scheduled_dirs() {
    REMOVAL.with_borrow_mut(|r| do_remove_scheduled_dirs(r, 0));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_match() {
        assert_eq!(longest_path_match(b"a/b/c", b"a/b/d"), (3, 1));
        assert_eq!(longest_path_match(b"a/b", b"a/b/d"), (3, 1));
        assert_eq!(longest_path_match(b"a/bc", b"a/b"), (1, 0));
    }
}
