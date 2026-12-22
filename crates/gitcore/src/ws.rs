//! Whitespace rules. Ported from ws.c.
//!
//! Copyright (c) 2007 Junio C Hamano

use crate::cstdlib::atoi;
use crate::ctype::isspace;
use crate::stdio::Stream;
use crate::usage::b;
use std::sync::atomic::{AtomicU32, Ordering};

// whitespace rules.
// used by both diff and apply
// last two octal-digits are tab width (we support only up to 63).
pub const WS_BLANK_AT_EOL: u32 = 1 << 6;
pub const WS_SPACE_BEFORE_TAB: u32 = 1 << 7;
pub const WS_INDENT_WITH_NON_TAB: u32 = 1 << 8;
pub const WS_CR_AT_EOL: u32 = 1 << 9;
pub const WS_BLANK_AT_EOF: u32 = 1 << 10;
pub const WS_TAB_IN_INDENT: u32 = 1 << 11;
pub const WS_INCOMPLETE_LINE: u32 = 1 << 12;

pub const WS_TRAILING_SPACE: u32 = WS_BLANK_AT_EOL | WS_BLANK_AT_EOF;
pub const WS_DEFAULT_RULE: u32 = WS_TRAILING_SPACE | WS_SPACE_BEFORE_TAB | 8;
pub const WS_TAB_WIDTH_MASK: u32 = (1 << 6) - 1;

/// All WS_* -- when extended, adapt constants defined after
/// diff.c:diff_symbol
pub const WS_RULE_MASK: u32 = (1 << 16) - 1;

/// The value of `core.whitespace`.
static WHITESPACE_RULE_CFG: AtomicU32 = AtomicU32::new(WS_DEFAULT_RULE);

pub fn whitespace_rule_cfg() -> u32 {
    WHITESPACE_RULE_CFG.load(Ordering::Relaxed)
}

pub fn set_whitespace_rule_cfg(rule: u32) {
    WHITESPACE_RULE_CFG.store(rule, Ordering::Relaxed);
}

pub fn ws_tab_width(rule: u32) -> u32 {
    rule & WS_TAB_WIDTH_MASK
}

struct WhitespaceRule {
    name: &'static [u8],
    bits: u32,
    loosens_error: bool,
    exclude_default: bool,
}

const fn rule(name: &'static [u8], bits: u32, loosens_error: bool, exclude_default: bool) -> WhitespaceRule {
    WhitespaceRule { name, bits, loosens_error, exclude_default }
}

const WHITESPACE_RULE_NAMES: [WhitespaceRule; 8] = [
    rule(b"trailing-space", WS_TRAILING_SPACE, false, false),
    rule(b"space-before-tab", WS_SPACE_BEFORE_TAB, false, false),
    rule(b"indent-with-non-tab", WS_INDENT_WITH_NON_TAB, false, false),
    rule(b"cr-at-eol", WS_CR_AT_EOL, true, false),
    rule(b"blank-at-eol", WS_BLANK_AT_EOL, false, false),
    rule(b"blank-at-eof", WS_BLANK_AT_EOF, false, false),
    rule(b"tab-in-indent", WS_TAB_IN_INDENT, false, true),
    rule(b"incomplete-line", WS_INCOMPLETE_LINE, false, false),
];

pub fn parse_whitespace_rule(string: &[u8]) -> u32 {
    let mut rule = WS_DEFAULT_RULE;
    let mut rest = string;
    loop {
        let skip = rest.iter().take_while(|c| b", \t\n\r".contains(c)).count();
        rest = &rest[skip..];
        let ep = rest.iter().position(|&c| c == b',').unwrap_or(rest.len());
        let (mut word, tail) = rest.split_at(ep);
        rest = tail;

        let negated = word.first() == Some(&b'-');
        if negated {
            word = &word[1..];
        }
        if word.is_empty() {
            break;
        }
        // Any prefix of a name selects the first rule that it matches.
        if let Some(r) = WHITESPACE_RULE_NAMES.iter().find(|r| r.name.starts_with(word)) {
            if negated {
                rule &= !r.bits;
            } else {
                rule |= r.bits;
            }
        }
        if let Some(arg) = word.strip_prefix(b"tabwidth=") {
            let tabwidth = atoi(arg) as u32;
            if 0 < tabwidth && tabwidth < 0o100 {
                rule &= !WS_TAB_WIDTH_MASK;
                rule |= tabwidth;
            } else {
                warning!("tabwidth {} out of range", b(arg));
            }
        }
    }

    if rule & WS_TAB_IN_INDENT != 0 && rule & WS_INDENT_WITH_NON_TAB != 0 {
        die!("cannot enforce both tab-in-indent and indent-with-non-tab");
    }
    rule
}

