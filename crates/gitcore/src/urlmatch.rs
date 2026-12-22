//! URL normalization and matching of `<section>.<url>.*` configuration.
//! Ported from urlmatch.c.

use crate::cstdlib::at;
use crate::ctype::{isalpha, isdigit};
use crate::hex::hex2chr;
use crate::url::{UrlScheme, is_url, url_decode, url_get_scheme, url_is_local_not_ssh};
use std::collections::BTreeMap;

fn is_scheme_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || b"+.-".contains(&c)
}

/// IPv6 literals need `[:]`.
fn is_host_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || b".-_[:]".contains(&c)
}

/// plus 0x00-0x1F,0x7F-0xFF
const URL_UNSAFE_CHARS: &[u8] = b" <>\"%{}|\\^`";
/// The general and sub delimiters: only allowed delims.
const URL_RESERVED: &[u8] = b":/?#[]@!$&'()*+,;=";

const BAD_SCHEME: &str = "invalid URL scheme name or missing '://' suffix";
const BAD_ESCAPE: &str = "invalid %XX escape sequence";
const NO_HOST: &str = "missing host and scheme is not 'file:'";
const FILE_PORT: &str = "a 'file:' URL may not have a port number";
const BAD_HOST: &str = "invalid characters in host name";
const BAD_PORT: &str = "invalid port number";
const BAD_DOTDOT: &str = "invalid '..' path segment";

/// A normalized URL and the location of its parts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UrlInfo {
    /// normalized url
    pub url: Vec<u8>,
    /// length of scheme name (excluding final :)
    pub scheme_len: usize,
    /// offset into url to start of user name (0 => none)
    pub user_off: usize,
    /// length of user name; if user_off != 0 but user_len == 0, an empty user
    /// name was given
    pub user_len: usize,
    /// offset into url to start of passwd (0 => none)
    pub passwd_off: usize,
    /// length of passwd; if passwd_off != 0 but passwd_len == 0, an empty
    /// passwd was given
    pub passwd_len: usize,
    /// offset into url to start of host name (0 => none)
    pub host_off: usize,
    /// length of host name; file urls may have host_len == 0
    pub host_len: usize,
    /// offset into url to start of port number (0 => none)
    pub port_off: usize,
    /// if a portnum is present (port_off != 0), it has this length (excluding
    /// the leading ':') starting from port_off (always 0 for file urls)
    pub port_len: usize,
    /// offset into url to the start of the url path; this will always point to
    /// a '/' character after the url has been normalized, except that
    /// [`url_parse`] skips it before a '~'
    pub path_off: usize,
    /// length of path portion excluding any trailing '?...' and '#...'
    /// portion; will always be >= 1
    pub path_len: usize,
}

impl UrlInfo {
    pub fn user(&self) -> Option<&[u8]> {
        (self.user_off != 0).then(|| &self.url[self.user_off..][..self.user_len])
    }

    pub fn passwd(&self) -> Option<&[u8]> {
        (self.passwd_off != 0).then(|| &self.url[self.passwd_off..][..self.passwd_len])
    }

    pub fn host(&self) -> &[u8] {
        &self.url[self.host_off..][..self.host_len]
    }

    pub fn port(&self) -> &[u8] {
        &self.url[self.port_off..][..self.port_len]
    }

    pub fn path(&self) -> &[u8] {
        &self.url[self.path_off..][..self.path_len]
    }
}

/// Append to `buf` the characters of `from` while unescaping characters that
/// do not need to be escaped and escaping characters that do. The set of
/// characters to escape (the complement of which is unescaped) are the RFC
/// 3986 unsafe characters (0x00-0x1F,0x7F-0xFF," <>\"#%{}|\\^`"). The
/// delimiters in `URL_RESERVED` will be left escaped if found that way, but
/// will not be escaped otherwise. If a %-escape sequence is encountered that
/// is not followed by 2 hexadecimal digits, the sequence is invalid and an
/// error will be returned.
///
/// Note that all %-escape sequences will be normalized to UPPERCASE as
/// indicated in RFC 3986. Alphanumerics and "-._~" will always be unescaped as
/// per RFC 3986.
fn append_normalized_escapes(buf: &mut Vec<u8>, mut from: &[u8]) -> Result<(), &'static str> {
    while let Some((&c, rest)) = from.split_first() {
        let mut ch = c;
        from = rest;
        let was_esc = ch == b'%';
        if was_esc {
            ch = hex2chr(from).ok_or(BAD_ESCAPE)?;
            from = &from[2..];
        }
        if ch <= 0x1f || ch >= 0x7f || URL_UNSAFE_CHARS.contains(&ch) || (was_esc && URL_RESERVED.contains(&ch)) {
            addf!(*buf, "%{ch:02X}");
        } else {
            buf.push(ch);
        }
    }
    Ok(())
}

