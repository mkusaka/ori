//! Git-compatible byte-oriented wildcard matching.
//!
//! Unlike UTF-8 glob libraries, Git matches pathname bytes and carries its
//! matching modes explicitly. `WM_PATHNAME` prevents a single `*` or `?` from
//! consuming `/`; component-bounded `**` keeps its Git-specific behavior.

pub const WM_PATHNAME: u32 = 1;
pub const WM_CASEFOLD: u32 = 2;

/// Match `text` against `pattern` using Git's wildmatch syntax and flags.
pub fn wildmatch(pattern: &[u8], text: &[u8], flags: u32) -> bool {
    let columns = text.len() + 1;
    let mut memo = vec![None; (pattern.len() + 1) * columns];
    matches_at(pattern, text, 0, 0, flags, columns, &mut memo)
}

/// String convenience wrapper around [`wildmatch`].
pub fn wildmatch_str(pattern: &str, text: &str, flags: u32) -> bool {
    wildmatch(pattern.as_bytes(), text.as_bytes(), flags)
}

fn matches_at(
    pattern: &[u8],
    text: &[u8],
    pi: usize,
    ti: usize,
    flags: u32,
    columns: usize,
    memo: &mut [Option<bool>],
) -> bool {
    let slot = pi * columns + ti;
    if let Some(result) = memo[slot] {
        return result;
    }

    let result = if pi == pattern.len() {
        ti == text.len()
    } else {
        match pattern[pi] {
            b'*' => {
                let mut after = pi + 1;
                while after < pattern.len() && pattern[after] == b'*' {
                    after += 1;
                }
                let many = after - pi;
                let pathname = flags & WM_PATHNAME != 0;
                let component_double_star = pathname
                    && many >= 2
                    && (pi == 0 || pattern[pi - 1] == b'/')
                    && (after == pattern.len() || pattern[after] == b'/');

                if component_double_star {
                    if after == pattern.len() {
                        // A terminal `/**` consumes the rest of the path.
                        true
                    } else {
                        // A component-bounded `**/` can skip zero or more
                        // complete path components. Try the empty case first,
                        // then every boundary after a slash.
                        let suffix = after + 1;
                        matches_at(pattern, text, suffix, ti, flags, columns, memo)
                            || (ti..text.len()).any(|end| {
                                text[end] == b'/'
                                    && matches_at(
                                        pattern,
                                        text,
                                        suffix,
                                        end + 1,
                                        flags,
                                        columns,
                                        memo,
                                    )
                            })
                    }
                } else {
                    // Consecutive ordinary stars are equivalent to one star.
                    // The memo table bounds the search to O(pattern * text).
                    let mut end = ti;
                    loop {
                        if matches_at(pattern, text, after, end, flags, columns, memo) {
                            break true;
                        }
                        if end == text.len() || (pathname && text[end] == b'/') {
                            break false;
                        }
                        end += 1;
                    }
                }
            }
            b'?' => {
                ti < text.len()
                    && (flags & WM_PATHNAME == 0 || text[ti] != b'/')
                    && matches_at(pattern, text, pi + 1, ti + 1, flags, columns, memo)
            }
            b'[' => {
                if let Some((end, matches)) = class_match(pattern, pi, text.get(ti).copied(), flags)
                {
                    matches && matches_at(pattern, text, end, ti + 1, flags, columns, memo)
                } else {
                    // Malformed or empty bracket expressions never match in
                    // wildmatch (pathspec has its own literal fallback).
                    false
                }
            }
            b'\\' => {
                if pi + 1 == pattern.len() {
                    false
                } else {
                    ti < text.len()
                        && byte_eq(pattern[pi + 1], text[ti], flags)
                        && matches_at(pattern, text, pi + 2, ti + 1, flags, columns, memo)
                }
            }
            expected => {
                ti < text.len()
                    && byte_eq(expected, text[ti], flags)
                    && matches_at(pattern, text, pi + 1, ti + 1, flags, columns, memo)
            }
        }
    };
    memo[slot] = Some(result);
    result
}

fn byte_eq(pattern: u8, text: u8, flags: u32) -> bool {
    if flags & WM_CASEFOLD != 0 {
        pattern.eq_ignore_ascii_case(&text)
    } else {
        pattern == text
    }
}

