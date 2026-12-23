/*
 *  LibXDiff by Davide Libenzi ( File Differential Library )
 *  Copyright (C) 2003  Davide Libenzi
 *
 *  This library is free software; you can redistribute it and/or
 *  modify it under the terms of the GNU Lesser General Public
 *  License as published by the Free Software Foundation; either
 *  version 2.1 of the License, or (at your option) any later version.
 *
 *  This library is distributed in the hope that it will be useful,
 *  but WITHOUT ANY WARRANTY; without even the implied warranty of
 *  MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU
 *  Lesser General Public License for more details.
 *
 *  You should have received a copy of the GNU Lesser General Public
 *  License along with this library; if not, see
 *  <http://www.gnu.org/licenses/>.
 *
 *  Davide Libenzi <davidel@xmailserver.org>
 *
 */

//! File differences and three-way merges. Ported from xdiff/; this module
//! holds the public types of xdiff.h and the shared types of xtypes.h.
//!
//! `mmfile_t` maps to `&[u8]`, the change script and merge lists to `Vec`s,
//! and `-1` returns to [`XdiffError`].

mod xdiffi;
mod xemit;
mod xhistogram;
mod xmerge;
mod xpatience;
mod xprepare;
pub mod xutils;

pub use xdiffi::{xdl_diff, xdl_diff_hunks};
pub use xmerge::{MergeResult, xdl_merge};

use crate::regex::Regex;

// XpParam::flags
pub const XDF_NEED_MINIMAL: u64 = 1 << 0;

pub const XDF_IGNORE_WHITESPACE: u64 = 1 << 1;
pub const XDF_IGNORE_WHITESPACE_CHANGE: u64 = 1 << 2;
pub const XDF_IGNORE_WHITESPACE_AT_EOL: u64 = 1 << 3;
pub const XDF_IGNORE_CR_AT_EOL: u64 = 1 << 4;
pub const XDF_WHITESPACE_FLAGS: u64 =
    XDF_IGNORE_WHITESPACE | XDF_IGNORE_WHITESPACE_CHANGE | XDF_IGNORE_WHITESPACE_AT_EOL | XDF_IGNORE_CR_AT_EOL;

pub const XDF_IGNORE_BLANK_LINES: u64 = 1 << 7;

pub const XDF_PATIENCE_DIFF: u64 = 1 << 14;
pub const XDF_HISTOGRAM_DIFF: u64 = 1 << 15;
pub const XDF_DIFF_ALGORITHM_MASK: u64 = XDF_PATIENCE_DIFF | XDF_HISTOGRAM_DIFF | XDF_NEED_MINIMAL;

pub const fn xdf_diff_alg(flags: u64) -> u64 {
    flags & XDF_DIFF_ALGORITHM_MASK
}

pub const XDF_INDENT_HEURISTIC: u64 = 1 << 23;

// XdEmitConf::flags
pub const XDL_EMIT_FUNCNAMES: u64 = 1 << 0;
pub const XDL_EMIT_NO_HUNK_HDR: u64 = 1 << 1;
pub const XDL_EMIT_FUNCCONTEXT: u64 = 1 << 2;

// Merge simplification levels
pub const XDL_MERGE_MINIMAL: i32 = 0;
pub const XDL_MERGE_EAGER: i32 = 1;
pub const XDL_MERGE_ZEALOUS: i32 = 2;
pub const XDL_MERGE_ZEALOUS_ALNUM: i32 = 3;

// Merge favor modes
pub const XDL_MERGE_FAVOR_OURS: i32 = 1;
pub const XDL_MERGE_FAVOR_THEIRS: i32 = 2;
pub const XDL_MERGE_FAVOR_UNION: i32 = 3;

// Merge output styles
pub const XDL_MERGE_DIFF3: i32 = 1;
pub const XDL_MERGE_ZEALOUS_DIFF3: i32 = 2;

pub const DEFAULT_CONFLICT_MARKER_SIZE: i32 = 7;

/// An xdiff function returned -1: the algorithm gave up or a callback asked
/// to stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct XdiffError;

