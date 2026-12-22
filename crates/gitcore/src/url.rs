//! URL helpers. Ported from url.c.

use crate::cstdlib::at;
use crate::ctype::{isalnum, isdigit};
use crate::hex::hex2chr;
use crate::strbuf::complete;

/// The set of unreserved characters as per STD66 (RFC3986) is
/// '[A-Za-z0-9-._~]'. These characters are safe to appear in URI components
/// without percent-encoding.
pub fn is_rfc3986_unreserved(ch: u8) -> bool {
    isalnum(ch) || matches!(ch, b'-' | b'_' | b'.' | b'~')
}

/// This is a variant of [`is_rfc3986_unreserved`] that treats uppercase
/// letters as "reserved". This forces them to be percent-encoded, allowing
/// 'Foo' (%46oo) and 'foo' (foo) to be distinct on case-folding filesystems.
pub fn is_casefolding_rfc3986_unreserved(c: u8) -> bool {
    c.is_ascii_lowercase() || isdigit(c) || matches!(c, b'-' | b'.' | b'_' | b'~')
}

pub fn is_urlschemechar(first: bool, ch: u8) -> bool {
    // The set of valid URL schemes, as per STD66 (RFC3986) is
    // '[A-Za-z][A-Za-z0-9+.-]*'. But use slightly looser check of
    // '[A-Za-z0-9][A-Za-z0-9+.-]*' because earlier version of check used
    // '[A-Za-z0-9]+' so not to break any remote helpers.
    isalnum(ch) || (!first && matches!(ch, b'+' | b'-' | b'.'))
}

pub fn is_url(url: &[u8]) -> bool {
    // Is "scheme" part reasonable?
    if !is_urlschemechar(true, at(url, 0)) {
        return false;
    }
    // We've seen "scheme"; we want colon-slash-slash
    let scheme = url.iter().take_while(|&&c| is_urlschemechar(false, c)).count();
    url[scheme..].starts_with(b"://")
}

fn url_decode_internal(query: &mut &[u8], stop_at: &[u8], out: &mut Vec<u8>, decode_plus: bool) {
    let mut q = *query;
    while let Some((&c, rest)) = q.split_first() {
        if c == 0 {
            break;
        }
        if stop_at.contains(&c) {
            q = rest;
            break;
        }
        if c == b'%' {
            if let Some(val @ 1..) = hex2chr(rest) {
                out.push(val);
                q = &q[3..];
                continue;
            }
        }
        out.push(if decode_plus && c == b'+' { b' ' } else { c });
        q = rest;
    }
    *query = q;
}

/// `url_decode()` and `url_decode_mem()`: leaves the scheme undecoded.
pub fn url_decode(url: &[u8]) -> Vec<u8> {
    // Skip protocol part if present
    let colon = url.iter().position(|&c| c == b':').unwrap_or(0);
    let (scheme, mut rest) = url.split_at(colon);
    let mut out = scheme.to_vec();
    url_decode_internal(&mut rest, b"", &mut out, false);
    out
}

/// Similar to [`url_decode`], but doesn't assume there is a scheme followed by
/// a : at the start of the string. Instead, %-sequences before any : are also
/// parsed.
pub fn url_percent_decode(mut encoded: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    url_decode_internal(&mut encoded, b"", &mut out, false);
    out
}

/// Decodes up to `&` or `=`, which is consumed.
pub fn url_decode_parameter_name(query: &mut &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    url_decode_internal(query, b"&=", &mut out, true);
    out
}

/// Decodes up to `&`, which is consumed.
pub fn url_decode_parameter_value(query: &mut &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    url_decode_internal(query, b"&", &mut out, true);
    out
}

pub fn end_url_with_slash(buf: &mut Vec<u8>, url: &[u8]) {
    buf.extend_from_slice(url);
    complete(buf, b'/');
}

pub fn str_end_url_with_slash(url: &[u8]) -> Vec<u8> {
    let mut buf = Vec::new();
    end_url_with_slash(&mut buf, url);
    buf
}

/// DOS drive prefixes only exist on Windows, so they are not considered.
pub fn url_is_local_not_ssh(url: &[u8]) -> bool {
    // The first of the two decides.
    url.iter().find(|&&c| c == b':' || c == b'/') != Some(&b':')
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UrlScheme {
    /// The name does not match any scheme that Git knows about.
    Unknown,
    Local,
    File,
    Ssh,
    Git,
}

/// Identify the URL scheme by name.
pub fn url_get_scheme(name: &[u8]) -> UrlScheme {
    match name {
        // the combined forms are deprecated - do not use
        b"ssh" | b"git+ssh" | b"ssh+git" => UrlScheme::Ssh,
        b"git" => UrlScheme::Git,
        b"file" => UrlScheme::File,
        _ => UrlScheme::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoding() {
        assert_eq!(url_decode(b"a%41://x%41%zz%4%00+"), b"a%41://xA%zz%4%00+");
        assert_eq!(url_percent_decode(b"%41:%42"), b"A:B");
        let mut q: &[u8] = b"na%6de=v+1=2&next";
        assert_eq!(url_decode_parameter_name(&mut q), b"name");
        assert_eq!(url_decode_parameter_value(&mut q), b"v 1=2");
        assert_eq!(q, b"next");
    }

    #[test]
    fn classification() {
        assert!(is_url(b"http://x") && is_url(b"9p+x://"));
        assert!(!is_url(b"") && !is_url(b"+a://x") && !is_url(b"a_b://x") && !is_url(b"http:/x") && !is_url(b"host"));
        assert!(url_is_local_not_ssh(b"foo") && url_is_local_not_ssh(b"./a:b"));
        assert!(!url_is_local_not_ssh(b"host:a/b"));
        assert_eq!(str_end_url_with_slash(b"a"), b"a/");
        assert_eq!(str_end_url_with_slash(b"a/"), b"a/");
    }
}