/// The state of the `whitespace` attribute of a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WhitespaceAttr<'a> {
    /// `whitespace`
    True,
    /// `-whitespace`
    False,
    /// `!whitespace`, or not mentioned at all
    Unset,
    /// `whitespace=<value>`
    Value(&'a [u8]),
}

/// `whitespace_rule()`, given the result of the attribute lookup.
pub fn whitespace_rule(attr: WhitespaceAttr<'_>) -> u32 {
    let cfg = whitespace_rule_cfg();
    match attr {
        WhitespaceAttr::True => WHITESPACE_RULE_NAMES
            .iter()
            .filter(|r| !r.loosens_error && !r.exclude_default)
            .fold(ws_tab_width(cfg), |all, r| all | r.bits),
        WhitespaceAttr::False => ws_tab_width(cfg),
        // reset to default
        WhitespaceAttr::Unset => cfg,
        WhitespaceAttr::Value(value) => parse_whitespace_rule(value),
    }
}

pub fn whitespace_error_string(ws: u32) -> String {
    let mut err = Vec::new();
    if ws & WS_BLANK_AT_EOL != 0 {
        err.push("trailing whitespace");
    }
    // Both bits together are reported as trailing whitespace only.
    if ws & WS_TRAILING_SPACE == WS_BLANK_AT_EOF {
        err.push("new blank line at EOF");
    }
    if ws & WS_SPACE_BEFORE_TAB != 0 {
        err.push("space before tab in indent");
    }
    if ws & WS_INDENT_WITH_NON_TAB != 0 {
        err.push("indent with spaces");
    }
    if ws & WS_TAB_IN_INDENT != 0 {
        err.push("tab in indent");
    }
    if ws & WS_INCOMPLETE_LINE != 0 {
        err.push("no newline at the end of file");
    }
    err.join(", ")
}

struct Emit<'a> {
    out: &'a mut dyn FnMut(&[u8]),
    set: &'a [u8],
    reset: &'a [u8],
    ws: &'a [u8],
}

/// If `emit` is given, emits the line after checking.
fn ws_check_emit_1(line: &[u8], ws_rule: u32, mut emit: Option<Emit<'_>>) -> u32 {
    let mut result = 0;
    let mut written = 0;
    let mut len = line.len();
    let mut trailing_carriage_return = false;

    // Logic is simpler if we temporarily ignore the trailing newline.
    let trailing_newline = line.ends_with(b"\n");
    if trailing_newline {
        len -= 1;
    }
    if ws_rule & WS_CR_AT_EOL != 0 && line[..len].ends_with(b"\r") {
        trailing_carriage_return = true;
        len -= 1;
    }

    // Check for trailing whitespace.
    let mut trailing_whitespace = len;
    if ws_rule & WS_BLANK_AT_EOL != 0 {
        trailing_whitespace = line[..len].iter().rposition(|&c| !isspace(c)).map_or(0, |i| i + 1);
        if trailing_whitespace != len {
            result |= WS_BLANK_AT_EOL;
        }
    }

    if !trailing_newline && ws_rule & WS_INCOMPLETE_LINE != 0 {
        result |= WS_INCOMPLETE_LINE;
    }

    // Check indentation
    let mut i = 0;
    while i < trailing_whitespace {
        if line[i] == b' ' {
            i += 1;
            continue;
        }
        if line[i] != b'\t' {
            break;
        }
        if ws_rule & WS_SPACE_BEFORE_TAB != 0 && written < i {
            result |= WS_SPACE_BEFORE_TAB;
            if let Some(e) = &mut emit {
                (e.out)(e.ws);
                (e.out)(&line[written..i]);
                (e.out)(e.reset);
                (e.out)(b"\t");
            }
        } else if ws_rule & WS_TAB_IN_INDENT != 0 {
            result |= WS_TAB_IN_INDENT;
            if let Some(e) = &mut emit {
                (e.out)(&line[written..i]);
                (e.out)(e.ws);
                (e.out)(b"\t");
                (e.out)(e.reset);
            }
        } else if let Some(e) = &mut emit {
            (e.out)(&line[written..=i]);
        }
        i += 1;
        written = i;
    }

    // Check for indent using non-tab.
    if ws_rule & WS_INDENT_WITH_NON_TAB != 0 && i - written >= ws_tab_width(ws_rule) as usize {
        result |= WS_INDENT_WITH_NON_TAB;
        if let Some(e) = &mut emit {
            (e.out)(e.ws);
            (e.out)(&line[written..i]);
            (e.out)(e.reset);
        }
        written = i;
    }

    if let Some(e) = emit {
        // Now the rest of the line starts at "written".
        // The non-highlighted part ends at "trailing_whitespace".

        // Emit non-highlighted (middle) segment.
        if trailing_whitespace > written {
            (e.out)(e.set);
            (e.out)(&line[written..trailing_whitespace]);
            (e.out)(e.reset);
        }

        // Highlight errors in trailing whitespace.
        if trailing_whitespace != len {
            (e.out)(e.ws);
            (e.out)(&line[trailing_whitespace..len]);
            (e.out)(e.reset);
        }
        if trailing_carriage_return {
            (e.out)(b"\r");
        }
        if trailing_newline {
            (e.out)(b"\n");
        }
    }
    result
}