fn match_host(url_info: &UrlInfo, pattern_info: &UrlInfo) -> bool {
    /// Splits off a component, and whether there was anything left.
    fn next<'a>(s: &mut &'a [u8]) -> &'a [u8] {
        let end = s.iter().position(|&c| c == b'.').unwrap_or(s.len());
        let token = &s[..end];
        *s = &s[(end + 1).min(s.len())..];
        token
    }
    let mut url = url_info.host();
    let mut pat = pattern_info.host();
    while !url.is_empty() && !pat.is_empty() {
        let (u, p) = (next(&mut url), next(&mut pat));
        // wildcard matches anything
        if p != b"*" && p != u {
            return false; // found an unmatch
        }
    }
    url.is_empty() && pat.is_empty()
}

/// Offset of the first of "/?#", or the end.
fn authority_end(s: &[u8]) -> usize {
    s.iter().position(|c| b"/?#".contains(c)).unwrap_or(s.len())
}

fn url_normalize_1(src: &[u8], allow_globs: bool) -> Result<UrlInfo, &'static str> {
    // Normalize url using the following rules:
    //
    // 1. Case-insensitive parts of url will be converted to lower case
    // 2. %-encoded characters that do not need to be will be unencoded
    // 3. Characters that are not %-encoded and must be will be encoded
    // 4. All %-encodings will be converted to upper case hexadecimal
    // 5. Leading 0s are removed from port numbers
    // 6. If the default port for the scheme is given it will be removed
    // 7. A path part (including empty) not starting with '/' has one added
    // 8. Any dot segments (. or ..) in the path are resolved and removed
    // 9. IPv6 host literals are allowed (but not normalized or validated)
    //
    // The rules are based on information in RFC 3986.
    //
    // Please note this function requires a full URL including a scheme and
    // host part (except for file: URLs which may have an empty host).
    //
    // This is NOT a URL validation function. Full URL validation is NOT
    // performed. Some invalid host names are passed through this function
    // undetected. However, most all other problems that make a URL invalid
    // will be detected (including a missing host for non file: URLs).

    let mut info = UrlInfo::default();
    let mut norm = Vec::with_capacity(src.len());

    // Copy lowercased scheme and :// suffix, %-escapes are not allowed
    // First character of scheme must be alphabetic
    let scheme_len = src.iter().take_while(|&&c| is_scheme_char(c)).count();
    if !isalpha(at(src, 0)) || !src[scheme_len..].starts_with(b"://") {
        return Err(BAD_SCHEME);
    }
    info.scheme_len = scheme_len;
    // Offset of the unprocessed part of the input.
    let mut url = scheme_len + 3;
    norm.extend(src[..url].iter().map(u8::to_ascii_lowercase));

    // Copy any username:password if present normalizing %-escapes
    let slash = url + authority_end(&src[url..]);
    if let Some(at_off) = src[url..slash].iter().position(|&c| c == b'@') {
        info.user_off = norm.len();
        if at_off > 0 {
            append_normalized_escapes(&mut norm, &src[url..url + at_off])?;
            match norm[info.user_off..].iter().position(|&c| c == b':') {
                Some(colon) => {
                    info.passwd_off = info.user_off + colon + 1;
                    info.passwd_len = norm.len() - info.passwd_off;
                    info.user_len = colon;
                }
                None => info.user_len = norm.len() - info.user_off,
            }
        }
        norm.push(b'@');
        url += at_off + 1;
    }

    // Copy the host part excluding any port part, no %-escapes allowed
    if matches!(src.get(url), None | Some(b':' | b'/' | b'?' | b'#')) {
        // Missing host invalid for all URL schemes except file
        if !norm.starts_with(b"file:") {
            return Err(NO_HOST);
        }
    } else {
        info.host_off = norm.len();
    }
    // The last ':' that is not part of a bracketed literal, or `slash`.
    let colon = match src[url..slash].iter().rposition(|&c| c == b':' || c == b']') {
        Some(i) if src[url + i] == b':' => url + i,
        _ => slash,
    };
    if colon < slash && info.host_off == 0 && colon + 1 != slash {
        // file: URLs may not have a port number
        return Err(FILE_PORT);
    }
    if !src[url..colon].iter().all(|&c| is_host_char(c) || (allow_globs && c == b'*')) {
        return Err(BAD_HOST);
    }
    norm.extend(src[url..colon].iter().map(u8::to_ascii_lowercase));
    url = colon;

    // Check the port part and copy if not the default (after removing any
    // leading 0s); no %-escapes allowed
    if colon < slash {
        // skip the ':' and leading 0s but not the last one if all 0s
        let digits = &src[colon + 1..slash];
        let zeros = digits.iter().take_while(|&&c| c == b'0').count();
        let port = if zeros == digits.len() && zeros > 0 { b"0" } else { &digits[zeros..] };
        let is_default = port.is_empty()
            || (port == b"80" && norm.starts_with(b"http:"))
            || (port == b"443" && norm.starts_with(b"https:"));
        if !is_default {
            // Port number must be all digits with leading 0s removed and since
            // all the protocols we deal with have a 16-bit port number it must
            // also be in the range 1..65535. 0 is not allowed because that
            // means "next available" on just about every system and therefore
            // cannot be used
            let pnum = port.iter().try_fold(0u16, |n, &c| {
                isdigit(c).then_some(())?;
                n.checked_mul(10)?.checked_add(u16::from(c - b'0'))
            });
            if matches!(pnum, None | Some(0)) {
                return Err(BAD_PORT);
            }
            norm.push(b':');
            info.port_off = norm.len();
            norm.extend_from_slice(port);
            info.port_len = port.len();
        }
        url = slash;
    }
    if info.host_off != 0 {
        info.host_len = norm.len() - info.host_off - if info.port_len != 0 { info.port_len + 1 } else { 0 };
    }

    // Now copy the path resolving any . and .. segments being careful not to
    // corrupt the URL by unescaping any delimiters, but do add an initial '/'
    // if it's missing and do normalize any %-escape sequences.
    info.path_off = norm.len();
    norm.push(b'/');
    if at(src, url) == b'/' {
        url += 1;
    }
    loop {
        let seg_start = norm.len();
        let next_slash = url + authority_end(&src[url..]);
        let mut skip_add_slash = false;

        // RFC 3689 indicates that any . or .. segments should be unescaped
        // before being checked for.
        append_normalized_escapes(&mut norm, &src[url..next_slash])?;

        if norm[seg_start..] == *b"." {
            // ignore a . segment; be careful not to remove initial '/'
            if seg_start == info.path_off + 1 {
                norm.truncate(norm.len() - 1);
                skip_add_slash = true;
            } else {
                norm.truncate(norm.len() - 2);
            }
        } else if norm[seg_start..] == *b".." {
            // ignore a .. segment and remove the previous segment; be careful
            // not to remove initial '/' from path
            let mut prev_slash = norm.len() - 3;
            if prev_slash == info.path_off {
                // invalid .. because no previous segment to remove
                return Err(BAD_DOTDOT);
            }
            loop {
                prev_slash -= 1;
                if norm[prev_slash] == b'/' {
                    break;
                }
            }
            if prev_slash == info.path_off {
                norm.truncate(prev_slash + 1);
                skip_add_slash = true;
            } else {
                norm.truncate(prev_slash);
            }
        }
        url = next_slash;
        // if the next char is not '/' done with the path
        if at(src, url) != b'/' {
            break;
        }
        url += 1;
        if !skip_add_slash {
            norm.push(b'/');
        }
    }
    info.path_len = norm.len() - info.path_off;

    // Now simply copy the rest, if any, only normalizing %-escapes and being
    // careful not to corrupt the URL by unescaping any delimiters.
    append_normalized_escapes(&mut norm, &src[url..])?;

    info.url = norm;
    Ok(info)
}

