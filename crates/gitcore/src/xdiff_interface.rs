//! Git's interface to xdiff. Ported from xdiff-interface.c.

use crate::config::{KeyValueInfo, config_error_nonbool};
use crate::ctype::isspace;
use crate::environment::{Int, git_default_config};
use crate::hash::ObjectId;
use crate::object::ObjectType;
use crate::odb::Odb;
use crate::regex::Regex;
use crate::usage::b;
use crate::wrapper::{fopen_read, stat};
use crate::xdiff::xutils::{memchr, xdl_hash_record, xdl_recmatch};
use crate::xdiff::{
    HunkFunc, XDL_EMIT_FUNCCONTEXT, XDL_MERGE_DIFF3, XDL_MERGE_ZEALOUS_DIFF3, XdEmitCb, XdEmitConf, XdiffError,
    XpParam, xdl_diff, xdl_diff_hunks,
};

/// xdiff isn't equipped to handle content over a gigabyte;
/// we make the cutoff 1GB - 1MB to give some breathing
/// room for constant-sized additions (e.g., merge markers)
pub const MAX_XDIFF_SIZE: usize = 1024 * 1024 * 1023;

/// `xdiff_emit_line_fn`: returns true to abort early, or false to continue
/// processing. Note that doing so is an all-or-nothing affair, as returning
/// true will return all the way to the top-level, e.g. the xdi_diff_outf()
/// call to generate the diff, which then reports an error.
pub type XdiffEmitLineFn<'f, T> = &'f dyn Fn(&mut T, &[u8]) -> bool;

/// `xdiff_emit_hunk_fn`: old begin and count, new begin and count, function.
pub type XdiffEmitHunkFn<'f, T> = &'f dyn Fn(&mut T, i64, i64, i64, i64, &[u8]);

struct XdiffEmitState<'s, 'f, T> {
    hunk_fn: Option<XdiffEmitHunkFn<'f, T>>,
    line_fn: Option<XdiffEmitLineFn<'f, T>>,
    consume_callback_data: &'s mut T,
    remainder: Vec<u8>,
}

impl<T> XdiffEmitState<'_, '_, T> {
    fn consume_one(&mut self, line_fn: XdiffEmitLineFn<'_, T>, mut s: &[u8]) -> bool {
        while !s.is_empty() {
            let (line, rest) = s.split_at(memchr(b'\n', s).map_or(s.len(), |p| p + 1));
            if line_fn(self.consume_callback_data, line) {
                return true;
            }
            s = rest;
        }
        false
    }

    fn consume_remainder(&mut self, line_fn: XdiffEmitLineFn<'_, T>) -> bool {
        let mut remainder = std::mem::take(&mut self.remainder);
        let stop = self.consume_one(line_fn, &remainder);
        remainder.clear();
        self.remainder = remainder;
        stop
    }
}

impl<T> XdEmitCb for XdiffEmitState<'_, '_, T> {
    fn out_hunk(&mut self, old_begin: i64, old_nr: i64, new_begin: i64, new_nr: i64, func: &[u8]) -> Option<i32> {
        let hunk_fn = self.hunk_fn?;
        if !self.remainder.is_empty() {
            BUG!("xdiff emitted hunk in the middle of a line");
        }
        hunk_fn(self.consume_callback_data, old_begin, old_nr, new_begin, new_nr, func);
        Some(0)
    }

    fn out_line(&mut self, mb: &[&[u8]]) -> i32 {
        let Some(line_fn) = self.line_fn else {
            return 0;
        };
        let mut stop = false;

        for part in mb {
            if stop {
                return 1;
            }
            if part.last() != Some(&b'\n') {
                // Incomplete line
                self.remainder.extend_from_slice(part);
                continue;
            }

            // we have a complete line
            if self.remainder.is_empty() {
                stop = self.consume_one(line_fn, part);
                continue;
            }
            self.remainder.extend_from_slice(part);
            stop = self.consume_remainder(line_fn);
        }
        if stop {
            return -1;
        }
        if !self.remainder.is_empty() && self.consume_remainder(line_fn) {
            return -1;
        }
        0
    }
}

