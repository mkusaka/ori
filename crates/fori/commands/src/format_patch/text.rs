//! RFC 2047 Q-encoding for mail headers. A phrase before an
//! address has a smaller literal alphabet than an unstructured subject.
use fori_core::{Error, Result};
use std::io::Write;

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
    let utf8 = charset == b"UTF-8";
    let latin;
    let text = if utf8 {
        std::str::from_utf8(raw).map_err(|_| Error::unsupported("non-UTF-8 mail header"))?
    } else {
        latin = raw.iter().copied().map(char::from).collect::<String>();
        &latin
    };
    header.extend_from_slice(&open);
    let mut width = header.rsplit(|&b| b == b'\n').next().map_or(0, <[u8]>::len);
    for c in text.chars() {
        let literal = if address {
            c.is_ascii_alphanumeric() || "!*+-/".contains(c)
        } else {
            c.is_ascii_graphic() && !"=?_".contains(c)
        };
        let size = if literal {
            1
        } else if utf8 {
            3 * c.len_utf8()
        } else {
            3
        };
        if width.saturating_add(size) > 74 {
            header.extend_from_slice(b"?=\n ");
            header.extend_from_slice(&open);
            width = open.len() + 1;
        }
        if literal {
            header.push(c as u8);
        } else if !utf8 {
            write!(header, "={:02X}", c as u8).map_err(crate::output_error)?;
        } else {
            for byte in c.encode_utf8(&mut [0; 4]).as_bytes() {
                write!(header, "={byte:02X}").map_err(crate::output_error)?;
            }
        }
        width = width.saturating_add(size);
    }
    header.extend_from_slice(b"?=");
    Ok(())
}
