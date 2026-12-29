//! One file's interactive decisions. Navigation never changes the index;
//! assemble accepted pieces in source order, not in the order visited.
use crate::output_error;
use fori_core::{Error, Result};
use std::io::{BufRead, Read, Write};

struct Piece {
    text: Vec<u8>,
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
            let mut text =
                format!("@@ -{old},{} +{new},{} @@\n", removed.saturating_add(common), added.saturating_add(common))
                    .into_bytes();
            text.extend_from_slice(bytes);
            pieces.push(Piece { text, answer: None, overlap });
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
    prompt: &'static str,
    editable: bool,
    manual: bool,
    pub(super) backwards: bool,
}
pub(crate) enum Step {
    Edit(Vec<u8>),
    Done,
    Quit,
}

impl Pieces {
    pub(crate) fn new(patch: &[u8], mode: Option<Vec<u8>>, prompt: &'static str, editable: bool) -> Self {
        let mut hunks = Vec::new();
        let has_mode = mode.is_some();
        if let Some(text) = mode {
            hunks.push(Piece { text, answer: None, overlap: 0 });
        }
        let mut text = Vec::new();
        for line in patch.split_inclusive(|&c| c == b'\n') {
            if line.starts_with(b"@@ ") && !text.is_empty() {
                hunks.push(Piece { text: std::mem::take(&mut text), answer: None, overlap: 0 });
            }
            text.extend_from_slice(line);
        }
        if !text.is_empty() {
            hunks.push(Piece { text, answer: None, overlap: 0 });
        }
        Self { hunks, current: 0, mode: has_mode, prompt, editable, manual: false, backwards: false }
    }
    pub(super) fn manual(mut self) -> Self {
        self.manual = true;
        if self.hunks.is_empty() {
            self.editable = false;
            self.hunks.push(Piece { text: Vec::new(), answer: None, overlap: 0 });
        }
        self
    }
    pub(super) fn any_selected(&self) -> bool {
        self.hunks.iter().any(|p| p.answer == Some(true))
    }
    pub(crate) fn mode_selected(&self) -> bool {
        self.mode && self.hunks.first().is_some_and(|p| p.answer == Some(true))
    }
    pub(crate) fn assemble(&self) -> Result<Vec<u8>> {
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
        // apply searches around the new-side position. Recompute it after
        // dropping or editing earlier hunks, otherwise repeated context can
        // make an otherwise valid patch land on a different line.
        if self.hunks.len() > 1 && !selected.is_empty() {
            let mut rebased = Vec::with_capacity(selected.len());
            let mut delta = 0isize;
            for line in selected.split_inclusive(|&c| c == b'\n') {
                if let Some(header) = line.strip_prefix(b"@@ -") {
                    let mut words = header.splitn(3, |&c| c == b' ');
                    let old = words.next().ok_or_else(invalid)?;
                    let new = words.next().and_then(|w| w.strip_prefix(b"+")).ok_or_else(invalid)?;
                    let original = old.split(|&c| c == b',').next().ok_or_else(invalid)?;
                    let at =
                        std::str::from_utf8(original).ok().and_then(|s| s.parse::<usize>().ok()).ok_or_else(invalid)?;
                    let at = at
                        .checked_add(usize::from(old.ends_with(b",0")))
                        .and_then(|n| n.checked_add_signed(delta))
                        .and_then(|n| n.checked_sub(usize::from(new.ends_with(b",0"))))
                        .ok_or_else(invalid)?;
                    rebased.extend_from_slice(b"@@ -");
                    rebased.extend_from_slice(old);
                    write!(rebased, " +{at}").map_err(output_error)?;
                    if let Some(comma) = new.iter().position(|&c| c == b',') {
                        rebased.extend_from_slice(new.get(comma..).ok_or_else(invalid)?);
                    }
                    rebased.push(b' ');
                    rebased.extend_from_slice(words.next().ok_or_else(invalid)?);
                } else {
                    match line.first() {
                        Some(b'+') => delta = delta.saturating_add(1),
                        Some(b'-') => delta = delta.saturating_sub(1),
                        _ => (),
                    }
                    rebased.extend_from_slice(line);
                }
            }
            return Ok(rebased);
        }
        Ok(selected)
    }
    pub(crate) fn edited(&mut self, old: &[u8], draft: &[u8]) -> Result<bool> {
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
        if !super::edit_hunk(old, &mut text, draft)? {
            return Ok(false);
        }
        let piece = self.hunks.get_mut(self.current).ok_or_else(invalid)?;
        let saved = std::mem::replace(&mut piece.text, text);
        let answer = piece.answer.replace(true);
        if self
            .assemble()
            .and_then(|patch| crate::apply::selected(old, &patch, false, true))
            .is_ok_and(|image| image.is_some())
        {
            self.advance(false);
            return Ok(true);
        }
        let piece = self.hunks.get_mut(self.current).ok_or_else(invalid)?;
        piece.text = saved;
        piece.answer = answer;
        Ok(false)
    }
    fn advance(&mut self, back: bool) {
        let next = self.current.saturating_add(1);
        let mut order = (next..self.hunks.len()).chain(0..self.current);
        let pending = |i: &usize| self.hunks.get(*i).is_some_and(|p| p.answer.is_none());
        self.current = if back { order.rev().find(pending) } else { order.find(pending) }.unwrap_or(if self.manual {
            self.current
        } else {
            self.hunks.len()
        });
    }
    fn list(&self, out: &mut dyn Write) -> Result<()> {
        for (index, p) in self.hunks.iter().enumerate() {
            let marker = match p.answer {
                Some(true) => '+',
                Some(false) => '-',
                None => ' ',
            };
            let mut lines = p.text.split(|&b| b == b'\n');
            let range = lines.next().unwrap_or_default();
            let range = range.strip_prefix(b"@@ ").and_then(|s| s.strip_suffix(b" @@")).unwrap_or(range);
            let summary = lines.find(|s| matches!(s.first(), Some(b'+' | b'-'))).unwrap_or_default();
            writeln!(
                out,
                "{marker} {}:  {:19}{}",
                index.saturating_add(1),
                String::from_utf8_lossy(range),
                String::from_utf8_lossy(summary)
            )
            .map_err(output_error)?;
        }
        Ok(())
    }
    pub(crate) fn ask(&mut self, out: &mut dyn Write, input: &mut impl BufRead) -> Result<Step> {
        let mut print = true;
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
            if self.manual {
                options.push_str("<,>,");
            }
            if split_ok {
                options.push_str("s,");
            }
            if !mode && self.editable {
                options.push_str("e,");
            }
            let prompt = if mode { "Stage mode change" } else { self.prompt };
            let was = match piece.answer {
                Some(true) => " (was: y)",
                Some(false) => " (was: n)",
                None => "",
            };
            if print {
                out.write_all(&piece.text).map_err(output_error)?;
            }
            write!(out, "({ordinal}/{n}) {prompt}{was} [{options}p,P,?]? ").map_err(output_error)?;
            let Some(line) = read(out, input)? else { return Ok(Step::Quit) };
            print = true;
            let Some((&key, arg)) = line.trim_ascii().split_first() else {
                print = false;
                continue;
            };
            let arg = arg.trim_ascii();
            match key {
                b'g' | b'/' if n > 1 => {
                    let reply;
                    let arg = if arg.is_empty() {
                        if key == b'g' {
                            self.list(out)?;
                            out.write_all(b"go to which hunk? ").map_err(output_error)?;
                        } else {
                            out.write_all(b"search for regex? ").map_err(output_error)?;
                        }
                        let Some(raw) = read(out, input)? else { return Ok(Step::Quit) };
                        reply = raw;
                        reply.trim_ascii()
                    } else {
                        arg
                    };
                    let target = if key == b'g' {
                        std::str::from_utf8(arg)
                            .ok()
                            .and_then(|s| s.parse::<usize>().ok())
                            .and_then(|i| i.checked_sub(1))
                            .filter(|&i| i < n)
                    } else {
                        std::str::from_utf8(arg).ok().and_then(|s| regex::bytes::Regex::new(s).ok()).and_then(|re| {
                            (ordinal..n)
                                .chain(0..ordinal)
                                .find(|&i| self.hunks.get(i).is_some_and(|p| re.is_match(&p.text)))
                        })
                    };
                    if let Some(i) = target {
                        self.current = i;
                    } else {
                        out.write_all(b"No hunk matches.\n").map_err(output_error)?;
                        print = false;
                    }
                }
                _ if !arg.is_empty() => {
                    writeln!(out, "Only one letter is expected, got '{}'", String::from_utf8_lossy(line.trim_ascii()))
                        .map_err(output_error)?;
                    print = false;
                }
                b'y' | b'n' | b'a' | b'd' => {
                    let accept = matches!(key, b'y' | b'a');
                    self.hunks.get_mut(self.current).ok_or_else(invalid)?.answer = Some(accept);
                    if matches!(key, b'a' | b'd') {
                        for p in self.hunks.iter_mut().skip(ordinal) {
                            p.answer.get_or_insert(accept);
                        }
                    }
                    self.advance(false);
                }
                b'>' | b'<' if self.manual => {
                    self.backwards = key == b'<';
                    return Ok(Step::Done);
                }
                b'q' => return Ok(Step::Quit),
                b'e' if !mode && self.editable => return Ok(Step::Edit(piece.text.clone())),
                b'K' if n > 1 => self.current = self.current.checked_sub(1).unwrap_or_else(|| n.saturating_sub(1)),
                b'J' if n > 1 => self.current = if ordinal < n { ordinal } else { 0 },
                b'k' | b'j' if other => self.advance(key == b'k'),
                b's' if split_ok => {
                    let parts = split(piece)?;
                    writeln!(out, "Split into {} hunks.", parts.len()).map_err(output_error)?;
                    self.hunks.splice(self.current..ordinal, parts);
                }
                b's' => {
                    out.write_all(b"Sorry, cannot split this hunk\n").map_err(output_error)?;
                    print = false;
                }
                b'p' | b'P' => (),
                b'?' => {
                    if self.manual && self.hunks.iter().all(|p| p.answer.is_some()) {
                        let yes = self.hunks.iter().filter(|p| p.answer == Some(true)).count();
                        writeln!(out, "HUNKS SUMMARY - Hunks: {n}, USE: {yes}, SKIP: {}", n.saturating_sub(yes))
                            .map_err(output_error)?;
                    }
                    out.write_all(b"y - accept this hunk\nn - skip this hunk\nq - stop selecting\na - accept remaining hunks\nd - skip remaining hunks\ns - split this hunk\ne - edit this hunk\ng - go to a hunk\n/ - search hunks\n").map_err(output_error)?;
                    print = false;
                }
                _ => {
                    writeln!(out, "Unknown command '{}' (use '?' for help)", char::from(key)).map_err(output_error)?;
                    print = false;
                }
            }
        }
        Ok(Step::Done)
    }
}
fn read(out: &mut dyn Write, input: &mut impl BufRead) -> Result<Option<Vec<u8>>> {
    out.flush().map_err(output_error)?;
    let mut line = Vec::new();
    let n = input.take(4097).read_until(b'\n', &mut line).map_err(|e| Error::io("read answer", "stdin", e))?;
    if n > 4096 {
        return Err(Error::invalid("answer too long"));
    }
    Ok((n > 0).then_some(line))
}