/// Normalizes `url`; on failure returns a brief reason.
pub fn url_normalize(url: &[u8]) -> Result<UrlInfo, &'static str> {
    url_normalize_1(url, false)
}

/// Like [`url_normalize`], but also allows '*' glob characters in the host
/// portion. Use this when normalizing URL patterns from user configuration.
///
/// Note that '*' is a valid path character per RFC 3986 (as a sub-delim), so
/// glob patterns using '*' in the path are also accepted.
pub fn url_normalize_pattern(url: &[u8]) -> Result<UrlInfo, &'static str> {
    url_normalize_1(url, true)
}

/// Parses any URL form Git accepts, including the scp-like `host:path`.
pub fn url_parse(url_orig: &[u8]) -> Result<UrlInfo, &'static str> {
    let find = |s: &[u8], from: usize, c: u8| s[from..].iter().position(|&x| x == c).map(|i| from + i);

    let mut url = if is_url(url_orig) { url_decode(url_orig) } else { url_orig.to_vec() };
    let mut scheme = UrlScheme::Local;

    if let Some(end) = url.windows(3).position(|w| w == b"://") {
        scheme = url_get_scheme(&url[..end]);
    } else if !url_is_local_not_ssh(&url) {
        scheme = UrlScheme::Ssh;
        url.splice(0..0, *b"ssh://");
        let host = b"ssh://".len();

        // Path starts after ':' in scp style SSH URLs.
        //
        // The host portion can begin with an optional "user@", and the host
        // itself can be wrapped in '[' ']' brackets. The bracket form is git's
        // legacy way of supporting:
        //
        //   - IPv6 literals: [::1]:repo
        //   - host:port pairs in the short form: [myhost:123]:src
        //   - Plain hostnames that happen to need bracketing: [host]:path
        //
        // Treat '[' followed by 0 or 1 inner colons as the host:port or plain
        // hostname form and strip the brackets so url_normalize sees
        // host[:port] natively. Two or more inner colons mark an IPv6 literal:
        // keep the brackets for url_normalize to recognize.
        //
        // The scp path separator is the ':' that follows the host part, and we
        // must skip over user@ and any '[...]' before searching.
        let host_start = find(&url, host, b'@').map_or(host, |i| i + 1);
        let bracket_end = if at(&url, host_start) == b'[' { find(&url, host_start, b']') } else { None };
        let separator = match bracket_end {
            None => find(&url, host_start, b':'),
            Some(end) => {
                let inner_colons = url[host_start..end].iter().filter(|&&c| c == b':').count();
                if inner_colons <= 1 {
                    url.remove(end);
                    url.remove(host_start);
                    Some(end - 1)
                } else {
                    find(&url, end + 1, b':')
                }
            }
        };
        match separator {
            Some(sep) if at(&url, sep + 1) == b'/' => {
                url.remove(sep);
            }
            // Upstream overwrites the terminator if nothing follows the ']'.
            Some(sep) if sep == url.len() => url.push(b'/'),
            Some(sep) => url[sep] = b'/',
            None => (),
        }
    }

    let mut info = url_normalize(&url)?;

    // Point path to ~ for URLs like this:
    //
    //     ssh://host.xz/~user/repo
    //     git://host.xz/~user/repo
    //     host.xz:~user/repo
    if matches!(scheme, UrlScheme::Git | UrlScheme::Ssh) && at(&info.url, info.path_off + 1) == b'~' {
        info.path_off += 1;
        info.path_len -= 1;
    }
    Ok(info)
}

