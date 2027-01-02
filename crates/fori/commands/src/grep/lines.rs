use super::options::{Binary, Groups, Options, Output, Term};
use crate::output_error;
use fori_core::Result;
use memchr::{memchr, memrchr};
use std::io::Write;
use std::ops::Range;

#[derive(Default)]
pub(super) struct Matches {
    pub bytes: Vec<u8>,
    pub hit: bool,
    pub shown: bool,
    /// Where the first lines begin; binary notices before them take no mark.
    first: usize,
}

impl Matches {
    /// What precedes the first lines, and the rest.
    pub(super) fn split(&self) -> (&[u8], &[u8]) {
        self.bytes.split_at_checked(self.first).unwrap_or((&[], &self.bytes))
    }
}

pub(super) struct Candidate<'a> {
    data: &'a [u8],
    possible: bool,
}

impl Options {
    fn next(&self, line: &[u8], start: usize) -> Result<Option<Range<usize>>> {
        let mut best: Option<Range<usize>> = None;
        for pattern in &self.patterns {
            if let Some(span) = pattern.find(line, start)?
                && best
                    .as_ref()
                    .is_none_or(|prev| span.start < prev.start || (span.start == prev.start && span.end > prev.end))
            {
                best = Some(span);
            }
        }
        Ok(best)
    }

    fn highlight(&self, out: &mut Vec<u8>, line: &[u8], sep: u8, colours: &super::colour::Colours) -> Result<()> {
        let mark = if sep == b':' { &colours.matched } else { &colours.other_match };
        if self.only {
            mark.paint(out, line);
            return Ok(());
        }
        let normal = match sep {
            b':' => &colours.selected,
            b'=' => &colours.function,
            _ => &colours.context,
        };
        let mut start = 0;
        while let Some(span) = self.next(line, start)? {
            if span.is_empty() {
                break;
            }
            normal.paint(out, line.get(start..span.start).unwrap_or_default());
            start = span.end;
            mark.paint(out, line.get(span).unwrap_or_default());
        }
        normal.paint(out, line.get(start..).unwrap_or_default());
        Ok(())
    }

    fn evaluate(
        &self,
        groups: &Groups,
        line: &[u8],
        mut seen: Option<&mut [bool]>,
        col: &mut usize,
        inverted: bool,
    ) -> Result<bool> {
        let mut any = false;
        for (i, group) in groups.iter().enumerate() {
            let mut all = true;
            for (not, term) in group {
                let hit = match term {
                    Term::Leaf(id) => {
                        let p =
                            self.patterns.get(*id).ok_or_else(|| fori_core::Error::invalid("missing grep pattern"))?;
                        let found = p.find(line, 0)?;
                        // Only positive terms in the final expression contribute a column.
                        if inverted == *not
                            && let Some(span) = &found
                        {
                            *col = (*col).min(span.start);
                        }
                        found.is_some()
                    }
                    Term::Nested(nested) => self.evaluate(nested, line, None, col, inverted != *not)?,
                };
                if hit == *not {
                    all = false;
                    if !self.column {
                        break;
                    }
                }
            }
            any |= all;
            if all && let Some(slot) = seen.as_deref_mut().and_then(|s| s.get_mut(i)) {
                *slot = true;
            }
            if any && !self.column && seen.is_none() {
                break;
            }
        }
        Ok(any)
    }

    fn select(&self, line: &[u8], seen: Option<&mut [bool]>) -> Result<Option<usize>> {
        let mut col = usize::MAX;
        let any = self.evaluate(&self.groups, line, seen, &mut col, self.invert)?;
        Ok((any != self.invert).then_some(if col == usize::MAX { 1 } else { col.saturating_add(1) }))
    }

    fn all_groups(&self, data: &[u8]) -> Result<bool> {
        let mut seen = vec![false; self.groups.len()];
        for (_, line) in lines(data) {
            self.select(line, Some(&mut seen))?;
            if seen.iter().all(|&b| b) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn filename(&self, out: &mut Vec<u8>, name: &[u8]) {
        if let Some(colours) = &self.colours {
            colours.filename.paint(out, name);
        } else {
            out.extend_from_slice(name);
        }
    }

    fn sign(&self, out: &mut Vec<u8>, sep: u8) {
        if self.zero {
            out.push(0);
        } else if let Some(colours) = &self.colours {
            colours.separator.paint(out, &[sep]);
        } else {
            out.push(sep);
        }
    }

    fn divider(&self) -> &[u8] {
        self.colours.as_ref().map_or(b"--\n", |c| c.divider.as_slice())
    }

    pub(super) fn separator(&self) -> &[u8] {
        if self.separate {
            b"\n"
        } else if self.before != 0 || self.after != 0 || self.body {
            self.divider()
        } else {
            b""
        }
    }

    // Reject an entire file before attribute lookup, binary detection and
    // path quoting. A proven miss can still produce output for -L.
    pub(super) fn candidate<'a>(&self, data: &'a [u8]) -> Option<Candidate<'a>> {
        let possible = self.invert || self.possible(&self.groups, data);
        (possible || (!self.all && self.output == Output::Names(false))).then_some(Candidate { data, possible })
    }

