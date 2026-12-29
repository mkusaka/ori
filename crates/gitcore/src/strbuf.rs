//! Byte-buffer helpers. Ported from strbuf.c.
//!
//! `struct strbuf` maps to `Vec<u8>`; operations with a direct `Vec`
//! equivalent are not repeated here.

use crate::ctype::{isalnum, isspace};
use crate::date::{tm_to_time_t, tz_to_minutes};
use crate::gettext::Translated;
use crate::hex::hex2chr;
use crate::stdio::Stream;
use crate::usage::{b, errno, push_decoded, set_errno};
use crate::wrapper::{close, cstr, open, read_in_full, xread};
use std::fmt;

pub const ENCODE_SLASH: u32 = 1;
pub const ENCODE_HOST_AND_PORT: u32 = 2;

struct Sink<'a>(&'a mut Vec<u8>);

impl fmt::Write for Sink<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        push_decoded(self.0, s);
        Ok(())
    }
}

/// `strbuf_addf()`; restores raw bytes formatted through [`crate::usage::b`].
pub fn addf(sb: &mut Vec<u8>, args: fmt::Arguments<'_>) {
    let _ = fmt::write(&mut Sink(sb), args);
}

/// `strbuf_addf(&sb, fmt, ...)`.
#[macro_export]
macro_rules! addf {
    ($sb:expr, $($a:tt)*) => { $crate::strbuf::addf(&mut $sb, $crate::fmt!($($a)*)) };
}
/// `xstrfmt(fmt, ...)`, yielding `Vec<u8>`.
#[macro_export]
macro_rules! xstrfmt {
    ($($a:tt)*) => {{
        let mut v: Vec<u8> = Vec::new();
        $crate::strbuf::addf(&mut v, $crate::fmt!($($a)*));
        v
    }};
}

pub fn istarts_with(s: &[u8], prefix: &[u8]) -> bool {
    s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix)
}

/// `skip_to_optional_arg()`: matches `prefix` or `prefix=<arg>`. The outer
/// `None` is a mismatch, the inner one a missing argument.
pub fn skip_to_optional_arg<'a>(s: &'a [u8], prefix: &[u8]) -> Option<Option<&'a [u8]>> {
    match s.strip_prefix(prefix)? {
        [] => Some(None),
        [b'=', arg @ ..] => Some(Some(arg)),
        _ => None,
    }
}

pub fn rtrim(sb: &mut Vec<u8>) {
    while sb.last().is_some_and(|&c| isspace(c)) {
        sb.pop();
    }
}

pub fn ltrim(sb: &mut Vec<u8>) {
    let n = sb.iter().take_while(|&&c| isspace(c)).count();
    sb.drain(..n);
}

pub fn trim(sb: &mut Vec<u8>) {
    rtrim(sb);
    ltrim(sb);
}

pub fn trim_trailing_dir_sep(sb: &mut Vec<u8>) {
    while sb.last() == Some(&b'/') {
        sb.pop();
    }
}

pub fn trim_trailing_newline(sb: &mut Vec<u8>) {
    if sb.last() == Some(&b'\n') {
        sb.pop();
        if sb.last() == Some(&b'\r') {
            sb.pop();
        }
    }
}

/// `strbuf_split_buf()`: pieces keep their terminator; `max` 0 is unlimited.
pub fn split(s: &[u8], term: u8, max: usize) -> Vec<Vec<u8>> {
    if max > 0 {
        s.splitn(max, |&c| c == term)
            .scan(0, |pos, part| {
                let end = (*pos + part.len() + 1).min(s.len());
                let piece = &s[*pos..end];
                *pos = end;
                Some(piece)
            })
            .filter(|p| !p.is_empty())
            .map(<[u8]>::to_vec)
            .collect()
    } else {
        s.split_inclusive(|&c| c == term).map(<[u8]>::to_vec).collect()
    }
}

