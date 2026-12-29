use fori_core::{Error, Result};
use std::borrow::Cow;

pub(super) fn charset(name: &[u8]) -> Result<()> {
    if [b"UTF-8".as_slice(), b"UTF8", b"us-ascii", b"ascii"].iter().any(|v| name.eq_ignore_ascii_case(v)) {
        Ok(())
    } else {
        Err(Error::unsupported("mail character set"))
    }
}
pub(crate) fn latin1(name: &[u8]) -> bool {
    [b"iso8859-1".as_slice(), b"iso-8859-1", b"latin1", b"iso_8859-1"].iter().any(|n| name.eq_ignore_ascii_case(n))
}

pub(super) fn recode(name: &[u8], bytes: &mut Vec<u8>, start: usize, opts: &super::Options) -> Result<()> {
    if opts.no_convert || name.is_empty() || opts.latin1 && latin1(name) {
        return Ok(());
    }
    let input = bytes.get(start..).unwrap_or_default();
    let text = if charset(name).is_ok() {
        if !opts.latin1 || input.is_ascii() {
            return Ok(());
        }
        if name.eq_ignore_ascii_case(b"ascii") || name.eq_ignore_ascii_case(b"us-ascii") {
            return Err(Error::unsupported("non-ASCII mail text labelled ASCII"));
        }
        Cow::Borrowed(std::str::from_utf8(input).map_err(|_| Error::unsupported("invalid UTF-8 mail text"))?)
    } else if latin1(name) {
        Cow::Owned(input.iter().copied().map(char::from).collect::<String>())
    } else {
        let codec = encoding_rs::Encoding::for_label_no_replacement(name)
            .filter(|c| c.is_ascii_compatible() || *c == encoding_rs::ISO_2022_JP)
            .ok_or_else(|| Error::unsupported("mail character set"))?;
        codec
            .decode_without_bom_handling_and_without_replacement(input)
            .ok_or_else(|| Error::invalid("invalid mail encoding"))?
    };
    let encoded = if opts.latin1 {
        // ISO-8859-1 maps bytes directly, unlike the Windows-1252 web alias.
        text.chars()
            .map(u8::try_from)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| Error::unsupported("mail text outside ISO-8859-1"))?
    } else {
        text.into_owned().into_bytes()
    };
    bytes.truncate(start);
    bytes.extend_from_slice(&encoded);
    Ok(())
}
fn quoted(mut data: &[u8], header: bool, out: &mut Vec<u8>) {
    while let Some((&b, tail)) = data.split_first() {
        data = tail;
        if b == b'=' {
            if let Some(rest) = tail.strip_prefix(b"\n").or_else(|| tail.strip_prefix(b"\r\n")) {
                data = rest;
                continue;
            }
            if let Some((hex, rest)) = tail.split_at_checked(2)
                && let Some(byte) = std::str::from_utf8(hex).ok().and_then(|v| u8::from_str_radix(v, 16).ok())
            {
                out.push(byte);
                data = rest;
                continue;
            }
        }
        out.push(if header && b == b'_' { b' ' } else { b });
    }
}
fn base64(input: &[u8], out: &mut Vec<u8>) {
    let (mut bits, mut buf) = (0, 0u16);
    for &b in input {
        let digit = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => continue,
        };
        buf = (buf << 6) | u16::from(digit);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
}
pub(super) fn body<'a>(input: &'a [u8], encoding: &[u8]) -> Result<Cow<'a, [u8]>> {
    let mut result = Vec::new();
    if encoding.eq_ignore_ascii_case(b"base64") {
        base64(input, &mut result);
    } else if encoding.eq_ignore_ascii_case(b"quoted-printable") {
        quoted(input, false, &mut result);
    } else if [b"".as_slice(), b"7bit", b"8bit", b"binary"].iter().any(|e| encoding.eq_ignore_ascii_case(e)) {
        return Ok(Cow::Borrowed(input));
    } else {
        return Err(Error::unsupported("mail transfer encoding"));
    }
    Ok(Cow::Owned(result))
}
pub(super) fn header(mut input: &[u8], opts: &super::Options, field: &str) -> Result<Vec<u8>> {
    let mut result = Vec::new();
    let mut adjacent = false;
    while let Some(at) = input.windows(2).position(|s| s == b"=?") {
        let (gap, word) = input.split_at(at);
        let Some(rest) = word.strip_prefix(b"=?") else {
            break;
        };
        let mut fields = rest.splitn(3, |&c| c == b'?');
        let (Some(cs), Some(code), Some(data)) = (fields.next(), fields.next(), fields.next()) else {
            break;
        };
        let Some(end) = data.windows(2).position(|s| s == b"?=") else {
            break;
        };
        if !adjacent || !gap.trim_ascii().is_empty() {
            result.extend_from_slice(gap);
        }
        let start = result.len();
        let (encoded, tail) = data.split_at(end);
        if code.eq_ignore_ascii_case(b"B") {
            base64(encoded, &mut result);
        } else if code.eq_ignore_ascii_case(b"Q") {
            quoted(encoded, true, &mut result);
        } else {
            return Err(Error::unsupported("mail encoded word"));
        }
        recode(cs, &mut result, start, opts)?;
        input = tail.strip_prefix(b"?=").unwrap_or_default();
        adjacent = true;
    }
    result.extend_from_slice(input);
    if field != "Subject" && result.contains(&0) {
        return Err(Error::invalid(format!("a NUL byte in '{field}' is not allowed")));
    }
    if result.contains(&b'\r') || field != "Subject" && result.contains(&b'\n') {
        return Err(Error::invalid("invalid mail header"));
    }
    Ok(result)
}
