//! RFC 2047 Q-encoding for UTF-8 mail headers. A phrase before an
//! address has a smaller literal alphabet than an unstructured subject.
use fori_core::{Error, Result};
use std::io::Write;

pub(super) fn field(header: &mut Vec<u8>, raw: &[u8], address: bool, encode: bool) -> Result<()> {
    if raw.contains(&b'\r') || raw.contains(&b'\n') || raw.contains(&0) {
        return Err(Error::unsupported("control character in mail header"));
    }
    if !encode || raw.is_ascii() && !raw.windows(2).any(|w| w == b"=?") {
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
    const OPEN: &[u8] = b"=?UTF-8?q?";
    let text = std::str::from_utf8(raw).map_err(|_| Error::unsupported("non-UTF-8 mail header"))?;
    header.extend_from_slice(OPEN);
    let mut width = header.rsplit(|&b| b == b'\n').next().map_or(0, <[u8]>::len);
    for c in text.chars() {
        let literal = if address {
            c.is_ascii_alphanumeric() || "!*+-/".contains(c)
        } else {
            c.is_ascii_graphic() && !"=?_".contains(c)
        };
        let size = if literal { 1 } else { 3 * c.len_utf8() };
        if width.saturating_add(size) > 74 {
            header.extend_from_slice(b"?=\n ");
            header.extend_from_slice(OPEN);
            width = OPEN.len() + 1;
        }
        if literal {
            header.push(c as u8);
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