fn add_lines_1(out: &mut Vec<u8>, prefix: &[u8], buf: &[u8], space_after_prefix: bool) {
    for line in buf.split_inclusive(|&c| c == b'\n') {
        out.extend_from_slice(prefix);
        if space_after_prefix && line[0] != b'\n' && line[0] != b'\t' {
            out.push(b' ');
        }
        out.extend_from_slice(line);
    }
    complete_line(out);
}

pub fn add_lines(out: &mut Vec<u8>, prefix: &[u8], buf: &[u8]) {
    add_lines_1(out, prefix, buf, false);
}

pub fn add_commented_lines(out: &mut Vec<u8>, buf: &[u8], comment_prefix: &[u8]) {
    add_lines_1(out, comment_prefix, buf, true);
}

pub fn commented_addf(sb: &mut Vec<u8>, comment_prefix: &[u8], args: fmt::Arguments<'_>) {
    let mut buf = Vec::new();
    let incomplete = sb.last().is_some_and(|&c| c != b'\n');
    addf(&mut buf, args);
    add_commented_lines(sb, &buf, comment_prefix);
    if incomplete {
        sb.pop();
    }
}

pub fn complete(sb: &mut Vec<u8>, term: u8) {
    if sb.last().is_some_and(|&c| c != term) {
        sb.push(term);
    }
}

pub fn complete_line(sb: &mut Vec<u8>) {
    complete(sb, b'\n');
}

/// `strbuf_addchars()`: appends `n` copies of `c`.
pub fn addchars(sb: &mut Vec<u8>, c: u8, n: i32) {
    match usize::try_from(n) {
        Ok(n) => sb.resize(sb.len() + n, c),
        // C converts the count to a huge size_t.
        Err(_) => die!("you want to use way too much memory"),
    }
}

/// `strbuf_expand_step()`: copies literal text up to the next `%`, leaving
/// `format` just after it. Returns false once the format is exhausted.
pub fn expand_step(sb: &mut Vec<u8>, format: &mut &[u8]) -> bool {
    match format.iter().position(|&c| c == b'%') {
        Some(i) => {
            sb.extend_from_slice(&format[..i]);
            *format = &format[i + 1..];
            true
        }
        None => {
            sb.extend_from_slice(format);
            *format = &[];
            false
        }
    }
}

/// `strbuf_expand_literal()`: handles `%n` and `%xXX`; returns bytes consumed.
pub fn expand_literal(sb: &mut Vec<u8>, placeholder: &[u8]) -> usize {
    match placeholder.first() {
        Some(b'n') => {
            sb.push(b'\n');
            1
        }
        Some(b'x') => match hex2chr(&placeholder[1..]) {
            Some(ch) => {
                sb.push(ch);
                3
            }
            None => 0,
        },
        _ => 0,
    }
}

pub fn expand_bad_format(format: &[u8], command: &str) -> ! {
    if format.first() != Some(&b'(') {
        die!("bad {} format: element '{}' does not start with '('", command, b(format));
    }
    match format.iter().position(|&c| c == b')') {
        None => die!("bad {} format: element '{}' does not end in ')'", command, b(format)),
        Some(end) => die!("bad {} format: %{}", command, b(&format[..=end])),
    }
}

/// The part before the first NUL, which is what C sees as a string.
pub fn until_nul(s: &[u8]) -> &[u8] {
    s.iter().position(|&c| c == 0).map_or(s, |end| &s[..end])
}

pub fn addbuf_percentquote(dst: &mut Vec<u8>, src: &[u8]) {
    for &c in src {
        if c == b'%' {
            dst.push(b'%');
        }
        dst.push(c);
    }
}

pub fn add_percentencode(dst: &mut Vec<u8>, src: &[u8], flags: u32) {
    const URL_UNSAFE: &[u8] = b" <>\"%{}|\\^`:?#[]@!$&'()*+,;=";
    for &ch in src {
        let unsafe_ch = if flags & ENCODE_HOST_AND_PORT != 0 {
            !isalnum(ch) && !b"-.:[]".contains(&ch)
        } else {
            URL_UNSAFE.contains(&ch)
        };
        if ch <= 0x1f || ch >= 0x7f || (ch == b'/' && flags & ENCODE_SLASH != 0) || unsafe_ch {
            addf(dst, format_args!("%{ch:02X}"));
        } else {
            dst.push(ch);
        }
    }
}