/// Parse a bracket expression and report its end and whether it matches the
/// candidate byte. `None` means that the expression is malformed.
fn class_match(
    pattern: &[u8],
    start: usize,
    candidate: Option<u8>,
    flags: u32,
) -> Option<(usize, bool)> {
    let mut body = start + 1;
    let negated = matches!(pattern.get(body), Some(b'!' | b'^'));
    if negated {
        body += 1;
    }

    let mut close = body;
    if pattern.get(close) == Some(&b']') {
        close += 1; // a leading closing bracket is a member
    }
    let mut found_close = false;
    while close < pattern.len() {
        if pattern[close] == b'\\' {
            close = (close + 2).min(pattern.len());
            continue;
        }
        if pattern[close] == b'['
            && pattern.get(close + 1) == Some(&b':')
            && let Some(end) = find_posix_class_end(pattern, close + 2)
            && end >= close + 2
        {
            close = end + 2;
            continue;
        }
        if pattern[close] == b']' {
            found_close = true;
            break;
        }
        close += 1;
    }
    if !found_close || close == body {
        return None;
    }

    let member_match = candidate.is_some_and(|value| {
        let mut at = body;
        let mut matched = false;
        while at < close {
            if pattern[at] == b'['
                && pattern.get(at + 1) == Some(&b':')
                && let Some(end) = find_posix_class_end(pattern, at + 2)
                && end >= at + 2
            {
                let name = &pattern[at + 2..end];
                if name.is_empty() || !known_posix_class(name) {
                    return false;
                }
                matched |= posix_class(name, value, flags);
                at = end + 2;
                continue;
            }

            let (first, next, _) = class_char(pattern, at, close);
            if next < close && pattern[next] == b'-' && next + 1 < close {
                let (last, after, _) = class_char(pattern, next + 1, close);
                matched |= range_contains(first, last, value, flags);
                at = after;
            } else {
                matched |= char_contains(first, value, flags);
                at = next;
            }
        }
        matched
    });

    let pathname_slash = flags & WM_PATHNAME != 0 && candidate == Some(b'/');
    Some((
        close + 1,
        candidate.is_some() && !pathname_slash && (member_match ^ negated),
    ))
}

fn find_posix_class_end(pattern: &[u8], mut at: usize) -> Option<usize> {
    while at + 1 < pattern.len() {
        if pattern[at] == b':' && pattern[at + 1] == b']' {
            return Some(at);
        }
        at += 1;
    }
    None
}

fn class_char(pattern: &[u8], at: usize, limit: usize) -> (u8, usize, bool) {
    if pattern[at] == b'\\' && at + 1 < limit {
        (pattern[at + 1], at + 2, true)
    } else {
        (pattern[at], at + 1, false)
    }
}

fn char_contains(member: u8, candidate: u8, flags: u32) -> bool {
    if flags & WM_CASEFOLD == 0 {
        member == candidate
    } else {
        member.eq_ignore_ascii_case(&candidate)
    }
}

fn range_contains(first: u8, last: u8, candidate: u8, flags: u32) -> bool {
    let within = |byte: u8| first <= byte && byte <= last;
    if flags & WM_CASEFOLD == 0 {
        within(candidate)
    } else {
        within(candidate)
            || within(candidate.to_ascii_lowercase())
            || within(candidate.to_ascii_uppercase())
    }
}

fn known_posix_class(name: &[u8]) -> bool {
    matches!(
        name,
        b"alnum"
            | b"alpha"
            | b"blank"
            | b"cntrl"
            | b"digit"
            | b"graph"
            | b"lower"
            | b"print"
            | b"punct"
            | b"space"
            | b"upper"
            | b"xdigit"
    )
}

fn posix_class(name: &[u8], candidate: u8, flags: u32) -> bool {
    let test = |byte: u8| match name {
        b"alnum" => byte.is_ascii_alphanumeric(),
        b"alpha" => byte.is_ascii_alphabetic(),
        b"blank" => matches!(byte, b' ' | b'\t'),
        b"cntrl" => byte.is_ascii_control(),
        b"digit" => byte.is_ascii_digit(),
        b"graph" => byte.is_ascii_graphic(),
        b"lower" => byte.is_ascii_lowercase(),
        b"print" => byte.is_ascii_graphic() || byte == b' ',
        b"punct" => byte.is_ascii_punctuation(),
        b"space" => byte.is_ascii_whitespace(),
        b"upper" => byte.is_ascii_uppercase(),
        b"xdigit" => byte.is_ascii_hexdigit(),
        _ => false,
    };
    test(candidate)
        || (flags & WM_CASEFOLD != 0
            && matches!(name, b"upper" | b"lower")
            && (test(candidate.to_ascii_lowercase()) || test(candidate.to_ascii_uppercase())))
}
