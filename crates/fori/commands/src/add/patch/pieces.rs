//! One file's interactive decisions. Navigation never changes the index;
//! assemble accepted pieces in source order, not in the order visited.
mod edit;

use super::paint::Paint;
use crate::output_error;
use fori_core::{Error, Result};
use std::io::{BufRead, Read, Write};

struct Piece {
    text: Vec<u8>,
    display: Option<Vec<u8>>,
    answer: Option<bool>,
    // Split pieces show both copies of shared context, but the combined
    // patch must apply it only once. Never coalesce unrelated equal lines.
    overlap: usize,
}

fn invalid() -> Error {
    Error::invalid("invalid interactive hunk")
}
fn body(text: &[u8]) -> Result<&[u8]> {
    text.splitn(2, |b| *b == b'\n').nth(1).ok_or_else(invalid)
}
fn start(word: Option<&[u8]>, sign: u8) -> Result<usize> {
    let n =
        word.and_then(|s| s.strip_prefix(&[sign])).and_then(|s| s.split(|b| *b == b',').next()).ok_or_else(invalid)?;
    std::str::from_utf8(n).ok().and_then(|s| s.parse::<u32>().ok()).map(|v| v as usize).ok_or_else(invalid)
}
fn changes(text: &[u8]) -> bool {
    let mut change = false;
    let mut context = false;
    for line in text.split(|&b| b == b'\n') {
        match line.first() {
            Some(b'+' | b'-') if context => return true,
            Some(b'+' | b'-') => change = true,
            Some(b' ') if change => context = true,
            _ => (),
        }
    }
    false
}

fn ranges(text: &mut Vec<u8>, old: usize, removed: usize, new: usize, added: usize) -> Result<()> {
    for (sign, offset, count) in [("@@ -", old, removed), (" +", new, added)] {
        write!(text, "{sign}{offset}").map_err(output_error)?;
        if count != 1 {
            write!(text, ",{count}").map_err(output_error)?;
        }
    }
    Ok(())
}

// A split falls between change runs, never between the '-' and '+' of
// one replacement. A missing-newline marker belongs to the preceding line.
fn split(piece: &Piece) -> Result<Vec<Piece>> {
    let mut words = piece.text.split(|&b| b == b' ');
    words.next();
    let mut old = start(words.next(), b'-')?;
    let mut new = start(words.next(), b'+')?;
    let data = body(&piece.text)?;
    let mut pieces = Vec::new();
    let (mut pos, mut begin, mut overlap) = (0usize, 0usize, piece.overlap);
    let (mut removed, mut added, mut common) = (0usize, 0usize, 0usize);
    let mut gap = None;
    for line in data.split_inclusive(|&c| c == b'\n').chain(std::iter::once(&[][..])) {
        let change = matches!(line.first(), Some(b'+' | b'-'));
        if line.is_empty() || change && gap.is_some() {
            let bytes = data.get(begin..pos).ok_or_else(invalid)?;
            let mut text = Vec::new();
            ranges(&mut text, old, removed.saturating_add(common), new, added.saturating_add(common))?;
            text.extend_from_slice(b" @@\n");
            text.extend_from_slice(bytes);
            pieces.push(Piece { text, display: None, answer: None, overlap });
            if line.is_empty() {
                break;
            }
            let (at, leading) = gap.take().ok_or_else(invalid)?;
            old = old.checked_add(removed).and_then(|n| n.checked_add(leading)).ok_or_else(invalid)?;
            new = new.checked_add(added).and_then(|n| n.checked_add(leading)).ok_or_else(invalid)?;
            begin = at;
            overlap = pos.saturating_sub(at);
            common = common.saturating_sub(leading);
            removed = 0;
            added = 0;
        }
        match line.first() {
            Some(b'-') => removed = removed.saturating_add(1),
            Some(b'+') => added = added.saturating_add(1),
            Some(b' ' | b'\n') => {
                if removed != 0 || added != 0 {
                    gap.get_or_insert((pos, common));
                }
                common = common.saturating_add(1);
            }
            _ => (),
        }
        pos = pos.checked_add(line.len()).ok_or_else(invalid)?;
    }
    Ok(pieces)
}