/// url_prefix matches url if url_prefix is an exact match for url or it is a
/// prefix of url and the match ends on a path component boundary. Both url and
/// url_prefix are considered to have an implicit '/' on the end for matching
/// purposes if they do not already.
///
/// The return value is the length of the match in characters (including the
/// final '/' even if it's implicit) or 0 for no match.
fn url_match_prefix(url: &[u8], url_prefix: &[u8]) -> usize {
    if url_prefix.is_empty() || url_prefix == b"/" {
        return usize::from(matches!(url.first(), None | Some(b'/')));
    }
    let url_prefix = url_prefix.strip_suffix(b"/").unwrap_or(url_prefix);
    match url.strip_prefix(url_prefix) {
        Some([] | [b'/', ..]) => url_prefix.len() + 1,
        _ => 0,
    }
}

/// How specific a match is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UrlmatchItem {
    pub hostmatch_len: usize,
    pub pathmatch_len: usize,
    pub user_matched: bool,
}

/// url_prefix matches url if the scheme, host and port of url_prefix are the
/// same as those of url and the path portion of url_prefix is the same as the
/// path portion of url or it is a prefix that matches at a '/' boundary. If
/// url_prefix contains a user name, that must also exactly match the user name
/// in url.
///
/// If the user, host, port and path match in this fashion, the returned
/// `pathmatch_len` is the length of the path match including any implicit
/// final '/'. For example, "http://me@example.com/path" is matched by
/// "http://example.com" with a path length of 1.
fn match_urls(url: &UrlInfo, url_prefix: &UrlInfo) -> Option<UrlmatchItem> {
    // check the scheme
    if url.url[..url.scheme_len] != url_prefix.url[..url_prefix.scheme_len] {
        return None;
    }
    // check the user name if url_prefix has one
    let user_matched = url_prefix.user().is_some();
    if user_matched && url.user() != url_prefix.user() {
        return None; // url_prefix has a user but it's not a match
    }
    if !match_host(url, url_prefix) || url.port() != url_prefix.port() {
        return None;
    }
    // check the path
    let pathmatch_len = url_match_prefix(&url.url[url.path_off..], &url_prefix.url[url_prefix.path_off..]);
    (pathmatch_len != 0).then_some(UrlmatchItem { hostmatch_len: url_prefix.host_len, pathmatch_len, user_matched })
}

