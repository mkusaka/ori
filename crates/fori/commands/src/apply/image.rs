use super::hunk::{Hunk, Kind, Line};
use fori_core::{Error, Result};
use std::borrow::Cow;

#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) enum Whitespace {
    #[default]
    Warn,
    Ignore,
    Fix,
    Error,
}
#[derive(Default)]
pub(crate) struct Rules {
    pub zero: bool,
    pub overlap: bool,
    pub ignore_space: bool,
    pub no_add: bool,
    pub context: Option<usize>,
    pub whitespace: Whitespace,
    pub style: super::space::Style,
}
struct Row<'a> {
    bytes: Cow<'a, [u8]>,
    patched: bool,
}
pub(super) struct Image<'a> {
    rows: Vec<Row<'a>>,
    pub errors: usize,
    pub violations: Vec<(&'a [u8], bool)>,
    pub blank_eof: bool,
    pub position: usize,
    pub reduced: Option<(usize, usize)>,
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
        // With --whitespace=fix a patch can describe blank lines which
        // have already been trimmed from the preimage. A nonblank part
        // still has to match: do not anchor on a run of virtual blanks.
        let blanks = if rules.whitespace == Whitespace::Fix && rules.style.eof() {
            self.lines
                .iter()
                .rev()
                .filter(|line| line.kind != Kind::Add)
                .take_while(|line| line.bytes.trim_ascii().is_empty())
                .count()
        } else {
            0
        };
        let optional = if blanks < count { blanks } else { 0 };
        let last = rows.len().checked_sub(count - optional)?;
        let first = if self.end { rows.len().saturating_sub(count) } else { 0 };
        let begin = self.begin && !(rules.overlap && self.end && first != 0);
        if begin && first != 0 {
            return None;
        }
        let center = if begin { 0 } else { self.position.clamp(first, last) };
        let distance = if begin { 0 } else { (center - first).max(last - center) };
        for offset in 0..=distance {
            let forward = center.checked_add(offset).filter(|&at| at <= last);
            let backward = center.checked_sub(offset).filter(|&at| offset != 0 && at >= first);
            for at in forward.into_iter().chain(backward) {
                let range = at..at.checked_add(count)?.min(rows.len());
                let actual = rows.get(range.clone())?;
                let expected = self.lines.iter().filter(|line| line.kind != Kind::Add);
                if actual.iter().zip(expected).all(|(row, line)| {
                    !row.patched
                        && (row.bytes == line.bytes
                            || if rules.ignore_space {
                                fuzzy(&row.bytes, line.bytes)
                            } else {
                                rules.whitespace == Whitespace::Fix
                                    && rules.style.clean(&row.bytes, self.crlf)
                                        == rules.style.clean(line.bytes, self.crlf)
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
            violations: Vec::new(),
            blank_eof: false,
            position: 0,
            reduced: None,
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
                self.position = range.start;
                self.reduced = ((leading, trailing) != (hunk.leading, hunk.trailing)).then_some((leading, trailing));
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
        // Only a match that needed whitespace correction also rewrites
        // context. Exact matches and --ignore-space-change keep local bytes.
        let normalize = rules.whitespace == Whitespace::Fix
            && !rules.ignore_space
            && current
                .clone()
                .zip(lines.iter().filter(|line| line.kind != Kind::Add))
                .any(|(row, line)| row.bytes != line.bytes);
        let mut rows = Vec::new();
        let mut blank = 0usize;
        for line in lines {
            let bytes = match line.kind {
                Kind::Add if rules.no_add => continue,
                Kind::Remove => {
                    if current.next().is_none() && !line.bytes.trim_ascii().is_empty() {
                        return Err(invalid());
                    }
                    blank = 0;
                    continue;
                }
                Kind::Common => {
                    if let Some(row) = current.next() {
                        if !row.bytes.trim_ascii().is_empty() {
                            blank = 0;
                        }
                        if normalize { rules.style.clean(line.bytes, crlf) } else { row.bytes.clone() }
                    } else if !line.bytes.trim_ascii().is_empty() {
                        return Err(invalid());
                    } else if rules.ignore_space {
                        Cow::Borrowed(line.bytes)
                    } else {
                        rules.style.clean(line.bytes, crlf)
                    }
                }
                Kind::Add => {
                    if line.bytes.trim_ascii().is_empty() {
                        blank += 1;
                    } else {
                        blank = 0;
                    }
                    let fixed = rules.style.clean(line.bytes, crlf);
                    if fixed != line.bytes {
                        if self.errors < 5 && rules.whitespace != Whitespace::Ignore {
                            self.violations.push((line.bytes, crlf));
                        }
                        self.errors = self.errors.saturating_add(1);
                    }
                    if rules.whitespace == Whitespace::Fix { fixed } else { Cow::Borrowed(line.bytes) }
                }
            };
            rows.push(Row { bytes, patched: !rules.overlap });
        }
        if rules.style.eof() && blank != 0 && range.end == self.rows.len() {
            self.blank_eof = true;
            self.errors = self.errors.saturating_add(1);
            if rules.whitespace == Whitespace::Fix {
                rows.truncate(rows.len().saturating_sub(blank));
            }
        }
        self.rows.splice(range, rows);
        Ok(())
    }
}