/// Trim down common substring at the end of the buffers,
/// but end on a complete line.
fn trim_common_tail<'a>(a: &'a [u8], b: &'a [u8]) -> (&'a [u8], &'a [u8]) {
    const BLK: usize = 1024;
    let (mut ap, mut bp) = (a, b);

    while let (Some((a_head, a_blk)), Some((b_head, b_blk))) =
        (ap.split_last_chunk::<BLK>(), bp.split_last_chunk::<BLK>())
    {
        if a_blk != b_blk {
            break;
        }
        ap = a_head;
        bp = b_head;
    }

    let tail = &a[ap.len()..];
    let recovered = memchr(b'\n', tail).map_or(tail.len(), |p| p + 1);
    (&a[..ap.len() + recovered], &b[..bp.len() + recovered])
}

fn prepare_input<'a>(mf1: &'a [u8], mf2: &'a [u8], xecfg: &XdEmitConf<'_>) -> Result<(&'a [u8], &'a [u8]), XdiffError> {
    if mf1.len() > MAX_XDIFF_SIZE || mf2.len() > MAX_XDIFF_SIZE {
        return Err(XdiffError);
    }
    if xecfg.ctxlen == 0 && xecfg.flags & XDL_EMIT_FUNCCONTEXT == 0 {
        return Ok(trim_common_tail(mf1, mf2));
    }
    Ok((mf1, mf2))
}

pub fn xdi_diff(
    mf1: &[u8],
    mf2: &[u8],
    xpp: &XpParam<'_>,
    xecfg: &XdEmitConf<'_>,
    xecb: &mut dyn XdEmitCb,
) -> Result<(), XdiffError> {
    let (a, b) = prepare_input(mf1, mf2, xecfg)?;
    xdl_diff(a, b, xpp, xecfg, xecb)
}

/// `xdi_diff()` with `xecfg->hunk_func` set.
pub fn xdi_diff_hunks(
    mf1: &[u8],
    mf2: &[u8],
    xpp: &XpParam<'_>,
    xecfg: &XdEmitConf<'_>,
    hunk_func: &mut HunkFunc<'_>,
) -> Result<(), XdiffError> {
    let (a, b) = prepare_input(mf1, mf2, xecfg)?;
    xdl_diff_hunks(a, b, xpp, xecfg, hunk_func)
}

/// Passes each output line to `line_fn`. Hunk headers are passed as lines as
/// well unless `hunk_fn` is set.
pub fn xdi_diff_outf<T>(
    mf1: &[u8],
    mf2: &[u8],
    hunk_fn: Option<XdiffEmitHunkFn<'_, T>>,
    line_fn: Option<XdiffEmitLineFn<'_, T>>,
    consume_callback_data: &mut T,
    xpp: &XpParam<'_>,
    xecfg: &XdEmitConf<'_>,
) -> Result<(), XdiffError> {
    let mut state = XdiffEmitState { hunk_fn, line_fn, consume_callback_data, remainder: Vec::new() };
    xdi_diff(mf1, mf2, xpp, xecfg, &mut state)
}

/// Reads a whole file; errors are reported and yield `None`.
pub fn read_mmfile(filename: &[u8]) -> Option<Vec<u8>> {
    let Some(st) = stat(filename) else {
        error_errno!("Could not stat {}", b(filename));
        return None;
    };
    let Some(mut f) = fopen_read(filename) else {
        error_errno!("Could not open {}", b(filename));
        return None;
    };
    let mut buf = vec![0; st.st_size as usize];
    if f.read(&mut buf) != buf.len() {
        error!("Could not read {}", b(filename));
        return None;
    }
    Some(buf)
}

