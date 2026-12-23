//! Line ranges given with `-L`. Ported from line-range.c.

use crate::cstdlib::strtol;
use crate::ctype::isalpha;
use crate::read_cache::IndexState;
use crate::regex::{REG_NEWLINE, Regex};
use crate::usage::b;
use crate::userdiff::userdiff_find_by_path;
use crate::xdiff::XdEmitConf;
use crate::xdiff_interface::xdiff_set_find_func;

/// The text whose lines are chosen.
pub struct LineRangeFile<'a> {
    pub data: &'a [u8],
    /// `nth_line_cb`: the offset of a line, counted from 0. The line after the
    /// last one is the end of the data.
    pub nth_line: &'a dyn Fn(i64) -> usize,
    pub lines: i64,
}

/// The data from `start` up to the next NUL, where it ends for `regexec()`.
fn text_from(data: &[u8], start: usize) -> &[u8] {
    let text = data.get(start..).unwrap_or_default();
    &text[..text.iter().position(|&c| c == 0).unwrap_or(text.len())]
}

/// Parse one item in the -L option
///
/// `begin` is applicable only to relative range anchors. Absolute anchors
/// ignore this value.
///
/// When parsing "-L A,B", `parse_loc()` is called once for A and once for B.
///
/// When parsing A, `begin` must be a negative number, the absolute value of
/// which is the line at which relative start-of-range anchors should be
/// based. Beginning of file is represented by -1.
///
/// When parsing B, `begin` must be the positive line number immediately
/// following the line computed for A.
///
/// Returns the rest of the text. Without a file and a place for the result, the
/// item is only skipped.
fn parse_loc<'a>(mut spec: &'a [u8], ret: Option<(&LineRangeFile<'_>, &mut i64)>, mut begin: i64) -> &'a [u8] {
    // Allow "-L <something>,+20" to mean starting at <something>
    // for 20 lines, or "-L <something>,-5" for 5 lines ending at
    // <something>.
    if 1 <= begin && matches!(spec.first(), Some(b'+' | b'-')) {
        let (mut num, used) = strtol(&spec[1..]);
        if used == 0 {
            return spec;
        }
        if let Some((_, ret)) = ret {
            if num == 0 {
                die!("-L invalid empty range");
            }
            if spec[0] == b'-' {
                num = num.wrapping_neg();
            }
            *ret = if 0 < num { begin.wrapping_add(num - 2) } else { begin.wrapping_add(num).max(1) };
        }
        return &spec[1 + used..];
    }
    let (num, used) = strtol(spec);
    if used != 0 {
        if let Some((_, ret)) = ret {
            if num <= 0 {
                die!("-L invalid line number: {num}");
            }
            *ret = num;
        }
        return &spec[used..];
    }

    if begin < 0 {
        if spec.starts_with(b"^") {
            begin = 1;
            spec = &spec[1..];
        } else {
            begin = -begin;
        }
    }

    if !spec.starts_with(b"/") {
        return spec;
    }

    // it could be a regexp of form /.../
    let mut term = 1;
    while term < spec.len() && spec[term] != b'/' {
        term += if spec[term] == b'\\' { 2 } else { 1 };
    }
    if term >= spec.len() {
        return spec;
    }

    // in the scan-only case we are not interested in the regex
    let Some((file, ret)) = ret else { return &spec[term + 1..] };

    // try [spec+1 .. term-1] as regexp
    let pattern = &spec[1..term];
    begin -= 1; // input is in human terms
    let mut line = (file.nth_line)(begin);

    let mut found = [None];
    let reason = match Regex::new(pattern, REG_NEWLINE) {
        Err(reason) => reason,
        Ok(regexp) => match regexp.try_exec_buf(text_from(file.data, line), &mut found, 0) {
            Err(err) => regexp.error_text(err),
            Ok(_) => regexp.error_text(libc::REG_NOMATCH),
        },
    };
    let Some(found) = found[0] else {
        die!("-L parameter '{}' starting at line {}: {reason}", b(pattern), begin + 1);
    };

    let cp = line + found.start;
    while begin < file.lines {
        begin += 1;
        let nline = (file.nth_line)(begin);
        if line <= cp && cp < nline {
            *ret = begin;
            return &spec[term + 1..];
        }
        line = nline;
    }
    *ret = begin + 1;
    &spec[term + 1..]
}

fn match_funcname(xecfg: Option<&XdEmitConf<'_>>, line: &[u8]) -> bool {
    if let Some(find_func) = xecfg.and_then(|xecfg| xecfg.find_func.as_ref()) {
        return find_func(line, &mut [0; 1]).is_some();
    }
    line.first().is_some_and(|&c| isalpha(c) || c == b'_' || c == b'$')
}

/// Returns an offset in the data.
fn find_funcname_matching_regexp(
    xecfg: Option<&XdEmitConf<'_>>,
    data: &[u8],
    mut start: usize,
    regexp: &Regex,
) -> Option<usize> {
    loop {
        let text = text_from(data, start);
        if text.is_empty() {
            return None;
        }
        let mut found = [None];
        if let Err(err) = regexp.try_exec_buf(text, &mut found, 0) {
            die!("-L parameter: regexec() failed: {}", regexp.error_text(err));
        }
        let found = found[0]?;
        // determine extent of line matched
        let bol = text[..found.start].iter().rposition(|&c| c == b'\n').map_or(0, |i| i + 1);
        let eol = text[found.end..].iter().position(|&c| c == b'\n').map_or(text.len(), |i| found.end + i + 1);
        // is it a funcname line?
        if match_funcname(xecfg, &text[bol..eol]) {
            return Some(start + bol);
        }
        start += eol;
    }
}

/// Splits after `:<funcname>`. `None` if the name is empty.
fn split_funcname(arg: &[u8]) -> Option<(&[u8], &[u8])> {
    let arg = arg.strip_prefix(b"^").unwrap_or(arg);
    let mut term = 1;
    while term < arg.len() && arg[term] != b':' {
        if arg[term] == b'\\' && term + 1 < arg.len() {
            term += 1;
        }
        term += 1;
    }
    (term > 1).then(|| (&arg[1..term], &arg[term..]))
}

fn parse_range_funcname<'a>(
    arg: &'a [u8],
    file: &LineRangeFile<'_>,
    mut anchor: i64,
    path: &[u8],
    istate: Option<&IndexState>,
) -> Option<(&'a [u8], i64, i64)> {
    if arg.starts_with(b"^") {
        anchor = 1;
    }
    let (pattern, term) = split_funcname(arg)?;

    anchor -= 1; // input is in human terms
    let start = (file.nth_line)(anchor);

    let drv = userdiff_find_by_path(istate, path);
    let mut xecfg = None;
    if let Some(funcname) = drv.as_ref().and_then(|drv| drv.funcname.pattern.as_ref().map(|p| (p, drv.funcname.cflags)))
    {
        xdiff_set_find_func(xecfg.insert(XdEmitConf::default()), funcname.0, funcname.1);
    }

    let regexp =
        Regex::new(pattern, REG_NEWLINE).unwrap_or_else(|errbuf| die!("-L parameter '{}': {errbuf}", b(pattern)));

    let Some(p) = find_funcname_matching_regexp(xecfg.as_ref(), file.data, start, &regexp) else {
        die!("-L parameter '{}' starting at line {}: no match", b(pattern), anchor + 1);
    };
    let mut begin = 0;
    while p > (file.nth_line)(begin) {
        begin += 1;
    }

    if begin >= file.lines {
        die!("-L parameter '{}' matches at EOF", b(pattern));
    }

    let mut end = begin + 1;
    while end < file.lines {
        let line = &file.data[(file.nth_line)(end)..(file.nth_line)(end + 1)];
        if match_funcname(xecfg.as_ref(), line) {
            break;
        }
        end += 1;
    }

    // compensate for 1-based numbering
    Some((term, begin + 1, end))
}

