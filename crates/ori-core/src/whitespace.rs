//! Whitespace problems as `core.whitespace` and the `whitespace` attribute
//! name them: detection for `diff --check` and `apply`, and the fixes
//! `apply --whitespace=fix` makes.
use crate::{Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WhitespaceRule {
    pub blank_at_eol: bool,
    pub space_before_tab: bool,
    pub indent_with_non_tab: bool,
    pub tab_in_indent: bool,
    pub blank_at_eof: bool,
    pub cr_at_eol: bool,
    pub incomplete_line: bool,
    pub tab_width: usize,
}

/// Rule names in the order Git matches an abbreviation against them.
const NAMES: [&str; 8] = [
    "blank-at-eol",
    "space-before-tab",
    "indent-with-non-tab",
    "tab-in-indent",
    "blank-at-eof",
    "trailing-space",
    "cr-at-eol",
    "incomplete-line",
];

impl Default for WhitespaceRule {
    fn default() -> Self {
        Self {
            blank_at_eol: true,
            space_before_tab: true,
            indent_with_non_tab: false,
            tab_in_indent: false,
            blank_at_eof: true,
            cr_at_eol: false,
            incomplete_line: false,
            tab_width: 8,
        }
    }
}

impl WhitespaceRule {
    /// No checks at all: the `-whitespace` attribute.
    pub fn none() -> Self {
        Self {
            blank_at_eol: false,
            space_before_tab: false,
            indent_with_non_tab: false,
            tab_in_indent: false,
            blank_at_eof: false,
            cr_at_eol: false,
            incomplete_line: false,
            tab_width: 8,
        }
    }

    /// Every check that is an error: the set `whitespace` attribute.
    pub fn all(tab_width: usize) -> Self {
        Self {
            blank_at_eol: true,
            space_before_tab: true,
            indent_with_non_tab: true,
            tab_in_indent: false,
            blank_at_eof: true,
            cr_at_eol: false,
            incomplete_line: true,
            tab_width,
        }
    }

    /// Parse a `core.whitespace` style list on top of the defaults.
    /// Names may be abbreviated and prefixed with `-` to disable them.
    pub fn parse(value: &str) -> Result<Self> {
        let mut rule = Self::default();
        for field in value.split(',').map(str::trim).filter(|f| !f.is_empty()) {
            if let Some(width) = field.strip_prefix("tabwidth=") {
                // ponytail: Git warns about an out-of-range width; it is ignored silently here.
                if let Some(width) = width.parse().ok().filter(|width| (1..64).contains(width)) {
                    rule.tab_width = width;
                }
                continue;
            }
            let (enabled, name) = match field.strip_prefix('-') {
                Some(name) => (false, name),
                None => (true, field),
            };
            match NAMES.iter().find(|full| full.starts_with(name)).copied() {
                Some("blank-at-eol") => rule.blank_at_eol = enabled,
                Some("space-before-tab") => rule.space_before_tab = enabled,
                Some("indent-with-non-tab") => rule.indent_with_non_tab = enabled,
                Some("tab-in-indent") => rule.tab_in_indent = enabled,
                Some("blank-at-eof") => rule.blank_at_eof = enabled,
                Some("trailing-space") => {
                    rule.blank_at_eol = enabled;
                    rule.blank_at_eof = enabled;
                }
                Some("cr-at-eol") => rule.cr_at_eol = enabled,
                Some("incomplete-line") => rule.incomplete_line = enabled,
                _ => {}
            }
        }
        if rule.indent_with_non_tab && rule.tab_in_indent {
            return Err(Error::fatal(
                "cannot enforce both tab-in-indent and indent-with-non-tab",
            ));
        }
        Ok(rule)
    }

    /// The problems on one line (without its newline), in Git's order.
    pub fn line_errors(&self, line: &[u8]) -> Vec<&'static str> {
        let mut errors = Vec::new();
        let content = self.strip_cr(line);
        if self.blank_at_eol && content.last().is_some_and(u8::is_ascii_whitespace) {
            errors.push("trailing whitespace");
        }
        let indent = indent(content);
        if self.space_before_tab && indent.windows(2).any(|pair| pair == b" \t") {
            errors.push("space before tab in indent");
        } else if self.indent_with_non_tab
            && indent
                .split(|byte| *byte == b'\t')
                .any(|run| run.len() >= self.tab_width)
        {
            errors.push("indent with spaces");
        }
        if self.tab_in_indent && indent.contains(&b'\t') {
            errors.push("tab in indent");
        }
        errors
    }

    /// The line (without its newline) with the problems this rule checks
    /// for corrected.
    pub fn fix_line(&self, line: &[u8]) -> Vec<u8> {
        let content = self.strip_cr(line);
        let cr = &line[content.len()..];
        let mut content = content.to_vec();
        if self.blank_at_eol {
            while content.last().is_some_and(u8::is_ascii_whitespace) {
                content.pop();
            }
        }
        let indent_len = indent(&content).len();
        let (indent, rest) = content.split_at(indent_len);
        let mut fixed = if self.tab_in_indent && indent.contains(&b'\t') {
            vec![b' '; self.columns(indent)]
        } else if self.indent_with_non_tab
            && indent
                .split(|byte| *byte == b'\t')
                .any(|run| run.len() >= self.tab_width)
        {
            let columns = self.columns(indent);
            let mut out = vec![b'\t'; columns / self.tab_width];
            out.extend(std::iter::repeat_n(b' ', columns % self.tab_width));
            out
        } else if self.space_before_tab && indent.windows(2).any(|pair| pair == b" \t") {
            let last_tab = indent.iter().rposition(|byte| *byte == b'\t').unwrap_or(0);
            let columns = self.columns(&indent[..=last_tab]);
            let mut out = vec![b'\t'; columns.div_ceil(self.tab_width)];
            out.extend_from_slice(&indent[last_tab + 1..]);
            out
        } else {
            indent.to_vec()
        };
        fixed.extend_from_slice(rest);
        fixed.extend_from_slice(cr);
        fixed
    }

    fn strip_cr<'a>(&self, line: &'a [u8]) -> &'a [u8] {
        if self.cr_at_eol {
            line.strip_suffix(b"\r").unwrap_or(line)
        } else {
            line
        }
    }

    fn columns(&self, indent: &[u8]) -> usize {
        indent.iter().fold(0, |columns, byte| {
            if *byte == b'\t' {
                (columns / self.tab_width + 1) * self.tab_width
            } else {
                columns + 1
            }
        })
    }
}

fn indent(line: &[u8]) -> &[u8] {
    let len = line
        .iter()
        .take_while(|byte| matches!(byte, b' ' | b'\t'))
        .count();
    &line[..len]
}

#[cfg(test)]
mod tests {
    use super::WhitespaceRule;

    #[test]
    fn abbreviated_names_and_fixes() {
        let rule = WhitespaceRule::parse("-trailing,-space,-indent,tab").unwrap();
        assert!(!rule.blank_at_eol && !rule.space_before_tab && rule.tab_in_indent);
        assert_eq!(rule.fix_line(b" \t A"), b"         A");
        let rule = WhitespaceRule::parse("indent,tabwidth=16").unwrap();
        assert_eq!(rule.line_errors(b"        x"), Vec::<&str>::new());
        assert_eq!(rule.fix_line(b"                 x"), b"\t x");
        let rule = WhitespaceRule::default();
        assert_eq!(
            rule.line_errors(b"        \tx "),
            ["trailing whitespace", "space before tab in indent"]
        );
        assert_eq!(rule.fix_line(b"        \tx "), b"\t\tx");
    }
}