/// `read_mmblob()`: the contents of a blob; empty for the null name.
pub fn read_mmblob(odb: &'static Odb, oid: &ObjectId) -> Vec<u8> {
    if oid.is_null() {
        return Vec::new();
    }
    match odb.read_object(oid) {
        Some((ObjectType::Blob, buf)) => buf,
        _ => die!("unable to read blob object {}", oid),
    }
}

pub fn buffer_is_binary(buf: &[u8]) -> bool {
    const FIRST_FEW_BYTES: usize = 8000;
    memchr(0, &buf[..buf.len().min(FIRST_FEW_BYTES)]).is_some()
}

struct FfReg {
    re: Regex,
    negate: bool,
}

fn ff_regexp(regs: &[FfReg], line: &[u8], buffer: &mut [u8]) -> Option<usize> {
    // Exclude terminating newline (and cr) from matching
    let line = match line {
        [head @ .., b'\r', b'\n'] | [head @ .., b'\n'] => head,
        _ => line,
    };

    let mut pmatch = [None; 2];
    let reg = regs.iter().find(|reg| reg.re.exec_buf(line, &mut pmatch, 0))?;
    if reg.negate {
        return None;
    }
    let m = pmatch[1].or(pmatch[0])?;
    let line = &line[m.start..];
    let mut result = (m.end - m.start).min(buffer.len());
    while result > 0 && isspace(line[result - 1]) {
        result -= 1;
    }
    buffer[..result].copy_from_slice(&line[..result]);
    Some(result)
}

/// Sets the function name pattern: one expression per line, those starting
/// with `!` rejecting a line. To clear it, set `find_func` to `None`.
pub fn xdiff_set_find_func(xecfg: &mut XdEmitConf<'_>, value: &[u8], cflags: i32) {
    let mut regs = Vec::new();
    let mut rest = Some(value);
    while let Some(value) = rest {
        let (line, tail) = match memchr(b'\n', value) {
            Some(ep) => (&value[..ep], Some(&value[ep + 1..])),
            None => (value, None),
        };
        let (negate, expression) = match line {
            [b'!', expression @ ..] => (true, expression),
            _ => (false, line),
        };
        if negate && tail.is_none() {
            die!("Last expression must not be negated: {}", b(value));
        }
        let Ok(re) = Regex::new(expression, cflags) else {
            die!("Invalid regexp to look for hunk header: {}", b(expression));
        };
        regs.push(FfReg { re, negate });
        rest = tail;
    }
    xecfg.find_func = Some(Box::new(move |line, buffer| ff_regexp(&regs, line, buffer)));
}

/// Returns a hash of the string s.
/// The `flags` given as XDF_WHITESPACE_FLAGS determine how white spaces
/// are treated for the hash.
pub fn xdiff_hash_string(s: &[u8], flags: u64) -> u64 {
    xdl_hash_record(s, flags).0
}

/// Compares two lines and returns whether they are deemed equal.
/// The `flags` given as XDF_WHITESPACE_FLAGS determine how white spaces
/// are treated for the comparison.
pub fn xdiff_compare_lines(l1: &[u8], l2: &[u8], flags: u64) -> bool {
    xdl_recmatch(l1, l2, flags)
}

pub fn parse_conflict_style_name(value: &[u8]) -> Option<i32> {
    match value {
        b"diff3" => Some(XDL_MERGE_DIFF3),
        b"zdiff3" => Some(XDL_MERGE_ZEALOUS_DIFF3),
        b"merge" => Some(0),
        _ => None,
    }
}

pub fn conflict_style_name(style: i32) -> &'static str {
    match style {
        XDL_MERGE_DIFF3 => "diff3",
        XDL_MERGE_ZEALOUS_DIFF3 => "zdiff3",
        _ => "merge",
    }
}

/// The value of `merge.conflictStyle`, or -1.
pub static GIT_XMERGE_STYLE: Int = Int::new(-1);