/// The default of [`UrlmatchCallbacks::select`].
pub fn cmp_matches(a: &UrlmatchItem, b: &UrlmatchItem) -> i32 {
    if a.hostmatch_len != b.hostmatch_len {
        if a.hostmatch_len < b.hostmatch_len { -1 } else { 1 }
    } else if a.pathmatch_len != b.pathmatch_len {
        if a.pathmatch_len < b.pathmatch_len { -1 } else { 1 }
    } else if a.user_matched != b.user_matched {
        if b.user_matched { -1 } else { 1 }
    } else {
        0
    }
}

/// The function pointers of `struct urlmatch_config`; the implementor takes
/// the place of `cb`. `C` is the `struct config_context` of the config code.
pub trait UrlmatchCallbacks<C: ?Sized> {
    /// `collect_fn`: receives `<section>.<key>` for each accepted value.
    fn collect(&mut self, var: &[u8], value: Option<&[u8]>, ctx: &C) -> i32;

    /// `cascade_fn`: receives variables outside of the section.
    fn cascade(&mut self, _var: &[u8], _value: Option<&[u8]>, _ctx: &C) -> i32 {
        0
    }

    /// `select_fn`: compare the two matches, the one just discovered and the
    /// existing best match and return a negative value if the found item is to
    /// be rejected or a non-negative value if it is to be accepted.
    fn select(&self, found: &UrlmatchItem, existing: &UrlmatchItem) -> i32 {
        cmp_matches(found, existing)
    }

    /// `fallback_match_fn`: allows e.g. for partial URLs; decides whether a
    /// pattern matches that is not a valid URL.
    fn fallback_match(&mut self, _url: &[u8]) -> bool {
        false
    }
}

/// `struct urlmatch_config` without its callbacks.
#[derive(Clone, Debug, Default)]
pub struct UrlmatchConfig {
    /// The best match so far for each key, sorted as in a `string_list`.
    pub vars: BTreeMap<Vec<u8>, UrlmatchItem>,
    /// `None` if the URL is not valid, which only ever matches through
    /// [`UrlmatchCallbacks::fallback_match`].
    pub url: Option<UrlInfo>,
    pub section: Vec<u8>,
    /// Restricts the collection to one key.
    pub key: Option<Vec<u8>>,
}

/// Processes one configuration variable; to be called for each of them.
pub fn urlmatch_config_entry<C: ?Sized>(
    var: &[u8],
    value: Option<&[u8]>,
    ctx: &C,
    collect: &mut UrlmatchConfig,
    cb: &mut impl UrlmatchCallbacks<C>,
) -> i32 {
    let Some(mut key) = var.strip_prefix(&collect.section[..]).and_then(|rest| rest.strip_prefix(b".")) else {
        return cb.cascade(var, value, ctx);
    };
    let mut matched = UrlmatchItem::default();
    if let Some(dot) = key.iter().rposition(|&c| c == b'.') {
        let config_url = &key[..dot];
        match url_normalize_1(config_url, true) {
            Ok(norm_info) => match collect.url.as_ref().and_then(|url| match_urls(url, &norm_info)) {
                Some(item) => matched = item,
                None => return 0,
            },
            Err(_) => {
                if !cb.fallback_match(config_url) {
                    return 0;
                }
            }
        }
        key = &key[dot + 1..];
    }

    if collect.key.as_ref().is_some_and(|k| k != key) {
        return 0;
    }

    if let Some(existing) = collect.vars.get(key) {
        if cb.select(&matched, existing) < 0 {
            // Our match is worse than the old one, we cannot use it.
            return 0;
        }
        // Otherwise, replace it with this one.
    }
    collect.vars.insert(key.to_vec(), matched);
    let synthkey = [&collect.section[..], b".", key].concat();
    cb.collect(&synthkey, value, ctx)
}

#[cfg(test)]
mod tests {
    use super::*;

