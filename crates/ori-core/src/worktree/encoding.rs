use std::ffi::{CString, c_char, c_void};
use std::io;

use crate::config::Config;
use crate::{Error, Result};

#[cfg(target_os = "macos")]
#[link(name = "iconv")]
unsafe extern "C" {
    fn iconv_open(to: *const c_char, from: *const c_char) -> *mut c_void;
    fn iconv(
        cd: *mut c_void,
        inbuf: *mut *mut c_char,
        inbytesleft: *mut usize,
        outbuf: *mut *mut c_char,
        outbytesleft: *mut usize,
    ) -> usize;
    fn iconv_close(cd: *mut c_void) -> i32;
}

#[cfg(not(target_os = "macos"))]
#[link(name = "c")]
unsafe extern "C" {
    fn iconv_open(to: *const c_char, from: *const c_char) -> *mut c_void;
    fn iconv(
        cd: *mut c_void,
        inbuf: *mut *mut c_char,
        inbytesleft: *mut usize,
        outbuf: *mut *mut c_char,
        outbytesleft: *mut usize,
    ) -> usize;
    fn iconv_close(cd: *mut c_void) -> i32;
}

const ICONV_FAILED: *mut c_void = usize::MAX as *mut c_void;

pub(super) fn clean(
    content: &[u8],
    encoding: &[u8],
    path: &[u8],
    config: &Config,
) -> Result<Vec<u8>> {
    let encoding =
        std::str::from_utf8(encoding).map_err(|_| conversion_error(path, encoding, b"UTF-8"))?;
    if encoding.is_empty() {
        return Ok(content.to_vec());
    }
    if matches!(encoding.to_ascii_uppercase().as_str(), "UTF-8" | "UTF8") {
        return std::str::from_utf8(content)
            .map(|_| content.to_vec())
            .map_err(|_| conversion_error(path, encoding.as_bytes(), b"UTF-8"));
    }

    let normalized = encoding.to_ascii_uppercase().replace('_', "-");
    let (source, body, must_have_bom, prohibited_bom) = match normalized.as_str() {
        "UTF-16" | "UTF-32" => (normalized.as_str(), content, true, false),
        "UTF-16LE-BOM" => (
            "UTF-16LE",
            strip_required_bom(content, b"\xff\xfe", path, encoding)?,
            true,
            false,
        ),
        "UTF-16BE-BOM" => (
            "UTF-16BE",
            strip_required_bom(content, b"\xfe\xff", path, encoding)?,
            true,
            false,
        ),
        "UTF-32LE-BOM" => (
            "UTF-32LE",
            strip_required_bom(content, b"\xff\xfe\0\0", path, encoding)?,
            true,
            false,
        ),
        "UTF-32BE-BOM" => (
            "UTF-32BE",
            strip_required_bom(content, b"\0\0\xfe\xff", path, encoding)?,
            true,
            false,
        ),
        "UTF-16LE" | "UTF-16BE" => (normalized.as_str(), content, false, true),
        "UTF-32LE" | "UTF-32BE" => (normalized.as_str(), content, false, true),
        _ => (encoding, content, false, false),
    };
    if must_have_bom && matches!(normalized.as_str(), "UTF-16" | "UTF-32") {
        let has_bom = if normalized == "UTF-16" {
            content.starts_with(b"\xff\xfe") || content.starts_with(b"\xfe\xff")
        } else {
            content.starts_with(b"\xff\xfe\0\0") || content.starts_with(b"\0\0\xfe\xff")
        };
        if !has_bom {
            return Err(Error::fatal(format!(
                "BOM is required in '{}' if encoded as {}",
                String::from_utf8_lossy(path),
                encoding
            )));
        }
    }
    if prohibited_bom {
        let has_bom = if normalized.starts_with("UTF-16") {
            content.starts_with(b"\xff\xfe") || content.starts_with(b"\xfe\xff")
        } else {
            content.starts_with(b"\xff\xfe\0\0") || content.starts_with(b"\0\0\xfe\xff")
        };
        if has_bom {
            let width = if normalized.starts_with("UTF-16") {
                "16"
            } else {
                "32"
            };
            return Err(Error::fatal(format!(
                "BOM is prohibited in '{}' if encoded as {}; use UTF-{width} as working-tree-encoding",
                String::from_utf8_lossy(path),
                encoding
            )));
        }
    }
    let decoded = iconv_convert(source, "UTF-8", body)
        .map_err(|_| conversion_error(path, encoding.as_bytes(), b"UTF-8"))?;
    if roundtrip_required(config, encoding) {
        if std::env::var_os("GIT_TRACE").is_some() {
            super::push_worktree_diagnostic(
                format!("trace: Checking roundtrip encoding for {encoding}\n").as_bytes(),
            );
        }
        let encoded = encode_from_utf8(&decoded, encoding)
            .map_err(|_| conversion_error(path, b"UTF-8", encoding.as_bytes()))?;
        if encoded != content {
            return Err(Error::fatal(format!(
                "encoding {} is not round-trip safe for '{}'",
                encoding,
                String::from_utf8_lossy(path)
            )));
        }
    }
    Ok(decoded)
}

