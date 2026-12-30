//! RFC 2047 Q-encoding for mail headers. A phrase before an
//! address has a smaller literal alphabet than an unstructured subject.
use fori_core::{Error, Result};
use std::io::Write;

/// Skip blank lines, not indentation on the first nonblank line.
pub(super) fn skip_blank(mut raw: &[u8]) -> &[u8] {
    for line in raw.split_inclusive(|&c| c == b'\n') {
        if !line.trim_ascii_end().is_empty() {
            break;
        }
        raw = raw.split_at(line.len()).1;
    }
    raw
}

/// The series filename uses only the first line, even for a folded subject.
pub(super) fn subject(mut raw: &[u8], keep: bool, limit: usize) -> Result<(Vec<u8>, usize, &[u8])> {
    let mut title = Vec::new();
    let mut first = 0;
    for line in raw.split_inclusive(|&c| c == b'\n') {
        raw = raw.split_at(line.len()).1;
        let line = line.trim_ascii_end();
        if line.is_empty() {
            break;
        }
        if title.is_empty() {
            first = line.len();
        } else {
            title.push(if keep { b'\n' } else { b' ' });
        }
        if title.len().saturating_add(line.len()) > limit {
            return Err(Error::unsupported("oversized mail subject"));
        }
        title.extend_from_slice(line);
    }
    Ok((title, first, skip_blank(raw)))
}

// RFC 2047 folding treats non-UTF-8 text as individual bytes. Never emit an unchecked label.
pub(super) fn single_byte(charset: &[u8]) -> bool {
    [
        b"ascii".as_slice(),
        b"iso_8859-1",
        b"us-ascii",
        b"iso-8859-2",
        b"iso8859-2",
        b"windows-1252",
        b"cp1252",
        b"windows-1251",
        b"cp1251",
        b"koi8-r",
    ]
    .iter()
    .any(|label| charset.eq_ignore_ascii_case(label))
}

pub(super) fn utf8(charset: &[u8]) -> bool {
    charset.eq_ignore_ascii_case(b"utf8") || charset.eq_ignore_ascii_case(b"utf-8")
}

#[test]
fn malformed_bytes_do_not_hide_header_controls() -> Result<()> {
    let mut header = b"Subject: ".to_vec();
    for raw in [b"\xff\rBcc:", b"\xff\0Bcc:"] {
        assert!(field(&mut header, raw, false, true, b"UTF-8").is_err());
    }
    assert!(field(&mut header, b"\xff\nBcc:", true, true, b"UTF-8").is_err());
    field(&mut header, b"\xff\nBcc:", false, true, b"UTF-8")?;
    assert_eq!(header, b"Subject: =?UTF-8?q?=FF=0ABcc:?=");
    Ok(())
}

pub(super) fn field(header: &mut Vec<u8>, raw: &[u8], address: bool, encode: bool, charset: &[u8]) -> Result<()> {
    let multiline = raw.contains(&b'\n');
    if raw.contains(&b'\r') || multiline && (address || !encode) || raw.contains(&0) {
        return Err(Error::unsupported("control character in mail header"));
    }
    if !encode || !multiline && raw.is_ascii() && !raw.windows(2).any(|w| w == b"=?") {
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
        return Ok(());
    }
    let open = [b"=?".as_slice(), charset, b"?q?"].concat();
    let utf8 = utf8(charset);
    let mut rest = raw;
    header.extend_from_slice(&open);
    let mut width = header.rsplit(|&b| b == b'\n').next().map_or(0, <[u8]>::len);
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
                write!(header, "={byte:02X}").map_err(crate::output_error)?;
            }
        }
        width = width.saturating_add(size);
    }
    header.extend_from_slice(b"?=");
    Ok(())
}
