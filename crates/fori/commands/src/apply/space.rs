use fori_core::{Error, Result};
use fori_repo::Attribute;
use std::borrow::Cow;
const EOL: u8 = 1;
const EOF: u8 = 2;
const SPACE: u8 = 4;
const INDENT: u8 = 8;
const CR: u8 = 16;
const TAB: u8 = 32;
const INCOMPLETE: u8 = 64;
const NAMES: &[(&[u8], u8)] = &[
    (b"trailing-space", EOL | EOF),
    (b"space-before-tab", SPACE),
    (b"indent-with-non-tab", INDENT),
    (b"cr-at-eol", CR),
    (b"blank-at-eol", EOL),
    (b"blank-at-eof", EOF),
    (b"tab-in-indent", TAB),
    (b"incomplete-line", INCOMPLETE),
];
#[derive(Clone, Copy)]
pub(crate) struct Style {
    mask: u8,
    width: usize,
}
impl Default for Style {
    fn default() -> Self {
        Self { mask: EOL | EOF | SPACE, width: 8 }
    }
}
impl Style {
    pub(crate) fn parse(input: &[u8]) -> Result<Self> {
        let mut style = Self::default();
        for word in input.split(|&b| b == b',').map(<[u8]>::trim_ascii_start).filter(|s| !s.is_empty()) {
            let key = word.strip_prefix(b"-").unwrap_or(word);
            if key.is_empty() {
                break;
            }
            if let Some((_, flag)) = NAMES.iter().find(|(name, _)| name.starts_with(key)) {
                if key == word {
                    style.mask |= flag;
                } else {
                    style.mask &= !flag;
                }
            } else if let Some(width) = key
                .strip_prefix(b"tabwidth=")
                .and_then(|s| std::str::from_utf8(s).ok())
                .and_then(|s| s.parse().ok())
                .filter(|w| (1..64).contains(w))
            {
                style.width = width;
            }
        }
        if style.has(TAB) && style.has(INDENT) {
            return Err(Error::invalid("cannot enforce both tab-in-indent and indent-with-non-tab"));
        }
        Ok(style)
    }
    pub(crate) fn resolve(self, value: Attribute<'_>) -> Result<Self> {
        match value {
            Attribute::Set => Ok(Self { mask: EOL | EOF | SPACE | INDENT | INCOMPLETE, ..self }),
            Attribute::Unset => Ok(Self { mask: 0, ..self }),
            Attribute::Value(v) => Self::parse(v),
            Attribute::Unspecified => Ok(self),
        }
    }
    fn has(self, flag: u8) -> bool {
        self.mask & flag != 0
    }
    pub(crate) fn highlights(self, line: &[u8]) -> (usize, usize, bool) {
        let body = if self.has(CR) { line.strip_suffix(b"\r").unwrap_or(line) } else { line };
        let content = if self.has(EOL) {
            let len = body.iter().rposition(|b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n')).map_or(0, |n| n + 1);
            body.get(..len).unwrap_or_default()
        } else {
            body
        };
        let mut spaces = 0usize;
        let mut bad = 0usize;
        for (at, byte) in content.iter().enumerate() {
            match byte {
                b' ' => {
                    spaces = spaces.saturating_add(1);
                    if self.has(INDENT) && spaces >= self.width {
                        bad = at.saturating_add(1);
                    }
                }
                b'\t' => {
                    if self.has(TAB) {
                        bad = at.saturating_add(1);
                    } else if self.has(SPACE) && spaces != 0 {
                        bad = at;
                    }
                    spaces = 0;
                }
                _ => break,
            }
        }
        (bad, content.len(), body.len() != line.len())
    }
    pub(crate) fn describe(self, line: &[u8], crlf: bool) -> String {
        let body = line.strip_suffix(b"\n").unwrap_or(line);
        let body = if crlf || self.has(CR) { body.strip_suffix(b"\r").unwrap_or(body) } else { body };
        let trimmed = if self.has(EOL) { body.trim_ascii_end() } else { body };
        let n = trimmed.iter().take_while(|b| matches!(b, b' ' | b'\t')).count();
        let (prefix, _) = trimmed.split_at(n);
        let mut errors = Vec::new();
        if body.len() != trimmed.len() {
            errors.push("trailing whitespace");
        }
        if self.has(SPACE) && prefix.windows(2).any(|p| p == b" \t") {
            errors.push("space before tab in indent");
        }
        if self.has(INDENT) && prefix.split(|&b| b == b'\t').any(|s| s.len() >= self.width) {
            errors.push("indent with spaces");
        }
        if self.has(TAB) && prefix.contains(&b'\t') {
            errors.push("tab in indent");
        }
        if self.has(INCOMPLETE) && !line.ends_with(b"\n") {
            errors.push("no newline at the end of file");
        }
        errors.join(", ")
    }
    pub(crate) fn incomplete(self) -> bool {
        self.has(INCOMPLETE)
    }
    pub(crate) fn symlink(self) -> Self {
        Self { mask: self.mask & !INCOMPLETE, ..self }
    }
    pub(crate) fn eof(self) -> bool {
        self.has(EOF)
    }
    pub(super) fn clean(self, line: &[u8], crlf: bool) -> Cow<'_, [u8]> {
        let newline = line.ends_with(b"\n");
        let keep_cr = (crlf || self.has(CR)) && line.ends_with(b"\r\n");
        let body = if keep_cr { line.strip_suffix(b"\r\n") } else { line.strip_suffix(b"\n") }.unwrap_or(line);
        let trimmed = if self.has(EOL) { body.trim_ascii_end() } else { body };
        let indent = trimmed.iter().take_while(|b| matches!(b, b' ' | b'\t')).count();
        let (prefix, rest) = trimmed.split_at(indent);
        let compress = self.has(SPACE) && prefix.windows(2).any(|p| p == b" \t")
            || self.has(INDENT) && prefix.split(|&b| b == b'\t').any(|s| s.len() >= self.width);
        let expand = self.has(TAB) && prefix.contains(&b'\t');
        if !compress && !expand && trimmed.len() == body.len() && (newline || !self.has(INCOMPLETE)) {
            return Cow::Borrowed(line);
        }
        let mut out = Vec::new();
        if compress {
            let mut spaces = 0;
            for &b in prefix {
                if b == b' ' {
                    spaces += 1;
                } else {
                    out.extend(std::iter::repeat_n(b'\t', 1 + spaces / self.width));
                    spaces = 0;
                }
            }
            if self.has(INDENT) {
                out.extend(std::iter::repeat_n(b'\t', spaces / self.width));
                spaces %= self.width;
            }
            out.extend(std::iter::repeat_n(b' ', spaces));
        } else if expand {
            for &b in prefix {
                let n = if b == b'\t' { self.width - out.len() % self.width } else { 1 };
                out.extend(std::iter::repeat_n(b' ', n));
            }
        } else {
            out.extend_from_slice(prefix);
        }
        out.extend_from_slice(rest);
        if keep_cr {
            out.push(b'\r');
        }
        if newline || self.has(INCOMPLETE) {
            out.push(b'\n');
        }
        Cow::Owned(out)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn whitespace_rules() -> Result<()> {
        let off = Style::parse(b"-trailing,-space-before,-indent")?;
        assert!(!off.eof());
        assert_eq!(off.clean(b" \tline  \n", false).as_ref(), b" \tline  \n");
        for width in 1..64 {
            let style = Style::parse(format!("indent,tabwidth={width},cr-at-eol").as_bytes())?;
            let mut input = vec![b' '; width];
            input.extend_from_slice(b"test  \r\n");
            assert_eq!(style.clean(&input, false).as_ref(), b"\ttest\r\n");
        }
        assert_eq!(Style::parse(b"tab,tabwidth=4,-space")?.clean(b" \ttext\n", false).as_ref(), b"    text\n");
        assert!(Style::parse(b"indent,tab").is_err());
        Ok(())
    }
}