    fn possible(&self, groups: &Groups, data: &[u8]) -> bool {
        groups.iter().any(|g| {
            g.iter().all(|(neg, term)| {
                *neg || match term {
                    Term::Leaf(id) => self.patterns.get(*id).is_none_or(|p| p.possible(data)),
                    Term::Nested(nested) => self.possible(nested, data),
                }
            })
        })
    }

    pub(super) fn search(
        &self,
        candidate: Candidate<'_>,
        name: &[u8],
        kind: super::FileKind<'_>,
        out: &mut Matches,
    ) -> Result<()> {
        let Candidate { data, possible } = candidate;
        if self.all && !self.all_groups(data)? {
            return Ok(());
        }
        let binary = self.binary != Binary::Text
            && kind.binary.unwrap_or_else(|| memchr(0, data.get(..8000).unwrap_or(data)).is_some());
        if binary && self.binary == Binary::Skip {
            return Ok(());
        }
        let mut count = 0usize;
        let mut until = 0;
        let mut display =
            Display { options: self, name, out, last: 0, attempted: false, signature: None, finder: kind.finder };
        let mut in_body = false;
        if possible
            && self.output == Output::Count
            && !self.invert
            && let [group] = self.groups.as_slice()
            && let [(false, Term::Leaf(id))] = group.as_slice()
            && let Some(pattern) = self.patterns.get(*id)
            && let Some(fast) = pattern
                .count_literal_lines(data, self.max.unwrap_or(usize::MAX).min(if self.quiet { 1 } else { usize::MAX }))
        {
            count = fast;
        } else if possible {
            for (index, (offset, line)) in lines(data).enumerate() {
                let n = index.saturating_add(1);
                let limited = self.max.is_some_and(|max| count >= max);
                if in_body && (display.function(line) || empty_line(line)) {
                    let next = lines(data.get(offset..).unwrap_or_default()).map(|(_, s)| s).find(|s| !empty_line(s));
                    in_body = next.is_some_and(|s| !display.function(s));
                }
                if limited && n > until && !in_body {
                    break;
                }
                let col = if limited { None } else { self.select(line, None)? };
                if let Some(column) = col {
                    count = count.saturating_add(1);
                    match self.output {
                        _ if self.quiet => break,
                        Output::Names(_) => break,
                        Output::Count => continue,
                        Output::Lines if binary => {
                            display.out.bytes.extend_from_slice(b"Binary file ");
                            self.filename(&mut display.out.bytes, name);
                            display.out.bytes.extend_from_slice(b" matches\n");
                            break;
                        }
                        Output::Lines => (),
                    }
                    display.before(data.get(..offset).unwrap_or_default(), n, line)?;
                    in_body = self.body;
                    display.line(n, column, line, true)?;
                    until = n.saturating_add(self.after);
                } else if in_body || n <= until {
                    // A match beyond -m remains context, but --column
                    // still reports the position when the line matches.
                    let column = if limited && self.column { self.select(line, None)?.unwrap_or(0) } else { 0 };
                    display.line(n, column, line, false)?;
                }
            }
        }
        let hit = count != 0;
        if self.quiet {
            out.hit |= hit != (self.output == Output::Names(false));
            return Ok(());
        }
        match self.output {
            Output::Names(want) => {
                if want != hit {
                    return Ok(());
                }
                self.filename(&mut out.bytes, name);
                out.bytes.push(if self.zero { 0 } else { b'\n' });
            }
            Output::Count if hit => {
                if !self.hide {
                    self.filename(&mut out.bytes, name);
                    self.sign(&mut out.bytes, b':');
                }
                writeln!(&mut out.bytes, "{count}").map_err(output_error)?;
            }
            _ if !hit => return Ok(()),
            _ => (),
        }
        out.hit = true;
        Ok(())
    }
}

fn empty_line(line: &[u8]) -> bool {
    line.iter().all(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
}

fn lines(data: &[u8]) -> impl Iterator<Item = (usize, &[u8])> {
    data.split_inclusive(|&b| b == b'\n').scan(0usize, |at, line| {
        let begin = *at;
        *at = begin.saturating_add(line.len());
        Some((begin, line.strip_suffix(b"\n").unwrap_or(line)))
    })
}

struct Display<'a> {
    finder: Option<super::Finder<'a>>,
    options: &'a Options,
    name: &'a [u8],
    out: &'a mut Matches,
    last: usize,
    attempted: bool,
    signature: Option<usize>,
}