    // The tables are ported from t/unit-tests/u-urlmatch-normalization.c.
    #[rustfmt::skip]
    const NORMALIZABLE: &[(&[u8], bool)] = &[
        (b"", false),
        (b"_", false),
        (b"scheme", false),
        (b"scheme:", false),
        (b"scheme:/", false),
        (b"scheme://", false),
        (b"file", false),
        (b"file:", false),
        (b"file:/", false),
        (b"file://", true),
        (b"://acme.co", false),
        (b"x_test://acme.co", false),
        (b"-test://acme.co", false),
        (b"0test://acme.co", false),
        (b"+test://acme.co", false),
        (b".test://acme.co", false),
        (b"schem%6e://", false),
        (b"x-Test+v1.0://acme.co", true),
        (b"scheme://user:pass@", false),
        (b"scheme://?", false),
        (b"scheme://#", false),
        (b"scheme:///", false),
        (b"scheme://:", false),
        (b"scheme://:555", false),
        (b"file://user:pass@", true),
        (b"file://?", true),
        (b"file://#", true),
        (b"file:///", true),
        (b"file://:", true),
        (b"file://:555", false),
        (b"scheme://user:pass@host", true),
        (b"scheme://@host", true),
        (b"scheme://%00@host", true),
        (b"scheme://%%@host", false),
        (b"scheme://host_", true),
        (b"scheme://user:pass@host/", true),
        (b"scheme://@host/", true),
        (b"scheme://host/", true),
        (b"scheme://host?x", true),
        (b"scheme://host#x", true),
        (b"scheme://host/@", true),
        (b"scheme://host?@x", true),
        (b"scheme://host#@x", true),
        (b"scheme://[::1]", true),
        (b"scheme://[::1]/", true),
        (b"scheme://hos%41/", false),
        (b"scheme://[invalid....:/", true),
        (b"scheme://invalid....:]/", true),
        (b"scheme://invalid....:[/", false),
        (b"scheme://invalid....:[", false),
        (b"xyz://q@some.host:", true),
        (b"xyz://q@some.host:456/", true),
        (b"xyz://q@some.host:0", false),
        (b"xyz://q@some.host:0000000", false),
        (b"xyz://q@some.host:0000001?", true),
        (b"xyz://q@some.host:065535#", true),
        (b"xyz://q@some.host:65535", true),
        (b"xyz://q@some.host:65536", false),
        (b"xyz://q@some.host:99999", false),
        (b"xyz://q@some.host:100000", false),
        (b"xyz://q@some.host:100001", false),
        (b"http://q@some.host:80", true),
        (b"https://q@some.host:443", true),
        (b"http://q@some.host:80/", true),
        (b"https://q@some.host:443?", true),
        (b"http://q@:8008", false),
        (b"http://:8080", false),
        (b"http://:", false),
        (b"xyz://q@some.host:456/", true),
        (b"xyz://[::1]:456/", true),
        (b"xyz://[::1]:/", true),
        (b"xyz://[::1]:000/", false),
        (b"xyz://[::1]:0%300/", false),
        (b"xyz://[::1]:0x80/", false),
        (b"xyz://[::1]:4294967297/", false),
        (b"xyz://[::1]:030f/", false),
        (b"http://x.y?%fg", false),
        (b"x://y/a/./b/.././../c/././.././..", false),
    ];

