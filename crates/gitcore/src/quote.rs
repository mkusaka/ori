//! Quoting for shells, C-style names and other languages. Ported from
//! quote.c.

use crate::ctype::{isalnum, isspace};
use crate::path::relative_path;
use crate::stdio::Stream;
use std::sync::atomic::{AtomicBool, Ordering};

pub const CQUOTE_NODQ: u32 = 1;
pub const QUOTE_PATH_QUOTE_SP: u32 = 1;

/// `quote_path_fully`, set from core.quotePath.
pub static QUOTE_PATH_FULLY: AtomicBool = AtomicBool::new(true);

fn need_bs_quote(c: u8) -> bool {
    c == b'\'' || c == b'!'
}

pub fn sq_quote_buf(dst: &mut Vec<u8>, src: &[u8]) {
    dst.push(b'\'');
    for &c in src {
        if need_bs_quote(c) {
            dst.extend_from_slice(&[b'\'', b'\\', c, b'\'']);
        } else {
            dst.push(c);
        }
    }
    dst.push(b'\'');
}

/// Quotes only when the shell would need it.
pub fn sq_quote_buf_pretty(dst: &mut Vec<u8>, src: &[u8]) {
    if src.is_empty() {
        dst.extend_from_slice(b"''");
    } else if src.iter().all(|&c| isalnum(c) || b"+,-./:=@_^".contains(&c)) {
        dst.extend_from_slice(src);
    } else {
        sq_quote_buf(dst, src);
    }
}

/// Appends each argument quoted and preceded by a space.
pub fn sq_quote_argv<S: AsRef<[u8]>>(dst: &mut Vec<u8>, argv: &[S]) {
    for arg in argv {
        dst.push(b' ');
        sq_quote_buf(dst, arg.as_ref());
    }
}

pub fn sq_quote_argv_pretty<S: AsRef<[u8]>>(dst: &mut Vec<u8>, argv: &[S]) {
    if !argv.is_empty() {
        dst.push(b' ');
    }
    sq_append_quote_argv_pretty(dst, argv);
}

pub fn sq_append_quote_argv_pretty<S: AsRef<[u8]>>(dst: &mut Vec<u8>, argv: &[S]) {
    for (i, arg) in argv.iter().enumerate() {
        if i > 0 {
            dst.push(b' ');
        }
        sq_quote_buf_pretty(dst, arg.as_ref());
    }
}

/// `sq_dequote_step()`: dequotes one word. The second value is the rest of
/// the input, or `None` if it was consumed entirely.
pub fn sq_dequote_step(arg: &[u8]) -> Option<(Vec<u8>, Option<&[u8]>)> {
    let mut src = arg.strip_prefix(b"'")?;
    let mut out = Vec::new();
    loop {
        let end = src.iter().position(|&c| c == b'\'')?;
        out.extend_from_slice(&src[..end]);
        src = &src[end + 1..];
        match src {
            [] => return Some((out, None)),
            // A backslashed character is allowed outside of quotes only if it
            // needs escaping and quoting resumes right after it.
            [b'\\', c, b'\'', rest @ ..] if need_bs_quote(*c) => {
                out.push(*c);
                src = rest;
            }
            _ => return Some((out, Some(src))),
        }
    }
}

pub fn sq_dequote(arg: &[u8]) -> Option<Vec<u8>> {
    match sq_dequote_step(arg)? {
        (word, None) => Some(word),
        _ => None,
    }
}

/// `sq_dequote_to_strvec()`; false on malformed input.
pub fn sq_dequote_to_vec(arg: &[u8], out: &mut Vec<Vec<u8>>) -> bool {
    if arg.is_empty() {
        return true;
    }
    let mut next = Some(arg);
    while let Some(cur) = next {
        let Some((word, rest)) = sq_dequote_step(cur) else { return false };
        next = match rest {
            Some(r) => {
                let blanks = r.iter().take_while(|&&c| isspace(c)).count();
                if blanks == 0 {
                    return false;
                }
                Some(&r[blanks..])
            }
            None => None,
        };
        out.push(word);
    }
    true
}