pub fn addstr_urlencode(sb: &mut Vec<u8>, s: &[u8], allow: impl Fn(u8) -> bool) {
    for &ch in s {
        if allow(ch) {
            sb.push(ch);
        } else {
            addf(sb, format_args!("%{ch:02x}"));
        }
    }
}

pub fn addstr_xml_quoted(sb: &mut Vec<u8>, s: &[u8]) {
    for &c in s {
        match c {
            b'"' => sb.extend_from_slice(b"&quot;"),
            b'<' => sb.extend_from_slice(b"&lt;"),
            b'>' => sb.extend_from_slice(b"&gt;"),
            b'&' => sb.extend_from_slice(b"&amp;"),
            _ => sb.push(c),
        }
    }
}

/// `strbuf_read()`: appends everything up to EOF; on error the buffer keeps
/// its previous contents and -1 is returned.
pub fn read(sb: &mut Vec<u8>, fd: i32, hint: usize) -> isize {
    let old = sb.len();
    let mut chunk = if hint > 0 { hint + 1 } else { 8192 };
    loop {
        let len = sb.len();
        sb.resize(len + chunk, 0);
        let got = read_in_full(fd, &mut sb[len..]);
        if got < 0 {
            sb.truncate(old);
            return -1;
        }
        sb.truncate(len + got as usize);
        if (got as usize) < chunk {
            return (sb.len() - old) as isize;
        }
        chunk = (chunk * 2).min(1 << 20);
    }
}

pub fn read_once(sb: &mut Vec<u8>, fd: i32, hint: usize) -> isize {
    let len = sb.len();
    sb.resize(len + if hint > 0 { hint } else { 8192 }, 0);
    let n = xread(fd, &mut sb[len..]);
    sb.truncate(len + n.max(0) as usize);
    n
}

pub fn read_file(sb: &mut Vec<u8>, path: &[u8]) -> isize {
    let fd = open(path, libc::O_RDONLY, 0);
    if fd < 0 {
        return -1;
    }
    let len = read(sb, fd, 0);
    let saved = errno();
    close(fd);
    if len < 0 {
        set_errno(saved);
    }
    len
}

#[cfg(kani)]
mod proofs;
#[cfg(kani)]
use proofs::libc;

pub fn readlink(path: &[u8]) -> Option<Vec<u8>> {
    const MAXLINK: usize = 32767;
    let p = cstr(path);
    let mut size = 256;
    loop {
        let mut buf = vec![0u8; size];
        // SAFETY: valid C string and a buffer of `size` writable bytes.
        let n = unsafe { libc::readlink(p.as_ptr(), buf.as_mut_ptr().cast(), size) };
        if n < 0 {
            return None;
        }
        if (n as usize) < size {
            buf.truncate(n as usize);
            return Some(buf);
        }
        if size >= MAXLINK {
            return None;
        }
        size *= 2;
    }
}

/// `strbuf_getwholeline()`: replaces `sb`, keeping the terminator.
pub fn getwholeline(sb: &mut Vec<u8>, fp: &mut Stream, term: u8) -> bool {
    // The buffer keeps its contents then, which mailinfo depends on.
    if fp.eof() {
        return false;
    }
    set_errno(0);
    sb.clear();
    fp.read_until(term, sb)
}

/// `strbuf_getline_lf()` / `strbuf_getline_nul()`, depending on `term`.
pub fn getdelim(sb: &mut Vec<u8>, fp: &mut Stream, term: u8) -> bool {
    if !getwholeline(sb, fp, term) {
        return false;
    }
    if sb.last() == Some(&term) {
        sb.pop();
    }
    true
}