pub(crate) struct Pieces {
    hunks: Vec<Piece>,
    current: usize,
    mode: bool,
    mode_prompt: &'static str,
    prompt: &'static str,
    editable: bool,
    index_prompt: bool,
    paint: Paint,
    manual_files: usize,
    backwards: bool,
}
enum Step {
    Edit,
    Done,
    Quit,
}

impl Pieces {
    pub(crate) fn new(patch: &[u8], mode: Option<Vec<u8>>, prompt: &'static str, editable: bool) -> Self {
        let mut hunks = Vec::new();
        let has_mode = mode.is_some();
        let header_only = patch.is_empty()
            && !has_mode
            && (matches!(prompt, "Stage addition" | "Stage deletion")
                || prompt.starts_with("Apply ")
                || prompt.starts_with("Unstage ")
                || prompt.starts_with("Discard "));
        if let Some(text) = mode {
            hunks.push(Piece { text, display: None, answer: None, overlap: 0 });
        }
        let mut text = Vec::new();
        for line in patch.split_inclusive(|&c| c == b'\n') {
            if line.starts_with(b"@@ ") && !text.is_empty() {
                hunks.push(Piece { text: std::mem::take(&mut text), display: None, answer: None, overlap: 0 });
            }
            text.extend_from_slice(line);
        }
        if !text.is_empty() || header_only {
            hunks.push(Piece { text, display: None, answer: None, overlap: 0 });
        }
        Self {
            hunks,
            current: 0,
            mode: has_mode,
            mode_prompt: "Stage mode change",
            prompt,
            editable: editable && !header_only,
            index_prompt: false,
            paint: Paint::default(),
            manual_files: 0,
            backwards: false,
        }
    }
    pub(crate) fn decorate(&mut self, ctx: &crate::Context<'_>, paint: &Paint, header: &mut Vec<u8>) -> Result<()> {
        if paint.enabled() {
            let mut rendered = Vec::new();
            self.render(paint, header, &mut rendered);
            let filtered = paint.filter(ctx, rendered)?;
            let mut lines = filtered.split_inclusive(|&b| b == b'\n');
            self.accept_display(header, &mut lines)?;
            if lines.next().is_some() {
                return Err(Error::invalid("mismatched output from interactive.diffFilter"));
            }
        } else {
            self.paint = paint.clone();
        }
        // Reprinting a deletion includes the file metadata, not the diff --git line.
        if self.prompt == "Stage deletion"
            && let Some(first) = self.hunks.first_mut()
        {
            let line = header.split_inclusive(|&b| b == b'\n').next().unwrap_or_default().len();
            let mut display = header.split_off(line);
            display.extend_from_slice(first.display.as_deref().unwrap_or(&first.text));
            first.display = Some(display);
        }
        Ok(())
    }
    /// Git's private-index prompt omits the navigation keys from its display.
    pub(crate) fn for_private_index(&mut self) {
        self.index_prompt = true;
    }