/// `cq_lookup`: 1 is octal, 0 is octal if fully quoting, -1 is never.
fn cq_lookup(c: u8) -> i32 {
    match c {
        0x07 => b'a'.into(),
        0x08 => b'b'.into(),
        b'\t' => b't'.into(),
        b'\n' => b'n'.into(),
        0x0b => b'v'.into(),
        0x0c => b'f'.into(),
        b'\r' => b'r'.into(),
        b'"' => b'"'.into(),
        b'\\' => b'\\'.into(),
        0..=0x1f | 0x7f => 1,
        0x20..=0x7e => -1,
        0x80.. => 0,
    }
}

fn must_quote(c: u8, fully: bool) -> bool {
    cq_lookup(c) + i32::from(fully) > 0
}

fn needs_quotes(name: &[u8]) -> bool {
    let fully = QUOTE_PATH_FULLY.load(Ordering::Relaxed);
    name.iter().any(|&c| must_quote(c, fully))
}

/// `quote_c_style()` with a buffer: appends `name`, quoted if necessary.
/// Returns whether quoting was necessary.
pub fn quote_c_style(name: &[u8], out: &mut Vec<u8>, flags: u32) -> bool {
    if !needs_quotes(name) {
        out.extend_from_slice(name);
        return false;
    }
    let fully = QUOTE_PATH_FULLY.load(Ordering::Relaxed);
    let dq = flags & CQUOTE_NODQ == 0;
    if dq {
        out.push(b'"');
    }
    for &c in name {
        if !must_quote(c, fully) {
            out.push(c);
            continue;
        }
        out.push(b'\\');
        match cq_lookup(c) {
            e if e >= 0x20 => out.push(e as u8),
            _ => out.extend_from_slice(&[(c >> 6 & 3) + b'0', (c >> 3 & 7) + b'0', (c & 7) + b'0']),
        }
    }
    if dq {
        out.push(b'"');
    }
    true
}

pub fn quote_two_c_style(out: &mut Vec<u8>, prefix: &[u8], path: &[u8], flags: u32) {
    quote_c_style(&[prefix, path].concat(), out, flags);
}

pub fn write_name_quoted(name: &[u8], fp: &mut Stream, terminator: u8) {
    if terminator != 0 && needs_quotes(name) {
        let mut out = Vec::new();
        quote_c_style(name, &mut out, 0);
        fp.write(&out);
    } else {
        fp.write(name);
    }
    fp.putc(terminator);
}

pub fn write_name_quoted_relative(name: &[u8], prefix: Option<&[u8]>, fp: &mut Stream, terminator: u8) {
    write_name_quoted(&relative_path(name, prefix), fp, terminator);
}

/// Quotes a path relative to `prefix`.
pub fn quote_path(path: &[u8], prefix: Option<&[u8]>, flags: u32) -> Vec<u8> {
    let rel = relative_path(path, prefix);
    let force_dq = flags & QUOTE_PATH_QUOTE_SP != 0 && rel.contains(&b' ');
    let mut out = Vec::new();
    if force_dq {
        out.push(b'"');
    }
    quote_c_style(&rel, &mut out, if force_dq { CQUOTE_NODQ } else { 0 });
    if force_dq {
        out.push(b'"');
    }
    out
}