pub fn getdelim_strip_crlf(sb: &mut Vec<u8>, fp: &mut Stream, term: u8) -> bool {
    if !getwholeline(sb, fp, term) {
        return false;
    }
    if term == b'\n' {
        trim_trailing_newline(sb);
    }
    true
}

pub fn getline(sb: &mut Vec<u8>, fp: &mut Stream) -> bool {
    getdelim_strip_crlf(sb, fp, b'\n')
}

/// Reads a line and drops only the LF that ends it.
pub fn getline_lf(sb: &mut Vec<u8>, fp: &mut Stream) -> bool {
    if !getwholeline(sb, fp, b'\n') {
        return false;
    }
    if sb.last() == Some(&b'\n') {
        sb.pop();
    }
    true
}

/// Reads one byte at a time so nothing past the line is consumed.
pub fn getwholeline_fd(sb: &mut Vec<u8>, fd: i32, term: u8) -> bool {
    sb.clear();
    loop {
        let mut ch = [0];
        if xread(fd, &mut ch) <= 0 {
            return false;
        }
        sb.push(ch[0]);
        if ch[0] == term {
            return true;
        }
    }
}

/// The number and its unit, if there is one.
pub fn humanise_count(count: usize) -> (Translated, Translated) {
    let digits = |x: usize, unit: usize| tr!("{}.{:02}", (x / unit) as u32, x % unit / (unit / 100));
    match count {
        1_000_000_000.. => (digits(count.wrapping_add(5_000_000), 1_000_000_000), tr!("G")),
        1_000_000.. => (digits(count + 5000, 1_000_000), tr!("M")),
        1000.. => (digits(count + 5, 1000), tr!("k")),
        _ => (Translated(count.to_string().into_bytes()), Translated(Vec::new())),
    }
}

/// Per second.
pub const HUMANISE_RATE: u32 = 1 << 0;
/// With "B" instead of "byte" and "bytes".
pub const HUMANISE_COMPACT: u32 = 1 << 1;

pub fn humanise_bytes(bytes: i64, flags: u32) -> (Translated, Translated) {
    let rate = flags & HUMANISE_RATE != 0;
    if bytes > 1 << 30 {
        let frac = (bytes & ((1 << 30) - 1)) as u32 / 10_737_419;
        (tr!("{}.{:02}", (bytes >> 30) as u32, frac), if rate { tr!("GiB/s") } else { tr!("GiB") })
    } else if bytes > 1 << 20 {
        let x = (bytes + 5243) as u32;
        let frac = ((x & ((1 << 20) - 1)) * 100) >> 20;
        (tr!("{}.{:02}", x >> 20, frac), if rate { tr!("MiB/s") } else { tr!("MiB") })
    } else if bytes > 1 << 10 {
        let x = (bytes + 5) as u32;
        let frac = ((x & ((1 << 10) - 1)) * 100) >> 10;
        (tr!("{}.{:02}", x >> 10, frac), if rate { tr!("KiB/s") } else { tr!("KiB") })
    } else {
        let value = Translated((bytes as u32).to_string().into_bytes());
        let unit = match (flags & HUMANISE_COMPACT != 0, rate) {
            (true, true) => tr!("B/s"),
            (true, false) => tr!("B"),
            (false, true) => trn!(bytes as u64, "byte/s", "bytes/s"),
            (false, false) => trn!(bytes as u64, "byte", "bytes"),
        };
        (value, unit)
    }
}

pub fn add_humanised_bytes(sb: &mut Vec<u8>, bytes: i64, rate: bool) {
    let (value, unit) = humanise_bytes(bytes, if rate { HUMANISE_RATE } else { 0 });
    addf(sb, format_args!("{}", tr!("{} {}", value, unit)));
}

