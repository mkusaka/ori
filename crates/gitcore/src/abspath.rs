//! Absolute and real paths. Ported from abspath.c.

use crate::strbuf::readlink;
use crate::usage::{b, errno, set_errno};
use crate::wrapper::{getcwd, getenv, lstat, s_isdir, s_islnk, stat, xgetcwd};

pub fn is_dir_sep(c: u8) -> bool {
    c == b'/'
}

pub fn is_absolute_path(path: &[u8]) -> bool {
    path.first() == Some(&b'/')
}

/// `offset_1st_component()`: length of the root part.
pub fn offset_1st_component(path: &[u8]) -> usize {
    usize::from(is_absolute_path(path))
}

/// Follows symlinks, so do not use this to inspect tracked content.
pub fn is_directory(path: &[u8]) -> bool {
    stat(path).is_some_and(|st| s_isdir(st.st_mode))
}

fn strip_last_component(path: &mut Vec<u8>) {
    let offset = offset_1st_component(path);
    while offset < path.len() && path.last() != Some(&b'/') {
        path.pop();
    }
    while offset < path.len() && path.last() == Some(&b'/') {
        path.pop();
    }
}

fn get_next_component(remaining: &mut Vec<u8>) -> Vec<u8> {
    let start = remaining.iter().take_while(|&&c| is_dir_sep(c)).count();
    let end = start + remaining[start..].iter().take_while(|&&c| !is_dir_sep(c)).count();
    let next = remaining[start..end].to_vec();
    remaining.drain(..end);
    next
}

fn get_root_part(remaining: &mut Vec<u8>) -> Vec<u8> {
    let offset = offset_1st_component(remaining);
    remaining.drain(..offset).collect()
}

fn realpath_1(path: &[u8], many_missing: bool, die_on_error: bool) -> Option<Vec<u8>> {
    // sys/param.h
    const MAXSYMLINKS: i32 = if cfg!(target_os = "linux") { 20 } else { 32 };
    if path.is_empty() {
        if die_on_error {
            die!("The empty string is not a valid path");
        }
        return None;
    }
    let mut remaining = path.to_vec();
    let mut resolved = get_root_part(&mut remaining);
    if resolved.is_empty() {
        match getcwd() {
            Some(cwd) => resolved = cwd,
            None if die_on_error => die_errno!(raw "unable to get current working directory"),
            None => return None,
        }
    }
    let mut num_symlinks = 0;
    while !remaining.is_empty() {
        let next = get_next_component(&mut remaining);
        match next.as_slice() {
            b"" | b"." => continue,
            b".." => {
                strip_last_component(&mut resolved);
                continue;
            }
            _ => {}
        }
        if resolved.last() != Some(&b'/') {
            resolved.push(b'/');
        }
        resolved.extend_from_slice(&next);
        match lstat(&resolved) {
            None => {
                if errno() != libc::ENOENT || (!many_missing && !remaining.is_empty()) {
                    if die_on_error {
                        die_errno!("Invalid path '{}'", b(&resolved));
                    }
                    return None;
                }
            }
            Some(st) if s_islnk(st.st_mode) => {
                if num_symlinks > MAXSYMLINKS {
                    set_errno(libc::ELOOP);
                    if die_on_error {
                        die!("More than {} nested symlinks on path '{}'", MAXSYMLINKS, b(path));
                    }
                    return None;
                }
                num_symlinks += 1;
                let Some(mut link) = readlink(&resolved) else {
                    if die_on_error {
                        die_errno!("Invalid symlink '{}'", b(&resolved));
                    }
                    return None;
                };
                if is_absolute_path(&link) {
                    resolved = get_root_part(&mut link);
                } else {
                    strip_last_component(&mut resolved);
                }
                if !remaining.is_empty() {
                    link.push(b'/');
                    link.extend_from_slice(&remaining);
                }
                remaining = link;
            }
            Some(_) => {}
        }
    }
    Some(resolved)
}

/// `strbuf_realpath(..., 1)`: only the last component may be missing.
pub fn realpath(path: &[u8]) -> Vec<u8> {
    realpath_1(path, false, true).expect("dies on error")
}

pub fn realpath_gently(path: &[u8]) -> Option<Vec<u8>> {
    realpath_1(path, false, false)
}

/// Like [`realpath`], but any number of trailing components may be missing.
pub fn realpath_forgiving(path: &[u8]) -> Vec<u8> {
    realpath_1(path, true, true).expect("dies on error")
}

pub fn realpath_forgiving_gently(path: &[u8]) -> Option<Vec<u8>> {
    realpath_1(path, true, false)
}

/// Makes a path absolute without resolving links, preferring `$PWD` when it
/// names the current directory.
pub fn absolute_path(path: &[u8]) -> Vec<u8> {
    if path.is_empty() {
        die!("The empty string is not a valid path");
    }
    if is_absolute_path(path) {
        return path.to_vec();
    }
    let cwd = xgetcwd();
    let pwd = getenv("PWD").filter(|pwd| *pwd != cwd).filter(|pwd| {
        stat(&cwd).is_some_and(|c| {
            (c.st_dev != 0 || c.st_ino != 0) && stat(pwd).is_some_and(|p| p.st_dev == c.st_dev && p.st_ino == c.st_ino)
        })
    });
    let mut out = pwd.unwrap_or(cwd);
    if out.last().is_some_and(|&c| !is_dir_sep(c)) {
        out.push(b'/');
    }
    out.extend_from_slice(path);
    out
}

pub fn prefix_filename(prefix: Option<&[u8]>, arg: &[u8]) -> Vec<u8> {
    match prefix {
        Some(p) if !is_absolute_path(arg) => [p, arg].concat(),
        _ => arg.to_vec(),
    }
}

pub fn prefix_filename_except_for_dash(prefix: Option<&[u8]>, arg: &[u8]) -> Vec<u8> {
    if arg == b"-" { arg.to_vec() } else { prefix_filename(prefix, arg) }
}