fn is_funcname(arg: &[u8]) -> bool {
    arg.starts_with(b":") || arg.starts_with(b"^:")
}

/// `parse_range_arg()`: parse one item in an -L begin,end option w.r.t. the
/// file.
///
/// `anchor` is the 1-based line at which relative range specifications
/// should be anchored. Absolute ranges are unaffected by this value.
///
/// Returns the actual range.  The counting starts at 1, and 0 stands for a
/// missing number!  In case of error, which is `None`, the caller should show
/// the usage message.
pub fn parse_range_arg(
    arg: &[u8],
    file: &LineRangeFile<'_>,
    anchor: i64,
    path: &[u8],
    istate: Option<&IndexState>,
) -> Option<(i64, i64)> {
    let anchor = if anchor < 1 {
        1
    } else if anchor > file.lines {
        file.lines + 1
    } else {
        anchor
    };

    if is_funcname(arg) {
        let (rest, begin, end) = parse_range_funcname(arg, file, anchor, path, istate)?;
        return rest.is_empty().then_some((begin, end));
    }

    let (mut begin, mut end) = (0, 0);
    let mut arg = parse_loc(arg, Some((file, &mut begin)), -anchor);

    if let Some(rest) = arg.strip_prefix(b",") {
        arg = parse_loc(rest, Some((file, &mut end)), begin.wrapping_add(1));
    }

    if !arg.is_empty() {
        return None;
    }

    if begin != 0 && end != 0 && end < begin {
        (begin, end) = (end, begin);
    }
    Some((begin, end))
}

/// `skip_range_arg()`: scan past a range argument that could be parsed by
/// [`parse_range_arg`], to help the caller determine the start of the
/// filename in '-L n,m:file' syntax.
///
/// Returns the text after the 'n,m' part, or
/// `None` in case the argument is obviously malformed.
pub fn skip_range_arg(arg: &[u8]) -> Option<&[u8]> {
    if is_funcname(arg) {
        return split_funcname(arg).map(|(_, rest)| rest);
    }

    let arg = parse_loc(arg, None, -1);
    Some(arg.strip_prefix(b",").map_or(arg, |rest| parse_loc(rest, None, 0)))
}