/// Writes `line` with `set` around its regular part and `ws` around errors.
pub fn ws_check_emit(line: &[u8], ws_rule: u32, stream: &mut Stream, set: &[u8], reset: &[u8], ws: &[u8]) {
    let mut out = |data: &[u8]| stream.write(data);
    ws_check_emit_1(line, ws_rule, Some(Emit { out: &mut out, set, reset, ws }));
}

/// Returns the WS_* bits of the rules that `line` violates.
pub fn ws_check(line: &[u8], ws_rule: u32) -> u32 {
    ws_check_emit_1(line, ws_rule, None)
}

pub fn ws_blank_line(line: &[u8]) -> bool {
    // We _might_ want to treat CR differently from other whitespace characters
    // when ws_rule has WS_CR_AT_EOL, but for now we just use this stupid
    // definition.
    line.iter().all(|&c| isspace(c))
}

/// Copy the line onto the end of `dst` while fixing whitespaces. Typically
/// `src` ends with '\n', unless this is the incomplete last line.
pub fn ws_fix_copy(dst: &mut Vec<u8>, mut src: &[u8], ws_rule: u32, error_count: Option<&mut i32>) {
    let tab_width = ws_tab_width(ws_rule) as usize;
    let mut add_nl_to_tail = false;
    let mut add_cr_to_tail = false;
    let mut fixed = false;

    // Remembering that we need to add '\n' at the end is sufficient to fix an
    // incomplete line.
    if ws_rule & WS_INCOMPLETE_LINE != 0 && !src.is_empty() && !src.ends_with(b"\n") {
        fixed = true;
        add_nl_to_tail = true;
    }

    // Strip trailing whitespace
    if ws_rule & WS_BLANK_AT_EOL != 0 {
        if let Some(rest) = src.strip_suffix(b"\n") {
            add_nl_to_tail = true;
            src = rest;
            if let Some(rest) = src.strip_suffix(b"\r") {
                add_cr_to_tail = ws_rule & WS_CR_AT_EOL != 0;
                src = rest;
            }
        }
        let len = src.iter().rposition(|&c| !isspace(c)).map_or(0, |i| i + 1);
        if len < src.len() {
            src = &src[..len];
            fixed = true;
        }
    }

    // Check leading whitespaces (indent)
    let mut after_last_tab = 0; // C: last_tab_in_indent + 1
    let mut after_last_space = 0; // C: last_space_in_indent + 1
    let mut need_fix_leading_space = false;
    for (i, &ch) in src.iter().enumerate() {
        if ch == b'\t' {
            after_last_tab = i + 1;
            if ws_rule & WS_SPACE_BEFORE_TAB != 0 && after_last_space > 0 {
                need_fix_leading_space = true;
            }
        } else if ch == b' ' {
            after_last_space = i + 1;
            if ws_rule & WS_INDENT_WITH_NON_TAB != 0 && tab_width <= i + 1 - after_last_tab {
                need_fix_leading_space = true;
            }
        } else {
            break;
        }
    }

    if need_fix_leading_space {
        // Process indent ourselves
        let mut consecutive_spaces = 0;
        let mut last = after_last_tab;
        if ws_rule & WS_INDENT_WITH_NON_TAB != 0 {
            // have "last" point at one past the indent
            last = last.max(after_last_space);
        }

        // between src[0..last-1], strip the funny spaces, updating them to tab
        // as needed.
        for &ch in &src[..last] {
            if ch != b' ' {
                consecutive_spaces = 0;
                dst.push(ch);
            } else {
                consecutive_spaces += 1;
                if consecutive_spaces == tab_width {
                    dst.push(b'\t');
                    consecutive_spaces = 0;
                }
            }
        }
        dst.resize(dst.len() + consecutive_spaces, b' ');
        src = &src[last..];
        fixed = true;
    } else if ws_rule & WS_TAB_IN_INDENT != 0 && after_last_tab > 0 {
        // Expand tabs into spaces
        let start = dst.len();
        for &ch in &src[..after_last_tab] {
            if ch == b'\t' {
                loop {
                    dst.push(b' ');
                    if (dst.len() - start).is_multiple_of(tab_width) {
                        break;
                    }
                }
            } else {
                dst.push(ch);
            }
        }
        src = &src[after_last_tab..];
        fixed = true;
    }

    dst.extend_from_slice(src);
    if add_cr_to_tail {
        dst.push(b'\r');
    }
    if add_nl_to_tail {
        dst.push(b'\n');
    }
    if let (true, Some(error_count)) = (fixed, error_count) {
        *error_count += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rule_parsing() {
        assert_eq!(parse_whitespace_rule(b""), WS_DEFAULT_RULE);
        assert_eq!(parse_whitespace_rule(b"-trailing, -space,cr-at-eol"), 8 | WS_CR_AT_EOL);
        assert_eq!(
            parse_whitespace_rule(b"tab-in-indent,tabwidth=4") & 0o7777,
            4 | WS_DEFAULT_RULE & !8 | WS_TAB_IN_INDENT
        );
        assert_eq!(parse_whitespace_rule(b"tabwidth=64"), WS_DEFAULT_RULE);
    }

    #[test]
    fn attribute_states() {
        assert_eq!(whitespace_rule(WhitespaceAttr::Unset), WS_DEFAULT_RULE);
        assert_eq!(whitespace_rule(WhitespaceAttr::False), 8);
        assert_eq!(
            whitespace_rule(WhitespaceAttr::True),
            WS_DEFAULT_RULE | WS_INDENT_WITH_NON_TAB | WS_INCOMPLETE_LINE
        );
        assert_eq!(whitespace_rule(WhitespaceAttr::Value(b"-blank-at-eof")), WS_DEFAULT_RULE & !WS_BLANK_AT_EOF);
    }

    #[test]
    fn error_strings() {
        assert_eq!(whitespace_error_string(WS_TRAILING_SPACE | WS_TAB_IN_INDENT), "trailing whitespace, tab in indent");
        assert_eq!(whitespace_error_string(WS_BLANK_AT_EOF), "new blank line at EOF");
        assert_eq!(whitespace_error_string(WS_INCOMPLETE_LINE), "no newline at the end of file");
    }

    fn emit(line: &[u8], rule: u32) -> String {
        let mut buf = Vec::new();
        let mut out = |d: &[u8]| buf.extend_from_slice(d);
        ws_check_emit_1(line, rule, Some(Emit { out: &mut out, set: b"<", reset: b">", ws: b"!" }));
        String::from_utf8(buf).unwrap()
    }

    #[test]
    fn check_and_emit() {
        assert_eq!(emit(b"  \tx y \n", WS_DEFAULT_RULE), "!  >\t<x y>! >\n");
        assert_eq!(emit(b"\tx\r\n", WS_TAB_IN_INDENT | WS_CR_AT_EOL | 8), "!\t><x>\r\n");
        assert_eq!(emit(b"         x", WS_INDENT_WITH_NON_TAB | 8), "!         ><x>");
        assert_eq!(ws_check(b" \tx", WS_DEFAULT_RULE | WS_INCOMPLETE_LINE), WS_SPACE_BEFORE_TAB | WS_INCOMPLETE_LINE);
        assert!(ws_blank_line(b" \t\r\n") && ws_blank_line(b"") && !ws_blank_line(b" x"));
    }

    #[test]
    fn fix() {
        let fix = |line: &[u8], rule| {
            let (mut dst, mut n) = (Vec::new(), 0);
            ws_fix_copy(&mut dst, line, rule, Some(&mut n));
            (String::from_utf8(dst).unwrap(), n)
        };
        assert_eq!(fix(b"  \tx  \n", WS_DEFAULT_RULE), ("\tx\n".into(), 1));
        assert_eq!(fix(b"          x\n", WS_INDENT_WITH_NON_TAB | 8), ("\t  x\n".into(), 1));
        assert_eq!(fix(b" \tx\n", WS_TAB_IN_INDENT | 8), ("        x\n".into(), 1));
        assert_eq!(fix(b"x", WS_INCOMPLETE_LINE | 8), ("x\n".into(), 1));
        assert_eq!(fix(b"x\n", WS_DEFAULT_RULE), ("x\n".into(), 0));
    }
}