/// `strbuf_stripspace()`: trims trailing blanks, squeezes blank lines and
/// drops lines starting with `comment_prefix`.
pub fn stripspace(sb: &mut Vec<u8>, comment_prefix: Option<&[u8]>) {
    let mut out: Vec<u8> = Vec::with_capacity(sb.len() + 1);
    let mut empties = false;
    for line in sb.split_inclusive(|&c| c == b'\n') {
        if comment_prefix.is_some_and(|p| line.starts_with(p)) {
            continue;
        }
        let len = line.iter().rposition(|&c| !isspace(c)).map_or(0, |i| i + 1);
        if len == 0 {
            empties = true;
            continue;
        }
        if empties && !out.is_empty() {
            out.push(b'\n');
        }
        empties = false;
        out.extend_from_slice(&line[..len]);
        out.push(b'\n');
    }
    *sb = out;
}

/// `strbuf_addftime()`: appends `tm` formatted by strftime(3).
///
/// There is no portable way to pass timezone information to strftime, so we
/// handle %z and %Z here. Likewise '%s', because going back to an epoch time
/// requires knowing the zone.
///
/// Note that `tz_offset` is in the "[-+]HHMM" decimal form; this is what we
/// want for %z, but the computation for %s has to convert to number of
/// seconds.
pub fn addftime(sb: &mut Vec<u8>, mut fmt: &[u8], tm: &libc::tm, tz_offset: i32, suppress_tz_name: bool) {
    if fmt.is_empty() {
        return;
    }

    let mut munged_fmt = Vec::new();
    while expand_step(&mut munged_fmt, &mut fmt) {
        match fmt.first() {
            Some(b'%') => munged_fmt.extend_from_slice(b"%%"),
            Some(b's') => {
                let time = tm_to_time_t(tm).wrapping_sub(60 * i64::from(tz_to_minutes(tz_offset)));
                addf(&mut munged_fmt, format_args!("{}", time as u64));
            }
            Some(b'z') => addf(&mut munged_fmt, format_args!("{tz_offset:+05}")),
            Some(b'Z') if suppress_tz_name => (),
            _ => {
                munged_fmt.push(b'%');
                continue;
            }
        }
        fmt = &fmt[1..];
    }

    let old = sb.len();
    let mut try_format = |fmt: &[u8], hint: usize| {
        let fmt = cstr(fmt);
        sb.resize(old + hint, 0);
        // SAFETY: the buffer has `hint` writable bytes after `old`, the format
        // is a C string, and `tm_zone` is null or was set by the C library.
        let len = unsafe { libc::strftime(sb[old..].as_mut_ptr().cast(), hint, fmt.as_ptr(), tm) };
        sb.truncate(old + len);
        len
    };
    let mut hint = 128;
    if try_format(&munged_fmt, hint) == 0 {
        // strftime reports "0" if it could not fit the result in the buffer.
        // Unfortunately, it also reports "0" if the requested time string
        // takes 0 bytes. So our strategy is to munge the format so that the
        // output contains at least one character, and then drop the extra
        // character before returning.
        munged_fmt.push(b' ');
        loop {
            hint *= 2;
            if try_format(&munged_fmt, hint) != 0 {
                break;
            }
        }
        sb.pop(); // drop munged space
    }
}

pub fn strip_file_from_path(sb: &mut Vec<u8>) {
    let len = sb.iter().rposition(|&c| c == b'/').map_or(0, |i| i + 1);
    sb.truncate(len);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_keeps_terminators_and_honours_max() {
        assert_eq!(split(b"a:b:c", b':', 0), [&b"a:"[..], b"b:", b"c"]);
        assert_eq!(split(b"a:b:c", b':', 2), [&b"a:"[..], b"b:c"]);
        assert_eq!(split(b"a:", b':', 2), [&b"a:"[..]]);
        assert!(split(b"", b':', 0).is_empty());
    }

    #[test]
    fn stripspace_matches_upstream_rules() {
        let mut s = b"\n\n a \n\n\n# c\nb\t\n\n".to_vec();
        stripspace(&mut s, Some(b"#"));
        assert_eq!(s, b" a\n\nb\n");
    }

    #[test]
    fn commented_addf_continues_incomplete_line() {
        let mut s = b"x".to_vec();
        commented_addf(&mut s, b"#", format_args!("one\n\ntwo"));
        assert_eq!(s, b"x# one\n#\n# two");
    }
}
