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

use crate::cstdlib::at;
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The matrix of t3070: wildmatch, iwildmatch, pathmatch, ipathmatch.
    #[rustfmt::skip]
    const CASES: &[(&str, &str, &str)] = &[
        ("1111", "foo", "foo"),
        ("0000", "foo", "bar"),
        ("1111", "", ""),
        ("1111", "foo", "???"),
        ("0000", "foo", "??"),
        ("1111", "foo", "*"),
        ("1111", "foo", "f*"),
        ("0000", "foo", "*f"),
        ("1111", "foo", "*foo*"),
        ("1111", "foobar", "*ob*a*r*"),
        ("1111", "aaaaaaabababab", "*ab"),
        ("1111", "foo*", "foo\\*"),
        ("0000", "foobar", "foo\\*bar"),
        ("1111", "f\\oo", "f\\\\oo"),
        ("0000", "foo\\", "foo\\"),
        ("1111", "ball", "*[al]?"),
        ("0000", "ten", "[ten]"),
        ("1111", "ten", "**[!te]"),
        ("0000", "ten", "**[!ten]"),
        ("1111", "ten", "t[a-g]n"),
        ("0000", "ten", "t[!a-g]n"),
        ("1111", "ton", "t[!a-g]n"),
        ("1111", "ton", "t[^a-g]n"),
        ("1111", "a]b", "a[]]b"),
        ("1111", "a-b", "a[]-]b"),
        ("1111", "a]b", "a[]-]b"),
        ("0000", "aab", "a[]-]b"),
        ("1111", "aab", "a[]a-]b"),
        ("1111", "]", "]"),
        ("0011", "foo/baz/bar", "foo*bar"),
        ("0011", "foo/baz/bar", "foo**bar"),
        ("1111", "foobazbar", "foo**bar"),
        ("1111", "foo/baz/bar", "foo/**/bar"),
        ("1100", "foo/baz/bar", "foo/**/**/bar"),
        ("1111", "foo/b/a/z/bar", "foo/**/bar"),
        ("1111", "foo/b/a/z/bar", "foo/**/**/bar"),
        ("1100", "foo/bar", "foo/**/bar"),
        ("1100", "foo/bar", "foo/**/**/bar"),
        ("0011", "foo/bar", "foo?bar"),
        ("0011", "foo/bar", "foo[/]bar"),
        ("0011", "foo/bar", "foo[^a-z]bar"),
        ("0011", "foo/bar", "f[^eiu][^eiu][^eiu][^eiu][^eiu]r"),
        ("1111", "foo-bar", "f[^eiu][^eiu][^eiu][^eiu][^eiu]r"),
        ("1100", "foo", "**/foo"),
        ("1111", "/foo", "**/foo"),
        ("1111", "bar/baz/foo", "**/foo"),
        ("0011", "bar/baz/foo", "*/foo"),
        ("0011", "foo/bar/baz", "**/bar*"),
        ("1111", "deep/foo/bar/baz", "**/bar/*"),
        ("0011", "deep/foo/bar/baz/", "**/bar/*"),
        ("1111", "deep/foo/bar/baz/", "**/bar/**"),
        ("0000", "deep/foo/bar", "**/bar/*"),
        ("1111", "deep/foo/bar/", "**/bar/**"),
        ("0011", "foo/bar/baz", "**/bar**"),
        ("1111", "foo/bar/baz/x", "*/bar/**"),
        ("0011", "deep/foo/bar/baz/x", "*/bar/**"),
        ("1111", "deep/foo/bar/baz/x", "**/bar/*/*"),
        ("0000", "acrt", "a[c-c]st"),
        ("1111", "acrt", "a[c-c]rt"),
        ("0000", "]", "[!]-]"),
        ("1111", "a", "[!]-]"),
        ("0000", "", "\\"),
        ("0000", "\\", "\\"),
        ("0000", "/\\", "*/\\"),
        ("1111", "/\\", "*/\\\\"),
        ("1111", "foo", "foo"),
        ("1111", "@foo", "@foo"),
        ("0000", "foo", "@foo"),
        ("1111", "[ab]", "\\[ab]"),
        ("1111", "[ab]", "[[]ab]"),
        ("1111", "[ab]", "[[:]ab]"),
        ("0000", "[ab]", "[[::]ab]"),
        ("1111", "[ab]", "[[:digit]ab]"),
        ("1111", "[ab]", "[\\[:]ab]"),
        ("1111", "?a?b", "\\??\\?b"),
        ("1111", "abc", "\\a\\b\\c"),
        ("0000", "foo", ""),
        ("1111", "foo/bar/baz/to", "**/t[o]"),
        ("1111", "a1B", "[[:alpha:]][[:digit:]][[:upper:]]"),
        ("0101", "a", "[[:digit:][:upper:][:space:]]"),
        ("1111", "A", "[[:digit:][:upper:][:space:]]"),
        ("1111", "1", "[[:digit:][:upper:][:space:]]"),
        ("0000", "1", "[[:digit:][:upper:][:spaci:]]"),
        ("1111", " ", "[[:digit:][:upper:][:space:]]"),
        ("0000", ".", "[[:digit:][:upper:][:space:]]"),
        ("1111", ".", "[[:digit:][:punct:][:space:]]"),
        ("1111", "5", "[[:xdigit:]]"),
        ("1111", "f", "[[:xdigit:]]"),
        ("1111", "D", "[[:xdigit:]]"),
        ("1111", "_", "[[:alnum:][:alpha:][:blank:][:cntrl:][:digit:][:graph:][:lower:][:print:][:punct:][:space:][:upper:][:xdigit:]]"),
        ("1111", ".", "[^[:alnum:][:alpha:][:blank:][:cntrl:][:digit:][:lower:][:space:][:upper:][:xdigit:]]"),
        ("1111", "5", "[a-c[:digit:]x-z]"),
        ("1111", "b", "[a-c[:digit:]x-z]"),
        ("1111", "y", "[a-c[:digit:]x-z]"),
        ("0000", "q", "[a-c[:digit:]x-z]"),
        ("1111", "]", "[\\\\-^]"),
        ("0000", "[", "[\\\\-^]"),
        ("1111", "-", "[\\-_]"),
        ("1111", "]", "[\\]]"),
        ("0000", "\\]", "[\\]]"),
        ("0000", "\\", "[\\]]"),
        ("0000", "ab", "a[]b"),
        ("0000", "a[]b", "a[]b"),
        ("0000", "ab[", "ab["),
        ("0000", "ab", "[!"),
        ("0000", "ab", "[-"),
        ("1111", "-", "[-]"),
        ("0000", "-", "[a-"),
        ("0000", "-", "[!a-"),
        ("1111", "-", "[--A]"),
        ("1111", "5", "[--A]"),
        ("1111", " ", "[ --]"),
        ("1111", "$", "[ --]"),
        ("1111", "-", "[ --]"),
        ("0000", "0", "[ --]"),
        ("1111", "-", "[---]"),
        ("1111", "-", "[------]"),
        ("0000", "j", "[a-e-n]"),
        ("1111", "-", "[a-e-n]"),
        ("1111", "a", "[!------]"),
        ("0000", "[", "[]-a]"),
        ("1111", "^", "[]-a]"),
        ("0000", "^", "[!]-a]"),
        ("1111", "[", "[!]-a]"),
        ("1111", "^", "[a^bc]"),
        ("1111", "-b]", "[a-]b]"),
        ("0000", "\\", "[\\]"),
        ("1111", "\\", "[\\\\]"),
        ("0000", "\\", "[!\\\\]"),
        ("1111", "G", "[A-\\\\]"),
        ("0000", "aaabbb", "b*a"),
        ("0000", "aabcaa", "*ba*"),
        ("1111", ",", "[,]"),
        ("1111", ",", "[\\\\,]"),
        ("1111", "\\", "[\\\\,]"),
        ("1111", "-", "[,-.]"),
        ("0000", "+", "[,-.]"),
        ("0000", "-.]", "[,-.]"),
        ("1111", "2", "[\\1-\\3]"),
        ("1111", "3", "[\\1-\\3]"),
        ("0000", "4", "[\\1-\\3]"),
        ("1111", "\\", "[[-\\]]"),
        ("1111", "[", "[[-\\]]"),
        ("1111", "]", "[[-\\]]"),
        ("0000", "-", "[[-\\]]"),
        ("1111", "-adobe-courier-bold-o-normal--12-120-75-75-m-70-iso8859-1", "-*-*-*-*-*-*-12-*-*-*-m-*-*-*"),
        ("0000", "-adobe-courier-bold-o-normal--12-120-75-75-X-70-iso8859-1", "-*-*-*-*-*-*-12-*-*-*-m-*-*-*"),
        ("0000", "-adobe-courier-bold-o-normal--12-120-75-75-/-70-iso8859-1", "-*-*-*-*-*-*-12-*-*-*-m-*-*-*"),
        ("1111", "/adobe/courier/bold/o/normal//12/120/75/75/m/70/iso8859/1", "/*/*/*/*/*/*/12/*/*/*/m/*/*/*"),
        ("0000", "/adobe/courier/bold/o/normal//12/120/75/75/X/70/iso8859/1", "/*/*/*/*/*/*/12/*/*/*/m/*/*/*"),
        ("1111", "abcd/abcdefg/abcdefghijk/abcdefghijklmnop.txt", "**/*a*b*g*n*t"),
        ("0000", "abcd/abcdefg/abcdefghijk/abcdefghijklmnop.txtz", "**/*a*b*g*n*t"),
        ("0000", "foo", "*/*/*"),
        ("0000", "foo/bar", "*/*/*"),
        ("1111", "foo/bba/arr", "*/*/*"),
        ("0011", "foo/bb/aa/rr", "*/*/*"),
        ("1111", "foo/bb/aa/rr", "**/**/**"),
        ("1111", "abcXdefXghi", "*X*i"),
        ("0011", "ab/cXd/efXg/hi", "*X*i"),
        ("1111", "ab/cXd/efXg/hi", "*/*X*/*/*i"),
        ("1111", "ab/cXd/efXg/hi", "**/*X*/**/*i"),
        ("0000", "foo", "fo"),
        ("1111", "foo/bar", "foo/bar"),
        ("1111", "foo/bar", "foo/*"),
        ("0011", "foo/bba/arr", "foo/*"),
        ("1111", "foo/bba/arr", "foo/**"),
        ("0011", "foo/bba/arr", "foo*"),
        ("0011", "foo/bba/arr", "foo**"),
        ("0011", "foo/bba/arr", "foo/*arr"),
        ("0011", "foo/bba/arr", "foo/**arr"),
        ("0000", "foo/bba/arr", "foo/*z"),
        ("0000", "foo/bba/arr", "foo/**z"),
        ("0011", "foo/bar", "foo?bar"),
        ("0011", "foo/bar", "foo[/]bar"),
        ("0011", "foo/bar", "foo[^a-z]bar"),
        ("0011", "ab/cXd/efXg/hi", "*Xg*i"),
        ("0101", "a", "[A-Z]"),
        ("1111", "A", "[A-Z]"),
        ("0101", "A", "[a-z]"),
        ("1111", "a", "[a-z]"),
        ("0101", "a", "[[:upper:]]"),
        ("1111", "A", "[[:upper:]]"),
        ("0101", "A", "[[:lower:]]"),
        ("1111", "a", "[[:lower:]]"),
        ("0101", "A", "[B-Za]"),
        ("1111", "a", "[B-Za]"),
        ("0101", "A", "[B-a]"),
        ("1111", "a", "[B-a]"),
        ("0101", "z", "[Z-y]"),
        ("1111", "Z", "[Z-y]"),
    ];

    #[test]
    fn upstream_matrix() {
        assert_eq!(CASES.len(), 190);
        let modes = [WM_PATHNAME, WM_PATHNAME | WM_CASEFOLD, 0, WM_CASEFOLD];
        for (expect, text, pattern) in CASES {
            for (want, flags) in expect.bytes().zip(modes) {
                let got = wildmatch(pattern.as_bytes(), text.as_bytes(), flags);
                assert_eq!(got, want == b'1', "text {text:?} pattern {pattern:?} flags {flags}");
            }
        }
    }

    #[test]
    fn no_exponential_behavior() {
        let text = [&[b'a'; 60][..], b"b"].concat();
        assert!(!wildmatch(&b"*a".repeat(16), &text, WM_PATHNAME));
    }
}
