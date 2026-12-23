//! The modes of files in trees and the index. Ported from object.h.

#[cfg(verus_only)]
use {crate::is_dir, vstd::prelude::*};

#[cfg_attr(verus_only, verus_verify)]
pub const S_IFMT: u32 = 0o170000;
pub const S_IFREG: u32 = 0o100000;
#[cfg_attr(verus_only, verus_verify)]
pub const S_IFDIR: u32 = 0o040000;
pub const S_IFLNK: u32 = 0o120000;
/// A "directory link" is a link to another git directory.
pub const S_IFGITLINK: u32 = 0o160000;
/// Unknown mode (impossible combination `S_IFIFO|S_IFCHR`).
pub const S_IFINVALID: u32 = 0o030000;

/// `S_ISDIR()` for the mode of a tree entry.
#[cfg_attr(verus_only, verus_spec(ret => ensures ret == is_dir(mode)))]
pub fn s_isdir(mode: u32) -> bool {
    mode & S_IFMT == S_IFDIR
}

pub fn s_isgitlink(mode: u32) -> bool {
    mode & S_IFMT == S_IFGITLINK
}

pub fn s_issparsedir(mode: u32) -> bool {
    mode == S_IFDIR
}

pub fn ce_permissions(mode: u32) -> u32 {
    if mode & 0o100 != 0 { 0o755 } else { 0o644 }
}

/// The mode that the index records for a file with the given `st_mode`.
pub fn create_ce_mode(mode: u32) -> u32 {
    match mode & S_IFMT {
        S_IFLNK => S_IFLNK,
        _ if s_issparsedir(mode) => S_IFDIR,
        S_IFDIR | S_IFGITLINK => S_IFGITLINK,
        _ => S_IFREG | ce_permissions(mode),
    }
}

pub fn canon_mode(mode: u32) -> u32 {
    match mode & S_IFMT {
        S_IFREG => S_IFREG | ce_permissions(mode),
        S_IFLNK => S_IFLNK,
        S_IFDIR => S_IFDIR,
        _ => S_IFGITLINK,
    }
}