impl Display<'_> {
    fn function(&mut self, line: &[u8]) -> bool {
        if let Some(finder) = &mut self.finder {
            return finder.find(line).is_some();
        }
        line.first().is_some_and(|b| b.is_ascii_alphabetic() || matches!(b, b'_' | b'$'))
    }

    fn before(&mut self, prefix: &[u8], n: usize, hit: &[u8]) -> Result<()> {
        let last = self.last + 1;
        let context = n.saturating_sub(self.options.before).max(last);
        let mut first = n;
        let mut from = context;
        let mut signature = self.options.function;
        let mut comments = false;
        self.signature = None;
        if self.options.body {
            comments = self.function(hit);
            signature |= !comments;
            from = last;
        }
        let previous = prefix.strip_suffix(b"\n").unwrap_or(prefix).rsplit(|&b| b == b'\n');
        for (number, line) in (last..n).rev().zip(previous) {
            if number < from {
                if !self.options.function || !signature {
                    break;
                }
                if self.function(line) {
                    self.signature = Some(number);
                    self.line(number, 0, line, false)?;
                    break;
                }
                continue;
            }
            let function = (comments || signature) && self.function(line);
            if comments && (function || empty_line(line)) {
                comments = false;
                from = context;
                if number < from {
                    if signature && function {
                        self.signature = Some(number);
                        self.line(number, 0, line, false)?;
                        break;
                    }
                    continue;
                }
            }
            first = number;
            if signature && function {
                self.signature = Some(number);
                signature = false;
                comments = self.options.body;
            }
        }
        let mut pos = prefix.len();
        for _ in first..n {
            let Some(bytes) = prefix.get(..pos.saturating_sub(1)) else { break };
            pos = memrchr(b'\n', bytes).map_or(0, |i| i.saturating_add(1));
        }
        for (number, (_, line)) in (first..n).zip(lines(prefix.get(pos..).unwrap_or_default())) {
            self.line(number, 0, line, false)?;
        }
        Ok(())
    }

    fn line(&mut self, number: usize, column: usize, bytes: &[u8], selected: bool) -> Result<()> {
        if (self.options.before != 0 || self.options.after != 0 || self.options.body)
            && self.last != 0
            && number > self.last + 1
        {
            self.out.bytes.extend_from_slice(self.options.divider());
        }
        if !self.options.only {
            return self.print(number, column, bytes, selected);
        }
        // A context line can open a hunk without printing a match or a header.
        // The threaded output drops only the first marker, not those that follow it.
        if self.last == 0 && self.attempted && (self.out.shown || self.options.threads != 1) {
            self.out.bytes.extend_from_slice(self.options.separator());
        }
        self.attempted = true;
        let mut start = 0;
        while start < bytes.len() {
            let Some(span) = self.options.next(bytes, start)? else { break };
            if span.is_empty() {
                break;
            }
            start = span.end;
            let pos = span.start.saturating_add(1);
            self.print(number, pos, bytes.get(span).unwrap_or_default(), selected)?;
        }
        Ok(())
    }

    fn print(&mut self, number: usize, column: usize, bytes: &[u8], selected: bool) -> Result<()> {
        let opts = self.options;
        let out = &mut self.out.bytes;
        if self.last == 0 {
            if self.out.shown {
                out.extend_from_slice(opts.separator());
            } else {
                self.out.first = out.len();
            }
            self.out.shown = true;
            if opts.heading {
                opts.filename(out, self.name);
                out.push(b'\n');
            }
        }
        self.last = number;
        let sep = if self.signature == Some(number) {
            b'='
        } else if !selected {
            b'-'
        } else {
            b':'
        };
        if !opts.heading && !opts.hide {
            opts.filename(out, self.name);
            opts.sign(out, sep);
        }
        if let Some(colours) = &opts.colours {
            if opts.line {
                colours.line.number(out, number)?;
                opts.sign(out, sep);
            }
            if opts.column && column != 0 {
                colours.column.number(out, column)?;
                opts.sign(out, sep);
            }
            opts.highlight(out, bytes, sep, colours)?;
        } else {
            if opts.line {
                write!(out, "{number}").map_err(output_error)?;
                opts.sign(out, sep);
            }
            if opts.column && column != 0 {
                write!(out, "{column}").map_err(output_error)?;
                opts.sign(out, sep);
            }
            out.extend_from_slice(bytes);
        }
        out.push(b'\n');
        Ok(())
    }
}
