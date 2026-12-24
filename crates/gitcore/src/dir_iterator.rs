//! Recursive iteration over a directory tree. Ported from dir-iterator.c.

use crate::abspath::is_dir_sep;
use crate::dir::{Dir, read_dir};
use crate::refs::iterator::IterStatus;
use crate::usage::{b, errno, set_errno};
use crate::wrapper::{lstat, s_isdir};

/// Stop at the first error instead of looking for the next valid entry. A
/// missing file is never an error.
pub const DIR_ITERATOR_PEDANTIC: u32 = 1 << 0;
/// Sort the entries of each directory.
pub const DIR_ITERATOR_SORTED: u32 = 1 << 1;

enum Entries {
    Stream(Dir),
    Sorted(std::vec::IntoIter<Vec<u8>>),
}

struct Level {
    entries: Entries,
    /// Length of the directory part of the path including the slash.
    prefix_len: usize,
}

/// Yields all paths below a directory, directories before their contents,
/// without following symbolic links.
pub struct DirIterator {
    pub path: Vec<u8>,
    /// The result of `lstat()` on `path`.
    pub st: libc::stat,
    levels: Vec<Level>,
    flags: u32,
}

/// The next name, or `None` at the end; fails after a warning.
fn next_directory_entry(dir: &mut Dir, path: &[u8]) -> Result<Option<Vec<u8>>, ()> {
    set_errno(0);
    match dir.next() {
        Some(de) => Ok(Some(de.name)),
        None if errno() != 0 => {
            warning_errno!("error reading directory '{}'", b(path));
            Err(())
        }
        None => Ok(None),
    }
}

/// Starts an iteration; fails with errno set.
pub fn dir_iterator_begin(path: &[u8], flags: u32) -> Option<DirIterator> {
    let st = lstat(path)?;
    if !s_isdir(st.st_mode) {
        set_errno(libc::ENOTDIR);
        return None;
    }
    Some(DirIterator { path: path.to_vec(), st, levels: Vec::new(), flags })
}

impl DirIterator {
    fn pedantic(&self) -> bool {
        self.flags & DIR_ITERATOR_PEDANTIC != 0
    }

    /// The path relative to the starting directory.
    pub fn relative_path(&self) -> &[u8] {
        &self.path[self.levels.first().map_or(0, |l| l.prefix_len)..]
    }

    pub fn basename(&self) -> &[u8] {
        &self.path[self.levels.last().map_or(0, |l| l.prefix_len)..]
    }

    /// Enters the directory `path`; fails with errno set.
    fn push_level(&mut self) -> bool {
        if !self.path.last().is_some_and(|&c| is_dir_sep(c)) {
            self.path.push(b'/');
        }
        let Some(mut dir) = read_dir(&self.path) else {
            let saved_errno = errno();
            if saved_errno != libc::ENOENT {
                warning_errno!("error opening directory '{}'", b(&self.path));
            }
            set_errno(saved_errno);
            return false;
        };
        let prefix_len = self.path.len();
        if self.flags & DIR_ITERATOR_SORTED == 0 {
            self.levels.push(Level { entries: Entries::Stream(dir), prefix_len });
            return true;
        }
        let mut names = Vec::new();
        loop {
            match next_directory_entry(&mut dir, &self.path) {
                Ok(Some(name)) => names.push(name),
                Ok(None) => break,
                Err(()) if errno() != libc::ENOENT && self.pedantic() => return false,
                Err(()) => {}
            }
        }
        names.sort_unstable();
        self.levels.push(Level { entries: Entries::Sorted(names.into_iter()), prefix_len });
        true
    }

    /// Must not be called again after it returned anything but `Ok`.
    pub fn advance(&mut self) -> IterStatus {
        if s_isdir(self.st.st_mode)
            && !self.push_level()
            && ((errno() != libc::ENOENT && self.pedantic()) || self.levels.is_empty())
        {
            return IterStatus::Error;
        }
        while let Some(level) = self.levels.last_mut() {
            self.path.truncate(level.prefix_len);
            let name = match &mut level.entries {
                Entries::Stream(dir) => match next_directory_entry(dir, &self.path) {
                    Ok(name) => name,
                    Err(()) if self.pedantic() => return IterStatus::Error,
                    Err(()) => continue,
                },
                Entries::Sorted(names) => names.next(),
            };
            let Some(name) = name else {
                self.levels.pop();
                continue;
            };
            self.path.extend_from_slice(&name);
            if let Some(st) = lstat(&self.path) {
                self.st = st;
                return IterStatus::Ok;
            }
            let saved_errno = errno();
            if saved_errno != libc::ENOENT {
                warning_errno!(raw "failed to stat '{}'", b(&self.path));
                if self.pedantic() {
                    set_errno(saved_errno);
                    return IterStatus::Error;
                }
            }
        }
        IterStatus::Done
    }
}