pub fn git_xmerge_config(var: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
    if var != b"merge.conflictstyle" {
        return git_default_config(var, value, kvi);
    }
    let Some(value) = value else { return config_error_nonbool(var) };
    let style = parse_conflict_style_name(value);
    GIT_XMERGE_STYLE.set(style.unwrap_or(-1));
    if style.is_none() {
        return error!("unknown style '{}' given for '{}'", b(value), b(var));
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::regex::REG_EXTENDED;

    fn hunks(a: &[u8], b: &[u8], ctxlen: i64) -> Vec<(i64, i64, i64, i64)> {
        let mut out = Vec::new();
        let xecfg = XdEmitConf { ctxlen, ..Default::default() };
        xdi_diff_hunks(a, b, &XpParam::default(), &xecfg, &mut |i1, n1, i2, n2| {
            out.push((i1, n1, i2, n2));
            0
        })
        .unwrap();
        out
    }

    #[test]
    fn common_tail_ends_on_a_complete_line() {
        let tail = b"0123456789\n".repeat(300);
        let (a, b) = ([b"a", &tail[..]].concat(), [b"bb", &tail[..]].concat());
        let (ta, tb) = trim_common_tail(&a, &b);
        assert!(ta.len() < a.len() && ta.ends_with(b"\n"));
        assert_eq!(a.len() - ta.len(), b.len() - tb.len());
        assert_eq!(trim_common_tail(b"a\n", b"b\n"), (&b"a\n"[..], &b"b\n"[..]));
        assert_eq!(hunks(&a, &b, 0), [(0, 1, 0, 1)]);
    }

    #[test]
    fn line_callback_can_stop_the_diff() {
        let line_fn = |lines: &mut Vec<Vec<u8>>, line: &[u8]| {
            lines.push(line.to_vec());
            lines.len() == 2
        };
        let mut lines = Vec::new();
        let xecfg = XdEmitConf::default();
        let ret = xdi_diff_outf(b"a\nb\n", b"c\nd\n", None, Some(&line_fn), &mut lines, &XpParam::default(), &xecfg);
        assert_eq!(ret, Err(XdiffError));
        assert_eq!(lines, [&b"@@ -1,2 +1,2 @@\n"[..], b"-a\n"]);
    }

    #[test]
    fn missing_newline_is_reported_as_separate_lines() {
        let mut lines: Vec<Vec<u8>> = Vec::new();
        let mut hunk = None;
        let mut data = (&mut lines, &mut hunk);
        xdi_diff_outf(
            b"a",
            b"b\n",
            Some(&|d: &mut (&mut Vec<Vec<u8>>, &mut Option<_>), a, b, c, e, _: &[u8]| *d.1 = Some((a, b, c, e))),
            Some(&|d, line| {
                d.0.push(line.to_vec());
                false
            }),
            &mut data,
            &XpParam::default(),
            &XdEmitConf::default(),
        )
        .unwrap();
        assert_eq!(hunk, Some((1, 1, 1, 1)));
        assert_eq!(lines, [&b"-a\n"[..], b"\\ No newline at end of file\n", b"+b\n"]);
    }

    #[test]
    fn find_func_uses_the_first_matching_expression() {
        let mut xecfg = XdEmitConf::default();
        xdiff_set_find_func(&mut xecfg, b"!^skip\n^fn ([a-z]+  )|^mod.*$", REG_EXTENDED);
        let f = xecfg.find_func.unwrap();
        let mut buf = [0; 5];
        assert_eq!(f(b"skip fn a\n", &mut buf), None);
        assert_eq!(f(b"nothing", &mut buf), None);
        assert_eq!(f(b"fn ab  x\r\n", &mut buf), Some(2));
        assert_eq!(&buf[..2], b"ab");
        assert_eq!(f(b"mod   name\n", &mut buf), Some(3));
    }
}