/// `unquote_c_style()`: `quoted` starts at the opening quote. Returns the
/// text and the input following the closing quote.
pub fn unquote_c_style(quoted: &[u8]) -> Option<(Vec<u8>, &[u8])> {
    let mut rest = quoted.strip_prefix(b"\"")?;
    let mut out = Vec::new();
    loop {
        let len = rest.iter().position(|&c| matches!(c, 0 | b'"' | b'\\'))?;
        out.extend_from_slice(&rest[..len]);
        if rest[len] == b'"' {
            return Some((out, &rest[len + 1..]));
        }
        if rest[len] == 0 {
            return None;
        }
        let (&ch, tail) = rest[len + 1..].split_first()?;
        rest = tail;
        out.push(match ch {
            b'a' => 7,
            b'b' => 8,
            b'f' => 12,
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'v' => 11,
            b'\\' | b'"' => ch,
            b'0'..=b'3' => {
                let &[d1 @ b'0'..=b'7', d2 @ b'0'..=b'7', ref tail @ ..] = rest else { return None };
                rest = tail;
                (ch - b'0') << 6 | (d1 - b'0') << 3 | (d2 - b'0')
            }
            _ => return None,
        });
    }
}

pub fn perl_quote_buf(sb: &mut Vec<u8>, src: &[u8]) {
    sb.push(b'\'');
    for &c in src {
        if c == b'\'' || c == b'\\' {
            sb.push(b'\\');
        }
        sb.push(c);
    }
    sb.push(b'\'');
}

pub fn python_quote_buf(sb: &mut Vec<u8>, src: &[u8]) {
    sb.push(b'\'');
    for &c in src {
        match c {
            b'\n' => sb.extend_from_slice(b"\\n"),
            b'\'' | b'\\' => sb.extend_from_slice(&[b'\\', c]),
            _ => sb.push(c),
        }
    }
    sb.push(b'\'');
}

pub fn tcl_quote_buf(sb: &mut Vec<u8>, src: &[u8]) {
    sb.push(b'"');
    for &c in src {
        match c {
            b'[' | b']' | b'{' | b'}' | b'$' | b'\\' | b'"' => sb.extend_from_slice(&[b'\\', c]),
            0x0c => sb.extend_from_slice(b"\\f"),
            b'\r' => sb.extend_from_slice(b"\\r"),
            b'\n' => sb.extend_from_slice(b"\\n"),
            b'\t' => sb.extend_from_slice(b"\\t"),
            0x0b => sb.extend_from_slice(b"\\v"),
            _ => sb.push(c),
        }
    }
    sb.push(b'"');
}

pub fn basic_regex_quote_buf(sb: &mut Vec<u8>, src: &[u8]) {
    let mut rest = src;
    if let [b'^', tail @ ..] = rest {
        sb.extend_from_slice(b"\\^");
        rest = tail;
    }
    if let [b'*', tail @ ..] = rest {
        sb.push(b'*');
        rest = tail;
    }
    for (i, &c) in rest.iter().enumerate() {
        if matches!(c, b'[' | b'.' | b'\\' | b'*') || (c == b'$' && i + 1 == rest.len()) {
            sb.push(b'\\');
        }
        sb.push(c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_quoting_round_trips() {
        for s in [&b"name"[..], b"a b", b"a'b", b"a!b", b"'!'", b"", b"\xff\n"] {
            let mut q = Vec::new();
            sq_quote_buf(&mut q, s);
            assert_eq!(sq_dequote(&q).as_deref(), Some(s));
        }
        let mut words = Vec::new();
        assert!(sq_dequote_to_vec(b"'a b'  'c'\\''d'", &mut words));
        assert_eq!(words, [&b"a b"[..], b"c'd"]);
        assert!(!sq_dequote_to_vec(b"'a''b'", &mut Vec::new()));
    }

    #[test]
    fn c_style_quoting_round_trips() {
        let all: Vec<u8> = (1..=255).collect();
        let mut q = Vec::new();
        assert!(quote_c_style(&all, &mut q, 0));
        assert_eq!(unquote_c_style(&q), Some((all, &b""[..])));
        let mut plain = Vec::new();
        assert!(!quote_c_style(b"a b", &mut plain, 0));
        assert_eq!(plain, b"a b");
        assert_eq!(unquote_c_style(b"\"\\400\""), None);
    }
}