    #[rustfmt::skip]
    const NORMALIZED: &[(&[u8], &[u8])] = &[
        (b"AbCdeF://x.Y", b"abcdef://x.y/"),
        (b"http://x:800", b"http://x:800/"),
        (b"http://x:0800", b"http://x:800/"),
        (b"http://x:00000800", b"http://x:800/"),
        (b"http://x:065535", b"http://x:65535/"),
        (b"http://x:1", b"http://x:1/"),
        (b"http://x:80", b"http://x/"),
        (b"http://x:080", b"http://x/"),
        (b"http://x:000000080", b"http://x/"),
        (b"https://x:443", b"https://x/"),
        (b"https://x:0443", b"https://x/"),
        (b"https://x:000000443", b"https://x/"),
        (b"X://W/%7e%41^%3a", b"x://w/~A%5E%3A"),
        (b"X://W/:/?#[]@", b"x://w/:/?#[]@"),
        (b"X://W/$&()*+,;=", b"x://w/$&()*+,;="),
        (b"X://W/'", b"x://w/'"),
        (b"X://W?!", b"x://w/?!"),
        (b"x://q/\x01\x02\x03\x04\x05\x06\x07\x08\x0e\x0f\x10\x11\x12", b"x://q/%01%02%03%04%05%06%07%08%0E%0F%10%11%12"),
        (b"x://q/\x13\x14\x15\x16\x17\x18\x19\x1b\x1c\x1d\x1e\x1f\x7f", b"x://q/%13%14%15%16%17%18%19%1B%1C%1D%1E%1F%7F"),
        (b"x://q/\x80\x81\x82\x83\x84\x85\x86\x87\x88\x89\x8a\x8b\x8c\x8d\x8e\x8f", b"x://q/%80%81%82%83%84%85%86%87%88%89%8A%8B%8C%8D%8E%8F"),
        (b"x://q/\x90\x91\x92\x93\x94\x95\x96\x97\x98\x99\x9a\x9b\x9c\x9d\x9e\x9f", b"x://q/%90%91%92%93%94%95%96%97%98%99%9A%9B%9C%9D%9E%9F"),
        (b"x://q/\xa0\xa1\xa2\xa3\xa4\xa5\xa6\xa7\xa8\xa9\xaa\xab\xac\xad\xae\xaf", b"x://q/%A0%A1%A2%A3%A4%A5%A6%A7%A8%A9%AA%AB%AC%AD%AE%AF"),
        (b"x://q/\xb0\xb1\xb2\xb3\xb4\xb5\xb6\xb7\xb8\xb9\xba\xbb\xbc\xbd\xbe\xbf", b"x://q/%B0%B1%B2%B3%B4%B5%B6%B7%B8%B9%BA%BB%BC%BD%BE%BF"),
        (b"x://q/\xc0\xc1\xc2\xc3\xc4\xc5\xc6\xc7\xc8\xc9\xca\xcb\xcc\xcd\xce\xcf", b"x://q/%C0%C1%C2%C3%C4%C5%C6%C7%C8%C9%CA%CB%CC%CD%CE%CF"),
        (b"x://q/\xd0\xd1\xd2\xd3\xd4\xd5\xd6\xd7\xd8\xd9\xda\xdb\xdc\xdd\xde\xdf", b"x://q/%D0%D1%D2%D3%D4%D5%D6%D7%D8%D9%DA%DB%DC%DD%DE%DF"),
        (b"x://q/\xe0\xe1\xe2\xe3\xe4\xe5\xe6\xe7\xe8\xe9\xea\xeb\xec\xed\xee\xef", b"x://q/%E0%E1%E2%E3%E4%E5%E6%E7%E8%E9%EA%EB%EC%ED%EE%EF"),
        (b"x://q/\xf0\xf1\xf2\xf3\xf4\xf5\xf6\xf7\xf8\xf9\xfa\xfb\xfc\xfd\xfe\xff", b"x://q/%F0%F1%F2%F3%F4%F5%F6%F7%F8%F9%FA%FB%FC%FD%FE%FF"),
        (b"x://q/\xc2\x80\xdf\xbf\xe0\xa0\x80\xef\xbf\xbd\xf0\x90\x80\x80\xf0\xaf\xbf\xbd", b"x://q/%C2%80%DF%BF%E0%A0%80%EF%BF%BD%F0%90%80%80%F0%AF%BF%BD"),
        (b"x://%41%62(^):%70+d@foo", b"x://Ab(%5E):p+d@foo/"),
        (b"x://y/.", b"x://y/"),
        (b"x://y/./", b"x://y/"),
        (b"x://y/a/.", b"x://y/a"),
        (b"x://y/a/./", b"x://y/a/"),
        (b"x://y/.?", b"x://y/?"),
        (b"x://y/./?", b"x://y/?"),
        (b"x://y/a/.?", b"x://y/a?"),
        (b"x://y/a/./?", b"x://y/a/?"),
        (b"x://y/a/./b/.././../c", b"x://y/c"),
        (b"x://y/a/./b/../.././c/", b"x://y/c/"),
        (b"x://y/a/./b/.././../c/././.././.", b"x://y/"),
        (b"x://y/a/./?/././..", b"x://y/a/?/././.."),
        (b"x://y/%2e/", b"x://y/"),
        (b"x://y/%2E/", b"x://y/"),
        (b"x://y/a/%2e./", b"x://y/"),
        (b"x://y/b/.%2E/", b"x://y/"),
        (b"x://y/c/%2e%2E/", b"x://y/"),
    ];

    #[rustfmt::skip]
    const PARSED_PATHS: &[(&[u8], &[u8])] = &[
        (b"host:path", b"/path"),
        (b"user@host:path", b"/path"),
        (b"host:~user/repo", b"~user/repo"),
        (b"user@host:~user/repo", b"~user/repo"),
        (b"[host]:src", b"/src"),
        (b"[host:123]:src", b"/src"),
        (b"[::1]:repo", b"/repo"),
        (b"user@[::1]:repo", b"/repo"),
        (b"ssh://host/repo", b"/repo"),
        (b"ssh://host/~user/repo", b"~user/repo"),
        (b"git://host:9418/repo", b"/repo"),
        (b"git://host/~user/repo", b"~user/repo"),
        (b"ssh://[::1]:1234/repo", b"/repo"),
        (b"http://[2001:db8::1]/repo", b"/repo"),
        (b"ssh://host/~user/repo?q", b"~user/repo"),
        (b"ssh://host/~user/repo#frag", b"~user/repo"),
        (b"git://host/~user/repo?q", b"~user/repo"),
        (b"user@host:~user/repo?q", b"~user/repo"),
        (b"https://host/repo?q", b"/repo"),
        (b"https://host/repo#frag", b"/repo"),
    ];