/// `xpparam_t`
#[derive(Clone, Copy, Default)]
pub struct XpParam<'a> {
    pub flags: u64,
    /// -I<regex>
    pub ignore_regex: &'a [std::rc::Rc<Regex>],
    /// See Documentation/diff-options.adoc.
    pub anchors: &'a [Vec<u8>],
}

/// `xdemitcb_t`. Negative return values abort the diff.
pub trait XdEmitCb {
    /// Receives one output line in pieces.
    fn out_line(&mut self, mb: &[&[u8]]) -> i32;

    /// Receives a hunk header. `None` corresponds to an unset callback: the
    /// header is formatted as text and passed to [`XdEmitCb::out_line`].
    fn out_hunk(&mut self, _old_begin: i64, _old_nr: i64, _new_begin: i64, _new_nr: i64, _func: &[u8]) -> Option<i32> {
        None
    }
}

/// `find_func_t`: writes the function name found in the line to the buffer and
/// returns its length, or `None` if the line does not start a function.
pub type FindFunc<'a> = dyn Fn(&[u8], &mut [u8]) -> Option<usize> + 'a;

/// `xdl_emit_hunk_consume_func_t`: start and count in the old file, start and
/// count in the new file. Negative return values abort the diff.
pub type HunkFunc<'a> = dyn FnMut(i64, i64, i64, i64) -> i32 + 'a;

/// `xdemitconf_t`. `hunk_func` is an argument of [`xdl_diff_hunks`] instead.
#[derive(Default)]
pub struct XdEmitConf<'a> {
    pub ctxlen: i64,
    pub interhunkctxlen: i64,
    pub flags: u64,
    pub find_func: Option<Box<FindFunc<'a>>>,
}

/// `xmparam_t`. An empty label stands for both NULL and "".
#[derive(Clone, Copy, Default)]
pub struct XmParam<'a> {
    pub xpp: XpParam<'a>,
    pub marker_size: i32,
    pub level: i32,
    pub favor: i32,
    pub style: i32,
    /// label for orig
    pub ancestor: &'a [u8],
    /// label for mf1
    pub file1: &'a [u8],
    /// label for mf2
    pub file2: &'a [u8],
}

/// `xrecord_t`: one line, as a range of [`XdFile::buf`].
#[derive(Clone, Copy)]
struct XRecord {
    start: usize,
    size: usize,
    minimal_perfect_hash: usize,
}

/// `xdfile_t`
struct XdFile<'a> {
    buf: &'a [u8],
    recs: Vec<XRecord>,
    dstart: isize,
    dend: isize,
    /// One flag per line plus a `false` at both ends; line `i` is at `i + 1`.
    changed: Vec<bool>,
    reference_index: Vec<usize>,
}

impl<'a> XdFile<'a> {
    fn nrec(&self) -> isize {
        self.recs.len() as isize
    }

    /// The contents of line `i`.
    fn line(&self, i: isize) -> &'a [u8] {
        let r = &self.recs[i as usize];
        &self.buf[r.start..r.start + r.size]
    }

    /// The contents of the `count > 0` lines starting at line `i`.
    fn lines(&self, i: isize, count: isize) -> &'a [u8] {
        let last = &self.recs[(i + count - 1) as usize];
        &self.buf[self.recs[i as usize].start..last.start + last.size]
    }

    fn mph(&self, i: isize) -> usize {
        self.recs[i as usize].minimal_perfect_hash
    }

    /// Valid for -1 up to and including `nrec`.
    fn is_changed(&self, i: isize) -> bool {
        self.changed[(i + 1) as usize]
    }

    fn set_changed(&mut self, i: isize, v: bool) {
        self.changed[(i + 1) as usize] = v;
    }

    fn set_range_changed(&mut self, i: isize, count: isize) {
        self.changed[(i + 1) as usize..(i + 1 + count) as usize].fill(true);
    }
}

/// `xdfenv_t`
struct XdfEnv<'a> {
    xdf1: XdFile<'a>,
    xdf2: XdFile<'a>,
}

/// `xdchange_t`; `next` is the following element of the script.
struct XdChange {
    i1: isize,
    i2: isize,
    chg1: isize,
    chg2: isize,
    ignore: bool,
}

#[cfg(test)]
mod tests;