    pub(crate) fn render(&mut self, paint: &Paint, header: &[u8], rendered: &mut Vec<u8>) {
        self.paint = paint.clone();
        rendered.extend_from_slice(&paint.render(header));
        for hunk in &self.hunks {
            rendered.extend_from_slice(&paint.render(&hunk.text));
        }
    }
    pub(crate) fn accept_display<'a>(
        &mut self,
        header: &mut Vec<u8>,
        lines: &mut impl Iterator<Item = &'a [u8]>,
    ) -> Result<()> {
        let mismatch = || Error::invalid("mismatched output from interactive.diffFilter");
        let mut take = |text: &[u8]| -> Result<Vec<u8>> {
            let mut display = Vec::new();
            for _ in text.split_inclusive(|&b| b == b'\n') {
                display.extend_from_slice(lines.next().ok_or_else(mismatch)?);
            }
            Ok(display)
        };
        *header = take(header)?;
        for hunk in &mut self.hunks {
            hunk.display = Some(take(&hunk.text)?);
        }
        Ok(())
    }
    pub(crate) fn displayed_hunks(&mut self) -> impl Iterator<Item = (&[u8], &mut Vec<u8>)> {
        self.hunks.iter_mut().filter_map(|h| Some((h.text.as_slice(), h.display.as_mut()?)))
    }
    pub(crate) fn visit<H: fori_core::HashKind>(
        &mut self,
        ctx: &mut crate::Context<'_>,
        input: &mut impl BufRead,
        source: super::Edit<'_, H>,
        pos: usize,
        count: usize,
    ) -> Result<Option<usize>> {
        // Re-enter at the first hunk, retaining the decisions from earlier visits.
        self.current = 0;
        self.manual_files = count;
        if self.hunks.is_empty() {
            self.editable = false;
            self.hunks.push(Piece { text: Vec::new(), display: None, answer: None, overlap: 0 });
        }
        let quit = self.interact(&ctx.repo, ctx.out, input, source)?;
        ctx.line(b"")?;
        Ok(if quit {
            None
        } else if self.backwards {
            Some(pos.checked_sub(1).unwrap_or_else(|| count.saturating_sub(1)))
        } else if pos.saturating_add(1) < count {
            Some(pos.saturating_add(1))
        } else {
            Some(0)
        })
    }
    pub(crate) fn any_selected(&self) -> bool {
        self.hunks.iter().any(|p| p.answer == Some(true))
    }
    pub(crate) fn set_mode_prompt(&mut self, prompt: &'static str) {
        self.mode_prompt = prompt;
    }
    pub(crate) fn mode_selected(&self) -> bool {
        self.mode && self.hunks.first().is_some_and(|p| p.answer == Some(true))
    }
    pub(crate) fn assemble(&self) -> Result<Vec<u8>> {
        self.selected(false)
    }
    pub(crate) fn assemble_reverse(&self) -> Result<Vec<u8>> {
        self.selected(true)
    }
    fn selected(&self, reverse: bool) -> Result<Vec<u8>> {
        let mut selected = Vec::new();
        let mut previous = false;
        for piece in self.hunks.iter().skip(usize::from(self.mode)) {
            if piece.answer != Some(true) {
                previous = false;
                continue;
            }
            if previous && piece.overlap > 0 {
                let (context, tail) = body(&piece.text)?.split_at_checked(piece.overlap).ok_or_else(invalid)?;
                if !selected.ends_with(context) {
                    return Err(invalid());
                }
                selected.extend_from_slice(tail);
            } else {
                selected.extend_from_slice(&piece.text);
            }
            previous = true;
        }
        // Apply searches around the destination position. For a reverse
        // patch this is the '-' side. Preserve the source coordinate and
        // count only accepted edits, even when context repeats.
        if self.hunks.len() > 1 && !selected.is_empty() {
            let mut rebased = Vec::with_capacity(selected.len());
            let mut delta = 0isize;
            for line in selected.split_inclusive(|&c| c == b'\n') {
                if let Some(header) = line.strip_prefix(b"@@ -") {
                    let mut words = header.splitn(3, |&c| c == b' ');
                    let old = words.next().ok_or_else(invalid)?;
                    let new = words.next().and_then(|w| w.strip_prefix(b"+")).ok_or_else(invalid)?;
                    let (source, target) = if reverse { (new, old) } else { (old, new) };
                    let original = source.split(|&c| c == b',').next().ok_or_else(invalid)?;
                    let at =
                        std::str::from_utf8(original).ok().and_then(|s| s.parse::<usize>().ok()).ok_or_else(invalid)?;
                    let at = at
                        .checked_add(usize::from(source.ends_with(b",0")))
                        .and_then(|n| n.checked_add_signed(delta))
                        .and_then(|n| n.checked_sub(usize::from(target.ends_with(b",0"))))
                        .ok_or_else(invalid)?;
                    rebased.extend_from_slice(b"@@ -");
                    if !reverse {
                        rebased.extend_from_slice(old);
                        rebased.extend_from_slice(b" +");
                    }
                    write!(rebased, "{at}").map_err(output_error)?;
                    if let Some(comma) = target.iter().position(|&c| c == b',') {
                        rebased.extend_from_slice(target.get(comma..).ok_or_else(invalid)?);
                    }
                    if reverse {
                        rebased.extend_from_slice(b" +");
                        rebased.extend_from_slice(new);
                    }
                    rebased.push(b' ');
                    rebased.extend_from_slice(words.next().ok_or_else(invalid)?);
                } else {
                    match (line.first(), reverse) {
                        (Some(b'+'), false) | (Some(b'-'), true) => delta = delta.saturating_add(1),
                        (Some(b'-'), false) | (Some(b'+'), true) => delta = delta.saturating_sub(1),
                        _ => (),
                    }
                    rebased.extend_from_slice(line);
                }
            }
            return Ok(rebased);
        }
        Ok(selected)
    }
    fn edited(&mut self, old: &[u8], draft: &[u8], stage: Option<super::Stage<'_>>) -> Result<bool> {
        self.edited_with(
            draft,
            |text, draft| super::edit_hunk(old, text, draft, stage.map(|s| s.path)),
            |pieces| {
                let Ok(patch) = pieces.assemble() else { return Ok(false) };
                if let Some(stage) = stage {
                    return Ok(stage.apply(old, &patch, super::Target::Check(pieces), None)?.is_some());
                }
                Ok(crate::apply::selected(old, &patch, false, true).is_ok_and(|image| image.is_some()))
            },
        )
    }
    pub(crate) fn edited_with(
        &mut self,
        draft: &[u8],
        prepare: impl FnOnce(&mut Vec<u8>, &[u8]) -> Result<bool>,
        check: impl FnOnce(&Self) -> Result<bool>,
    ) -> Result<bool> {
        let mut text = Vec::new();
        let restored;
        let draft = if !draft.starts_with(b"@@ ") && matches!(draft.first(), Some(b' ' | b'-' | b'+')) {
            let header = self
                .hunks
                .get(self.current)
                .ok_or_else(invalid)?
                .text
                .split_inclusive(|&c| c == b'\n')
                .next()
                .ok_or_else(invalid)?;
            restored = [header, draft].concat();
            restored.as_slice()
        } else {
            draft
        };
        if !prepare(&mut text, draft)? {
            return Ok(false);
        }
        edit::recount(&mut text)?;
        let piece = self.hunks.get_mut(self.current).ok_or_else(invalid)?;
        let saved = std::mem::replace(&mut piece.text, text);
        let answer = piece.answer.replace(true);
        let accepted = check(self);
        if matches!(accepted, Ok(true)) {
            let piece = self.hunks.get_mut(self.current).ok_or_else(invalid)?;
            piece.display = self.paint.edited(&piece.text);
            self.advance(false);
            return Ok(true);
        }
        let piece = self.hunks.get_mut(self.current).ok_or_else(invalid)?;
        piece.text = saved;
        piece.answer = answer;
        accepted
    }
    fn advance(&mut self, back: bool) {
        let next = self.current.saturating_add(1);
        let mut order = (next..self.hunks.len()).chain(0..self.current);
        let pending = |i: &usize| self.hunks.get(*i).is_some_and(|p| p.answer.is_none());
        self.current = if back { order.rev().find(pending) } else { order.find(pending) }
            .unwrap_or(if self.manual_files != 0 { 0 } else { self.hunks.len() });
    }
    fn list(&self, out: &mut dyn Write, start: usize) -> Result<usize> {
        let end = start.saturating_add(20).min(self.hunks.len());
        for (index, p) in self.hunks.iter().enumerate().take(end).skip(start) {
            let marker = match p.answer {
                Some(true) => '+',
                Some(false) => '-',
                None => ' ',
            };
            let mut lines = p.text.split(|&b| b == b'\n');
            let header = lines.next().unwrap_or_default();
            let mut row = Vec::with_capacity(80);
            for range in header.split(|&b| b == b' ').skip(1).take(2) {
                row.push(b' ');
                row.extend_from_slice(range);
                if !range.contains(&b',') {
                    row.extend_from_slice(b",1");
                }
            }
            row.push(b' ');
            row.resize(row.len().max(20), b' ');
            let summary = lines.find(|s| matches!(s.first(), Some(b'+' | b'-'))).unwrap_or_default();
            row.extend_from_slice(summary.get(..80usize.saturating_sub(row.len())).unwrap_or(summary));
            write!(out, "{marker}{:2}: ", index.saturating_add(1)).map_err(output_error)?;
            out.write_all(&row).and_then(|()| out.write_all(b"\n")).map_err(output_error)?;
        }
        Ok(end)
    }
    fn search(&self, out: &mut dyn Write, arg: &[u8]) -> Result<usize> {
        let pattern = std::str::from_utf8(arg)
            .map_err(|_| Error::invalid("invalid expression encoding"))
            .and_then(crate::grep::pattern::message_expression)
            .and_then(|pattern| {
                regex::bytes::RegexBuilder::new(&pattern)
                    .unicode(false)
                    .build()
                    .map_err(|_| Error::invalid("invalid regular expression"))
            });
        match pattern {
            Ok(re) => {
                // Search the current hunk first, then wrap, with line-local anchors.
                for i in (self.current..self.hunks.len()).chain(0..self.current) {
                    let text = &self.hunks.get(i).ok_or_else(invalid)?.text;
                    if text
                        .split_inclusive(|&b| b == b'\n')
                        .any(|line| re.is_match(line.strip_suffix(b"\n").unwrap_or(line)))
                    {
                        return Ok(i);
                    }
                }
                self.paint.error(out, &[b"No hunk matches the given pattern"])?;
            }
            Err(e) => self.paint.error(out, &[b"Malformed search regexp ", arg, b": ", e.to_string().as_bytes()])?,
        }
        Ok(self.current)
    }
    fn ask(&mut self, out: &mut dyn Write, input: &mut impl BufRead, mut print: bool) -> Result<Step> {
        while let Some(piece) = self.hunks.get(self.current) {
            let n = self.hunks.len();
            let ordinal = self.current.saturating_add(1);
            let mode = self.mode && self.current == 0;
            let other = self.hunks.iter().enumerate().any(|(i, p)| i != self.current && p.answer.is_none());
            let split_ok = !mode && changes(&piece.text);
            let mut options = String::from("y,n,q,a,d,");
            if n > 1 {
                options.push_str(if other { "k,K,j,J,g,/," } else { "K,J,g,/," });
            }
            if split_ok {
                options.push_str("s,");
            }
            if !mode && self.editable {
                options.push_str("e,");
            }
            // A header-only addition has a decision but no hunk to print.
            let empty_addition = piece.text.is_empty()
                && (self.prompt == "Stage addition"
                    || self.prompt.starts_with("Apply addition")
                    || self.prompt.starts_with("Unstage addition")
                    || self.prompt.starts_with("Discard addition"));
            if !empty_addition {
                if self.manual_files > 1 {
                    options.push_str(">,<,");
                }
                options.push_str("p,P,");
            }
            let prompt = if mode { self.mode_prompt } else { self.prompt };
            let was = match piece.answer {
                Some(true) => " (was: y)",
                Some(false) => " (was: n)",
                None => "",
            };
            if print {
                if let Some(text) = &piece.display {
                    out.write_all(text)
                } else if self.paint.enabled() {
                    out.write_all(&self.paint.render(&piece.text))
                } else {
                    out.write_all(&piece.text)
                }
                .map_err(output_error)?;
            }
            let colours = &self.paint.interactive;
            out.write_all(colours.slot("prompt", b"\x1b[1;34m")).map_err(output_error)?;
            let shown = if self.index_prompt { "y,n,q,a,d," } else { &options };
            write!(out, "({ordinal}/{n}) {prompt}{was} [{shown}?]? ").map_err(output_error)?;
            out.write_all(colours.reset()).map_err(output_error)?;
            let Some(line) = read(out, input)? else { return Ok(Step::Quit) };
            print = true;
            let Some((&key, arg)) = line.split_first() else {
                print = false;
                continue;
            };
            // Whitespace is input, not permission to accept a padded decision.
            if !arg.is_empty() && !matches!(key, b'g' | b'G' | b'/') {
                self.paint.error(out, &[b"Only one letter is expected, got '", &line, b"'"])?;
                print = false;
                continue;
            }
            let key = match key {
                b'Y' | b'N' | b'A' | b'D' | b'Q' => key.to_ascii_lowercase(),
                _ => key,
            };
            match key {
                b'g' if n > 1 => {
                    let mut number = arg.trim_ascii().to_vec();
                    let mut start = self.current.saturating_sub(10).max(usize::from(self.mode));
                    while number.is_empty() {
                        start = self.list(out, start)?;
                        let more = if start < n { " (<ret> to see more)" } else { "" };
                        write!(out, "go to which hunk{more}? ").map_err(output_error)?;
                        let Some(raw) = read(out, input)? else { return Ok(Step::Quit) };
                        number = raw;
                    }
                    let number = number.trim_ascii();
                    print = false;
                    match std::str::from_utf8(number).ok().and_then(|s| s.parse::<i128>().ok()) {
                        Some(i) if i > 0 && i <= n as i128 => {
                            let target = usize::try_from(i).map_err(|_| invalid())?.saturating_sub(1);
                            print = target != self.current;
                            self.current = target;
                        }
                        Some(_) => self.paint.error(out, &[format!("Sorry, only {n} hunks available.").as_bytes()])?,
                        None => self.paint.error(out, &[b"Invalid number: '", number, b"'"])?,
                    }
                }
                b'/' if n > 1 => {
                    let reply;
                    let pattern = if arg.is_empty() {
                        out.write_all(b"search for regex? ").map_err(output_error)?;
                        let Some(raw) = read(out, input)? else { return Ok(Step::Quit) };
                        reply = raw;
                        &reply[..]
                    } else {
                        arg
                    };
                    let target = if pattern.is_empty() { self.current } else { self.search(out, pattern)? };
                    print = target != self.current;
                    self.current = target;
                }
                b'y' | b'n' | b'a' | b'd' => {
                    let accept = matches!(key, b'y' | b'a');
                    let previous = self.current;
                    let rest = matches!(key, b'a' | b'd');
                    if rest {
                        for p in self.hunks.iter_mut().skip(self.current) {
                            p.answer.get_or_insert(accept);
                        }
                    } else {
                        self.hunks.get_mut(self.current).ok_or_else(invalid)?.answer = Some(accept);
                    }
                    self.advance(false);
                    print = self.current != previous;
                }
                b'>' | b'<' if options.contains(char::from(key)) => {
                    self.backwards = key == b'<';
                    return Ok(Step::Done);
                }
                b'q' => return Ok(Step::Quit),
                b'e' if !mode && self.editable => return Ok(Step::Edit),
                b'K' if n > 1 => self.current = self.current.checked_sub(1).unwrap_or_else(|| n.saturating_sub(1)),
                b'J' if n > 1 => self.current = if ordinal < n { ordinal } else { 0 },
                b'k' | b'j' if other => self.advance(key == b'k'),
                b's' if split_ok => {
                    let parts = split(piece)?;
                    out.write_all(colours.slot("header", b"\x1b[1m")).map_err(output_error)?;
                    write!(out, "Split into {} hunks.", parts.len()).map_err(output_error)?;
                    out.write_all(colours.reset()).and_then(|()| out.write_all(b"\n")).map_err(output_error)?;
                    self.hunks.splice(self.current..ordinal, parts);
                }
                b'p' | b'P' => (),
                b'?' => {
                    let action = self.prompt.split_whitespace().next().unwrap_or("accept").to_ascii_lowercase();
                    let destination = match action.as_str() {
                        "apply" => self.prompt.find(" to "),
                        "discard" => self.prompt.find(" from "),
                        _ => None,
                    }
                    .and_then(|start| self.prompt.get(start..))
                    .unwrap_or_default();
                    let help = colours.slot("help", b"\x1b[1;31m");
                    let reset = if help.is_empty() { b"" } else { colours.reset() };
                    out.write_all(help).map_err(output_error)?;
                    write!(out, "y - {action} this hunk{destination}\nn - do not {action} this hunk{destination}\nq - quit; do not {action} this hunk or any of the remaining ones\na - {action} this hunk and all later hunks in the file\nd - do not {action} this hunk or any of the later hunks in the file\n").map_err(output_error)?;
                    out.write_all(reset).map_err(output_error)?;
                    for (option, text) in [
                        ('j', "go to the next undecided hunk, roll over at the bottom"),
                        ('J', "go to the next hunk, roll over at the bottom"),
                        ('k', "go to the previous undecided hunk, roll over at the top"),
                        ('K', "go to the previous hunk, roll over at the top"),
                        ('g', "select a hunk to go to"),
                        ('/', "search for a hunk matching the given regex"),
                        ('s', "split the current hunk into smaller hunks"),
                        ('e', "manually edit the current hunk"),
                        ('p', "print the current hunk"),
                        ('P', "print the current hunk using the pager"),
                        ('>', "go to the next file, roll over at the bottom"),
                        ('<', "go to the previous file, roll over at the top"),
                        ('?', "print help"),
                    ] {
                        if option == '?' || options.contains(option) {
                            out.write_all(help).map_err(output_error)?;
                            write!(out, "{option} - {text}").map_err(output_error)?;
                            out.write_all(reset).and_then(|()| out.write_all(b"\n")).map_err(output_error)?;
                        }
                    }
                    if self.manual_files != 0 && self.hunks.iter().all(|p| p.answer.is_some()) {
                        let yes = self.hunks.iter().filter(|p| p.answer == Some(true)).count();
                        out.write_all(help).map_err(output_error)?;
                        writeln!(out, "HUNKS SUMMARY - Hunks: {n}, USE: {yes}, SKIP: {}", n.saturating_sub(yes))
                            .map_err(output_error)?;
                        out.write_all(reset).and_then(|()| out.write_all(b"\n")).map_err(output_error)?;
                    }
                    print = false;
                }
                _ => {
                    let message: &[u8] = match key {
                        b'>' if self.manual_files != 0 => b"No next file",
                        b'<' if self.manual_files != 0 => b"No previous file",
                        b'K' | b'J' => b"No other hunk",
                        b'k' | b'j' => b"No other undecided hunk",
                        b'g' => b"No other hunks to goto",
                        b'/' => b"No other hunks to search",
                        b's' => b"Sorry, cannot split this hunk",
                        b'e' => b"Sorry, cannot edit this hunk",
                        _ => {
                            self.paint.error(out, &[b"Unknown command '", &line, b"' (use '?' for help)"])?;
                            print = false;
                            continue;
                        }
                    };
                    self.paint.error(out, &[message])?;
                    print = false;
                }
            }
        }
        Ok(Step::Done)
    }
}
pub(super) fn read(out: &mut dyn Write, input: &mut impl BufRead) -> Result<Option<Vec<u8>>> {
    out.flush().map_err(output_error)?;
    let mut line = Vec::new();
    let n = input.take(4097).read_until(b'\n', &mut line).map_err(|e| Error::io("read answer", "stdin", e))?;
    if n > 4096 {
        return Err(Error::invalid("answer too long"));
    }
    if line.last() == Some(&b'\n') {
        line.pop();
        if line.last() == Some(&b'\r') {
            line.pop();
        }
    }
    Ok((n > 0).then_some(line))
}