    #[test]
    fn normalization() {
        for &(url, ok) in NORMALIZABLE {
            assert_eq!(url_normalize(url).is_ok(), ok, "{}", url.escape_ascii());
        }
        for &(url, expect) in NORMALIZED {
            assert_eq!(url_normalize(url).unwrap().url, expect, "{}", url.escape_ascii());
        }
    }

    #[test]
    fn parsing() {
        for &(url, path) in PARSED_PATHS {
            assert_eq!(url_parse(url).unwrap().path(), path, "{}", url.escape_ascii());
        }
    }

    fn info(url: &str) -> UrlInfo {
        url_normalize(url.as_bytes()).unwrap()
    }

    #[test]
    fn length() {
        assert_eq!(info("Http://%4d%65:%4d^%70@The.Host").url.len(), 25);
        assert_eq!(info("http://%41:%42@x.y/%61/").url.len(), 17);
        assert_eq!(info("http://@x.y/^").url.len(), 15);
    }

    /// "http://@foo" specifies an empty user name but does not specify a
    /// password. "http://foo" specifies neither a user name nor a password. So
    /// they should not be equivalent.
    #[test]
    fn equivalents() {
        for (a, b, equal) in [
            ("httP://x", "Http://X/", true),
            ("Http://%4d%65:%4d^%70@The.Host", "hTTP://Me:%4D^p@the.HOST:80/", true),
            ("https://@x.y/^", "httpS://x.y:443/^", false),
            ("https://@x.y/^", "httpS://@x.y:0443/^", true),
            ("https://@x.y/^/../abc", "httpS://@x.y:0443/abc", true),
            ("https://@x.y/^/..", "httpS://@x.y:0443/", true),
        ] {
            assert_eq!(info(a).url == info(b).url, equal, "{a} {b}");
        }
    }

    #[test]
    fn components() {
        let i = info("https://me:pw@Host.X:8443/a/b?q");
        assert_eq!((i.user(), i.passwd()), (Some(&b"me"[..]), Some(&b"pw"[..])));
        assert_eq!((i.host(), i.port(), i.path()), (&b"host.x"[..], &b"8443"[..], &b"/a/b"[..]));
    }

    struct Last(Vec<(Vec<u8>, Vec<u8>)>);

    impl UrlmatchCallbacks<()> for Last {
        fn collect(&mut self, var: &[u8], value: Option<&[u8]>, _: &()) -> i32 {
            self.0.push((var.to_vec(), value.unwrap_or_default().to_vec()));
            0
        }
        fn fallback_match(&mut self, url: &[u8]) -> bool {
            url == b"partial"
        }
    }

    fn best(url: &str, entries: &[(&str, &str)]) -> Option<String> {
        let mut config = UrlmatchConfig {
            url: url_normalize(url.as_bytes()).ok(),
            section: b"http".to_vec(),
            key: Some(b"x".to_vec()),
            ..Default::default()
        };
        let mut cb = Last(Vec::new());
        for (var, value) in entries {
            assert_eq!(urlmatch_config_entry(var.as_bytes(), Some(value.as_bytes()), &(), &mut config, &mut cb), 0);
        }
        cb.0.pop().map(|(var, value)| {
            assert_eq!(var, b"http.x");
            String::from_utf8(value).unwrap()
        })
    }

    #[test]
    fn config_precedence() {
        let entries = [
            ("http.x", "generic"),
            ("http.https://example.com/path.x", "path"),
            ("http.https://*.com.x", "glob"),
            ("http.https://me@example.com.x", "user"),
            ("http.https://example.com.x", "host"),
            ("http.partial.x", "partial"),
            ("http.x.y", "invalid pattern"),
            ("https.x", "other section"),
            ("http.y", "other key"),
        ];
        let e = &entries[..5];
        assert_eq!(best("https://example.com/path/repo", e).unwrap(), "path");
        assert_eq!(best("https://example.com/pathological", e).unwrap(), "host");
        assert_eq!(best("https://me@example.com/", e).unwrap(), "user");
        assert_eq!(best("https://other.com/", e).unwrap(), "glob");
        assert_eq!(best("http://example.com/", e).unwrap(), "generic");
        assert_eq!(best("nonsense", &entries[5..]).unwrap(), "partial");
        assert_eq!(best("nonsense", &entries[1..5]), None);
    }
}
