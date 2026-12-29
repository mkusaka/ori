use super::hunk::{Hunk, Kind, Line};
use fori_core::{Error, Result};
use std::borrow::Cow;

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) enum Whitespace {
    #[default]
    Warn,
    Ignore,
    Fix,
    Error,
}
#[derive(Default)]
pub(super) struct Rules {
    pub zero: bool,
    pub overlap: bool,
    pub ignore_space: bool,
    pub context: Option<usize>,
    pub whitespace: Whitespace,
}
struct Row<'a> {
    bytes: Cow<'a, [u8]>,
    patched: bool,
}
pub(super) struct Image<'a> {
    rows: Vec<Row<'a>>,
    pub errors: usize,
}
fn fuzzy(mut a: &[u8], mut b: &[u8]) -> bool {
    fn trim(mut s: &[u8]) -> &[u8] {
        while let Some((b'\n' | b'\r', rest)) = s.split_last() {
            s = rest;
        }
        s
    }
    a = trim(a);
    b = trim(b);
    while let (Some((&x, xs)), Some((&y, ys))) = (a.split_first(), b.split_first()) {
        if x.is_ascii_whitespace() && y.is_ascii_whitespace() {
            a = xs.trim_ascii_start();
            b = ys.trim_ascii_start();
        } else if x == y {
            a = xs;
            b = ys;
        } else {
            return false;
        }
    }
    a.is_empty() && b.is_empty()
}
fn clean(line: &[u8], crlf: bool) -> Cow<'_, [u8]> {
    let suffix: &[u8] = if crlf && line.ends_with(b"\r\n") {
        b"\r\n".as_slice()
    } else if line.ends_with(b"\n") {
        b"\n"
    } else {
        b""
    };
    let body = line.strip_suffix(suffix).unwrap_or(line);
    let trimmed = body.trim_ascii_end();
    let indent = trimmed.iter().take_while(|b| matches!(b, b' ' | b'\t')).count();
    let (prefix, rest) = trimmed.split_at(indent);
    if body.len() == trimmed.len() && !prefix.windows(2).any(|p| p == b" \t") {
        return Cow::Borrowed(line);
    }
    let mut out = Vec::new();
    let mut spaces = 0;
    for &b in prefix {
        if b == b' ' {
            spaces += 1;
        } else {
            out.extend(std::iter::repeat_n(b'\t', 1 + spaces / 8));
            spaces = 0;
        }
    }
    out.extend(std::iter::repeat_n(b' ', spaces));
    out.extend_from_slice(rest);
    out.extend_from_slice(suffix);
    Cow::Owned(out)
}
struct Search<'a, 'data> {
    lines: &'a [Line<'data>],
    position: usize,
    begin: bool,
    end: bool,
    crlf: bool,
}
impl Search<'_, '_> {
    fn find(&self, rows: &[Row<'_>], rules: &Rules) -> Option<std::ops::Range<usize>> {
        let count = self.lines.iter().filter(|line| line.kind != Kind::Add).count();
        let last = rows.len().checked_sub(count)?;
        let begin = self.begin && !(rules.overlap && self.end && last != 0);
        if begin && self.end && last != 0 {
            return None;
        }
        let center = if begin {
            0
        } else if self.end {
            last
        } else {
            self.position.min(last)
        };
        let distance = if begin || self.end { 0 } else { center.max(last - center) };
        for offset in 0..=distance {
            let forward = center.checked_add(offset).filter(|&at| at <= last);
            let backward = center.checked_sub(offset).filter(|_| offset != 0);
            for at in forward.into_iter().chain(backward) {
                let range = at..at.checked_add(count)?;
                let actual = rows.get(range.clone())?;
                let expected = self.lines.iter().filter(|line| line.kind != Kind::Add);
                if actual.iter().zip(expected).all(|(row, line)| {
                    !row.patched
                        && (row.bytes == line.bytes
                            || if rules.ignore_space {
                                fuzzy(&row.bytes, line.bytes)
                            } else {
                                rules.whitespace == Whitespace::Fix
                                    && clean(&row.bytes, self.crlf) == clean(line.bytes, self.crlf)
                            })
                }) {
                    return Some(range);
                }
            }
        }
        None
    }
}
impl<'a> Image<'a> {
    pub(super) fn new(data: &'a [u8]) -> Self {
        Self {
            rows: data
                .split_inclusive(|&b| b == b'\n')
                .map(|bytes| Row { bytes: Cow::Borrowed(bytes), patched: false })
                .collect(),
            errors: 0,
        }
    }
    pub(super) fn finish(self) -> Vec<u8> {
        let mut out = Vec::new();
        for row in self.rows {
            out.extend_from_slice(&row.bytes);
        }
        out
    }
    pub(super) fn apply(&mut self, hunk: &Hunk<'a>, rules: &Rules) -> Result<bool> {
        let crlf = hunk.lines.iter().any(|l| l.kind != Kind::Add && l.bytes.ends_with(b"\r\n"));
        let mut search = Search {
            lines: &hunk.lines,
            position: hunk.new.saturating_sub(1),
            begin: hunk.old == 0 || hunk.old == 1 && !rules.zero,
            end: hunk.trailing == 0 && !rules.zero,
            crlf,
        };
        let (mut leading, mut trailing) = (hunk.leading, hunk.trailing);
        loop {
            if let Some(range) = search.find(&self.rows, rules) {
                self.replace(range, search.lines, rules, crlf)?;
                return Ok(true);
            }
            if leading.max(trailing) <= rules.context.unwrap_or(usize::MAX) {
                return Ok(false);
            }
            if search.begin || search.end {
                search.begin = false;
                search.end = false;
                continue;
            }
            if leading >= trailing {
                let Some((_, rest)) = search.lines.split_first() else { return Ok(false) };
                search.lines = rest;
                leading -= 1;
                search.position = search.position.checked_sub(1).unwrap_or(usize::MAX);
            }
            if trailing > leading {
                let Some((_, rest)) = search.lines.split_last() else { return Ok(false) };
                search.lines = rest;
                trailing -= 1;
            }
        }
    }
    fn replace(&mut self, range: std::ops::Range<usize>, lines: &[Line<'a>], rules: &Rules, crlf: bool) -> Result<()> {
        let invalid = || Error::invalid("patch context mismatch");
        let mut current = self.rows.get(range.clone()).ok_or_else(invalid)?.iter();
        let mut rows = Vec::new();
        let mut blank = 0usize;
        for line in lines {
            let bytes = match line.kind {
                Kind::Remove => {
                    current.next().ok_or_else(invalid)?;
                    blank = 0;
                    continue;
                }
                Kind::Common => {
                    let row = current.next().ok_or_else(invalid)?;
                    if !row.bytes.trim_ascii().is_empty() {
                        blank = 0;
                    }
                    row.bytes.clone()
                }
                Kind::Add => {
                    if line.bytes.trim_ascii().is_empty() {
                        blank += 1;
                    } else {
                        blank = 0;
                    }
                    let fixed = clean(line.bytes, crlf);
                    if fixed != line.bytes {
                        self.errors = self.errors.saturating_add(1);
                    }
                    if rules.whitespace == Whitespace::Fix { fixed } else { Cow::Borrowed(line.bytes) }
                }
            };
            rows.push(Row { bytes, patched: !rules.overlap });
        }
        if blank != 0 && range.end == self.rows.len() {
            self.errors = self.errors.saturating_add(1);
            if rules.whitespace == Whitespace::Fix {
                rows.truncate(rows.len().saturating_sub(blank));
            }
        }
        self.rows.splice(range, rows);
        Ok(())
    }
}