pub(super) fn smudge(content: &[u8], encoding: &[u8], path: &[u8]) -> Result<Vec<u8>> {
    let encoding =
        std::str::from_utf8(encoding).map_err(|_| conversion_error(path, b"UTF-8", encoding))?;
    if encoding.is_empty() || matches!(encoding.to_ascii_uppercase().as_str(), "UTF-8" | "UTF8") {
        return Ok(content.to_vec());
    }
    encode_from_utf8(content, encoding)
        .map_err(|_| conversion_error(path, b"UTF-8", encoding.as_bytes()))
}

fn encode_from_utf8(content: &[u8], encoding: &str) -> std::io::Result<Vec<u8>> {
    let normalized = encoding.to_ascii_uppercase().replace('_', "-");
    let (target, bom) = match normalized.as_str() {
        "UTF-16" | "UTF-32" => (normalized.as_str(), None),
        "UTF-16LE-BOM" => ("UTF-16LE", Some(&b"\xff\xfe"[..])),
        "UTF-16BE-BOM" => ("UTF-16BE", Some(&b"\xfe\xff"[..])),
        "UTF-32LE-BOM" => ("UTF-32LE", Some(&b"\xff\xfe\0\0"[..])),
        "UTF-32BE-BOM" => ("UTF-32BE", Some(&b"\0\0\xfe\xff"[..])),
        _ => (encoding, None),
    };
    let mut output = iconv_convert("UTF-8", target, content)?;
    if let Some(bom) = bom {
        let mut with_bom = Vec::with_capacity(bom.len() + output.len());
        with_bom.extend_from_slice(bom);
        with_bom.append(&mut output);
        output = with_bom;
    }
    Ok(output)
}

fn iconv_convert(from: &str, to: &str, input: &[u8]) -> io::Result<Vec<u8>> {
    let from = CString::new(from).map_err(|_| io::Error::other("invalid encoding name"))?;
    let to = CString::new(to).map_err(|_| io::Error::other("invalid encoding name"))?;
    // iconv can expand single-byte input to four-byte Unicode and UTF-8 to
    // four-byte UTF-32. A generous bound avoids repeatedly reallocating for
    // ordinary large files while the loop still handles arbitrary expansion.
    let initial = input
        .len()
        .checked_mul(8)
        .and_then(|size| size.checked_add(64))
        .ok_or_else(|| io::Error::other("encoded content is too large"))?;
    let mut output = vec![0u8; initial.max(64)];
    let descriptor = unsafe { iconv_open(to.as_ptr(), from.as_ptr()) };
    if descriptor == ICONV_FAILED {
        return Err(io::Error::last_os_error());
    }
    let mut input_offset = 0usize;
    let mut output_offset = 0usize;
    let result = loop {
        let mut input_ptr = input[input_offset..].as_ptr() as *mut c_char;
        let mut input_left = input.len() - input_offset;
        let mut output_ptr = output[output_offset..].as_mut_ptr() as *mut c_char;
        let mut output_left = output.len() - output_offset;
        let converted = unsafe {
            iconv(
                descriptor,
                &mut input_ptr,
                &mut input_left,
                &mut output_ptr,
                &mut output_left,
            )
        };
        input_offset = input.len() - input_left;
        output_offset = output.len() - output_left;
        if converted != usize::MAX {
            break Ok(());
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::E2BIG) {
            output.resize(output.len().saturating_mul(2).max(output.len() + 64), 0);
            continue;
        }
        break Err(error);
    };
    unsafe {
        iconv_close(descriptor);
    }
    result?;
    output.truncate(output_offset);
    Ok(output)
}

fn strip_required_bom<'a>(
    content: &'a [u8],
    bom: &[u8],
    path: &[u8],
    encoding: &str,
) -> Result<&'a [u8]> {
    content.strip_prefix(bom).ok_or_else(|| {
        let width = if encoding.to_ascii_uppercase().contains("16") {
            "16"
        } else {
            "32"
        };
        Error::fatal(format!(
            "BOM is required in '{}' if encoded as {}; use UTF-{width}BE or UTF-{width}LE",
            String::from_utf8_lossy(path),
            encoding
        ))
    })
}

fn roundtrip_required(config: &Config, encoding: &str) -> bool {
    let checked = config
        .value("core.checkRoundtripEncoding")
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_ascii_uppercase)
                .collect::<Vec<_>>()
        })
        .unwrap_or_else(|| vec!["SHIFT-JIS".to_owned()]);
    checked
        .iter()
        .any(|value| value.eq_ignore_ascii_case(encoding))
}

fn conversion_error(path: &[u8], from: &[u8], to: &[u8]) -> Error {
    Error::fatal(format!(
        "failed to encode '{}' from {} to {}",
        String::from_utf8_lossy(path),
        String::from_utf8_lossy(from),
        String::from_utf8_lossy(to)
    ))
}
