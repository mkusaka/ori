//! Shell-style pattern matching. Ported from wildmatch.c.
//!
//! Do shell-style pattern matching for ?, \, [], and * characters.
//! It is 8bit clean.
//!
//! Written by Rich $alz, mirror!rs, Wed Nov 26 19:03:17 EST 1986.
//! Rich $alz is now <rsalz@bbn.com>.
//!
//! Modified by Wayne Davison to special-case '/' matching, to make '**'
//! work differently than '*', and to fix the character-class code.

/// The byte at `i` of a string that ends with NUL.
fn at(s: &[u8], i: usize) -> u8 { s.get(i).copied().unwrap_or(0) }
use crate::ctype::{is_glob_special, isalnum, isalpha, iscntrl, isdigit, isprint, ispunct, isspace};

pub const WM_CASEFOLD: u32 = 1;
pub const WM_PATHNAME: u32 = 2;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Wm {
    Match,
    NoMatch,
    AbortAll,
    AbortToStarstar,
}

/// Matches `pat[p..]` against `txt[t..]`; both read as NUL-terminated.
fn dowild(pat: &[u8], txt: &[u8], flags: u32) -> Wm {
    let casefold = flags & WM_CASEFOLD != 0;
    let pathname = flags & WM_PATHNAME != 0;
    let fold = |c: u8| if casefold { c.to_ascii_lowercase() } else { c };
    let (mut p, mut t) = (0, 0);

    while at(pat, p) != 0 {
        let mut p_ch = at(pat, p);
        let mut t_ch = at(txt, t);
        if t_ch == 0 && p_ch != b'*' {
            return Wm::AbortAll;
        }
        t_ch = fold(t_ch);
        p_ch = fold(p_ch);
        match p_ch {
            b'?' => {
                // Match anything but '/'.
                if pathname && t_ch == b'/' {
                    return Wm::NoMatch;
                }
            }
            b'*' => {
                p += 1;
                let match_slash;
                if at(pat, p) == b'*' {
                    let prev_p = p;
                    while at(pat, p) == b'*' {
                        p += 1;
                    }
                    if !pathname {
                        // without WM_PATHNAME, '*' == '**'
                        match_slash = true;
                    } else if (prev_p < 2 || pat[prev_p - 2] == b'/')
                        && (matches!(at(pat, p), 0 | b'/') || (at(pat, p) == b'\\' && at(pat, p + 1) == b'/'))
                    {
                        // Assuming we already match 'foo/' and are at
                        // <star star slash>, just assume it matches nothing
                        // and go ahead match the rest of the pattern with the
                        // remaining string. This helps make foo/**/bar match
                        // both foo/bar and foo/a/bar.
                        if at(pat, p) == b'/' && dowild(&pat[p + 1..], &txt[t..], flags) == Wm::Match {
                            return Wm::Match;
                        }
                        match_slash = true;
                    } else {
                        match_slash = false;
                    }
                } else {
                    match_slash = !pathname;
                }
                if at(pat, p) == 0 {
                    // Trailing "**" matches everything. Trailing "*" matches
                    // only if there are no more slash characters.
                    if !match_slash && txt[t..].contains(&b'/') {
                        return Wm::AbortToStarstar;
                    }
                    return Wm::Match;
                } else if !match_slash && at(pat, p) == b'/' {
                    // _one_ asterisk followed by a slash with WM_PATHNAME
                    // matches the next directory
                    match txt[t..].iter().position(|&c| c == b'/') {
                        None => return Wm::AbortAll,
                        // the slash is consumed by the top-level loop
                        Some(slash) => t += slash,
                    }
                } else {
                    while t_ch != 0 {
                        // Try to advance faster when an asterisk is followed
                        // by a literal. We know in this case that the string
                        // before the literal must belong to "*". If
                        // match_slash is false, do not look past the first
                        // slash as it cannot belong to '*'.
                        if !is_glob_special(at(pat, p)) {
                            p_ch = fold(at(pat, p));
                            loop {
                                t_ch = at(txt, t);
                                if t_ch == 0 || !(match_slash || t_ch != b'/') {
                                    break;
                                }
                                t_ch = fold(t_ch);
                                if t_ch == p_ch {
                                    break;
                                }
                                t += 1;
                            }
                            if t_ch != p_ch {
                                return if match_slash { Wm::AbortAll } else { Wm::AbortToStarstar };
                            }
                        }
                        let matched = dowild(&pat[p..], &txt[t..], flags);
                        if matched != Wm::NoMatch {
                            if !match_slash || matched != Wm::AbortToStarstar {
                                return matched;
                            }
                        } else if !match_slash && t_ch == b'/' {
                            return Wm::AbortToStarstar;
                        }
                        t += 1;
                        t_ch = at(txt, t);
                    }
                    return Wm::AbortAll;
                }
            }
            b'[' => {
                p += 1;
                p_ch = at(pat, p);
                let negated = matches!(p_ch, b'!' | b'^');
                if negated {
                    // Inverted character class.
                    p += 1;
                    p_ch = at(pat, p);
                }
                let mut prev_ch = 0;
                let mut matched = false;
                loop {
                    if p_ch == 0 {
                        return Wm::AbortAll;
                    }
                    if p_ch == b'\\' {
                        p += 1;
                        p_ch = at(pat, p);
                        if p_ch == 0 {
                            return Wm::AbortAll;
                        }
                        matched |= t_ch == p_ch;
                    } else if p_ch == b'-' && prev_ch != 0 && !matches!(at(pat, p + 1), 0 | b']') {
                        p += 1;
                        p_ch = at(pat, p);
                        if p_ch == b'\\' {
                            p += 1;
                            p_ch = at(pat, p);
                            if p_ch == 0 {
                                return Wm::AbortAll;
                            }
                        }
                        let range = prev_ch..=p_ch;
                        matched |= range.contains(&t_ch)
                            || (casefold && t_ch.is_ascii_lowercase() && range.contains(&t_ch.to_ascii_uppercase()));
                        p_ch = 0; // This makes "prev_ch" get set to 0.
                    } else if p_ch == b'[' && at(pat, p + 1) == b':' {
                        p += 2;
                        let s = p;
                        while !matches!(at(pat, p), 0 | b']') {
                            p += 1;
                        }
                        if at(pat, p) == 0 {
                            return Wm::AbortAll;
                        }
                        if p == s || pat[p - 1] != b':' {
                            // Didn't find ":]", so treat like a normal set.
                            p = s - 2;
                            p_ch = b'[';
                            matched |= t_ch == p_ch;
                        } else {
                            matched |= match &pat[s..p - 1] {
                                b"alnum" => isalnum(t_ch),
                                b"alpha" => isalpha(t_ch),
                                b"blank" => matches!(t_ch, b' ' | b'\t'),
                                b"cntrl" => iscntrl(t_ch),
                                b"digit" => isdigit(t_ch),
                                b"graph" => isprint(t_ch) && !isspace(t_ch),
                                b"lower" => t_ch.is_ascii_lowercase(),
                                b"print" => isprint(t_ch),
                                b"punct" => ispunct(t_ch),
                                b"space" => isspace(t_ch),
                                b"upper" => t_ch.is_ascii_uppercase() || (casefold && t_ch.is_ascii_lowercase()),
                                b"xdigit" => t_ch.is_ascii_hexdigit(),
                                // malformed [:class:] string
                                _ => return Wm::AbortAll,
                            };
                            p_ch = 0; // This makes "prev_ch" get set to 0.
                        }
                    } else {
                        matched |= t_ch == p_ch;
                    }
                    prev_ch = p_ch;
                    p += 1;
                    p_ch = at(pat, p);
                    if p_ch == b']' {
                        break;
                    }
                }
                if matched == negated || (pathname && t_ch == b'/') {
                    return Wm::NoMatch;
                }
            }
            _ => {
                if p_ch == b'\\' {
                    // Literal match with following character. Note that the
                    // test below handles the p[1] == '\0' failure case.
                    p += 1;
                    p_ch = at(pat, p);
                }
                if t_ch != p_ch {
                    return Wm::NoMatch;
                }
            }
        }
        t += 1;
        p += 1;
    }

    if at(txt, t) != 0 { Wm::NoMatch } else { Wm::Match }
}

/// Matches `pattern` against `text`; true corresponds to `WM_MATCH`.
pub fn wildmatch(pattern: &[u8], text: &[u8], flags: u32) -> bool {
    dowild(pattern, text, flags) == Wm::Match
}

