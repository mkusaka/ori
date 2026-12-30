//! Common mail formatting for log and format-patch.
use crate::{output_error, shortlog::wrap::Wrap};
use fori_core::{Error, Result};
use std::io::Write;

const HEADER: Wrap = Wrap { width: 78, first: 0, later: 1 };

fn last_line(bytes: &[u8]) -> usize {
    bytes.rsplit(|&b| b == b'\n').next().map_or(0, <[u8]>::len)
}

// Git pretty.c:pp_email_subject wraps the title, never the prefix or its trailing space.
pub(crate) fn subject(header: &mut Vec<u8>, title: &[u8], encode: bool, charset: &[u8]) -> Result<()> {
    if encoded(title, false, encode)? {
        return encode_field(header, title, false, charset);
    }
    let prefix = last_line(header);
    HEADER.write_after(header, title, prefix).map_err(output_error)
}

// The final sender may replace an earlier identity. Fold only after that choice,
// keeping the mailbox intact and counting its bytes after the last name line.
pub(crate) fn fold_from(header: &mut Vec<u8>, start: usize, encode: bool) -> Result<()> {
    let marker = b"\nFrom: ";
    let Some(offset) = header[start..].windows(marker.len()).position(|s| s == marker) else { return Ok(()) };
    let name = start + offset + marker.len();
    let end = header[name..].windows(2).position(|s| s[0] == b'\n' && s[1] != b' ').map_or(header.len(), |i| name + i);
    let Some(at) = header[name..end].windows(2).rposition(|s| s == b" <") else { return Ok(()) };
    let address = name + at;
    let encoded = encode && header[name..address].starts_with(b"=?");
    let limit = if encoded { 76 } else { 78 };
    if end - name + 6 <= limit && !header[name..address].contains(&b'\t') {
        return Ok(());
    }
    let tail = header.split_off(address);
    if !encoded {
        let text = header.split_off(name);
        HEADER.write_after(header, &text, 6).map_err(output_error)?;
    }
    if last_line(header) + (end - address) > limit {
        header.push(b'\n');
    }
    header.extend_from_slice(&tail);
    Ok(())
}

pub(crate) fn utf8(charset: &[u8]) -> bool {
    charset.eq_ignore_ascii_case(b"utf8") || charset.eq_ignore_ascii_case(b"utf-8")
}

fn encoded(raw: &[u8], address: bool, encode: bool) -> Result<bool> {
    let multiline = raw.contains(&b'\n');
    if raw.contains(&b'\r') || multiline && (address || !encode) || raw.contains(&0) {
        return Err(Error::unsupported("control character in mail header"));
    }
    Ok(encode && (multiline || !raw.is_ascii() || raw.windows(2).any(|w| w == b"=?")))
}

pub(crate) fn field(header: &mut Vec<u8>, raw: &[u8], address: bool, encode: bool, charset: &[u8]) -> Result<()> {
    if encoded(raw, address, encode)? {
        return encode_field(header, raw, address, charset);
    }
    if address && raw.iter().any(|c| b".<>@,;:\\\"()[]".contains(c)) {
        header.push(b'"');
        for &c in raw {
            if matches!(c, b'"' | b'\\') {
                header.push(b'\\');
            }
            header.push(c);
        }
        header.push(b'"');
    } else {
        header.extend_from_slice(raw);
    }
    Ok(())
}

// RFC 2047: a phrase before an address has a smaller literal alphabet than a subject.
fn encode_field(header: &mut Vec<u8>, raw: &[u8], address: bool, charset: &[u8]) -> Result<()> {
    let open = [b"=?".as_slice(), charset, b"?q?"].concat();
    let utf8 = utf8(charset);
    let mut rest = raw;
    header.extend_from_slice(&open);
    let mut width = last_line(header);
    while let Some(&first) = rest.first() {
        // Keep a valid scalar together when folding, but escape malformed bytes individually.
        let len = if utf8 && !first.is_ascii() {
            rest[..rest.len().min(4)]
                .utf8_chunks()
                .next()
                .and_then(|part| part.valid().chars().next())
                .map_or(1, char::len_utf8)
        } else {
            1
        };
        let (bytes, tail) = rest.split_at(len);
        rest = tail;
        let literal = if address {
            first.is_ascii_alphanumeric() || b"!*+-/".contains(&first)
        } else {
            first.is_ascii_graphic() && !b"=?_".contains(&first)
        };
        let size = if literal { 1 } else { 3 * len };
        if width.saturating_add(size) > 74 {
            header.extend_from_slice(b"?=\n ");
            header.extend_from_slice(&open);
            width = open.len() + 1;
        }
        if literal {
            header.push(first);
        } else {
            for byte in bytes {
                write!(header, "={byte:02X}").map_err(output_error)?;
            }
        }
        width = width.saturating_add(size);
    }
    header.extend_from_slice(b"?=");
    Ok(())
}

pub(crate) fn body(bytes: &[u8], mboxrd: bool, tabs: usize, out: &mut Vec<u8>) {
    for line in bytes.split_inclusive(|&b| b == b'\n') {
        let newline = line.ends_with(b"\n");
        let line = line.trim_ascii_end();
        if mboxrd {
            let mut start = line;
            while let Some(tail) = start.strip_prefix(b">") {
                start = tail;
            }
            if start.starts_with(b"From ") {
                out.push(b'>');
            }
        }
        super::expand(line, tabs, out);
        if newline {
            out.push(b'\n');
        }
    }
}
