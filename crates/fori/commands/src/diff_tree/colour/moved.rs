//! Classify moved runs across all files of a patch. Keep raw line keys
//! separate from colored byte spans: escapes in user data are not markup.
use crate::{apply::space::Style, colour::Palette};
use fori_core::{Error, Result};
use std::{collections::HashMap, ops::Range};

#[derive(Clone, Copy, PartialEq, Default)]
enum Mode {
    #[default]
    Off,
    Plain,
    Blocks,
    Zebra,
    Dim,
}
#[derive(Clone, Copy, PartialEq, Default)]
enum Space {
    #[default]
    Exact,
    End,
    Change,
    All,
    Indent,
}
#[derive(Default, Clone, Copy)]
pub(in crate::diff_tree) struct Settings {
    mode: Mode,
    space: Space,
}
impl Settings {
    pub(in crate::diff_tree) fn configured(cfg: &fori_repo::Config) -> Result<Self> {
        let mut s = Self::default();
        if let Some(value) = cfg.raw("diff.colormoved") {
            s.mode = mode(value.unwrap_or(b"true")).map_err(config_error)?;
        }
        if let Some(value) = cfg.get("diff.colormovedws") {
            s.space = spaces(value).map_err(config_error)?;
        }
        Ok(s)
    }
    pub(in crate::diff_tree) fn option(&mut self, arg: &[u8]) -> Result<bool> {
        match arg {
            b"--no-color-moved" => self.mode = Mode::Off,
            b"--color-moved" => {
                if self.mode == Mode::Off {
                    self.mode = Mode::Zebra
                }
            }
            b"--no-color-moved-ws" => self.space = Space::Exact,
            _ if let Some(v) = arg.strip_prefix(b"--color-moved=") => {
                self.mode = mode(v).map_err(|_| Error::invalid(format!(
                    "color moved setting must be one of 'no', 'default', 'blocks', 'zebra', 'dimmed-zebra', 'plain'\nerror: bad --color-moved argument: {}", v.escape_ascii()
                )))?;
            }
            _ if let Some(v) = arg.strip_prefix(b"--color-moved-ws=") => {
                self.space = spaces(v).map_err(|e| {
                    Error::invalid(format!("{e}\nerror: invalid mode '{}' in --color-moved-ws", v.escape_ascii()))
                })?;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
    pub(in crate::diff_tree) fn active(self) -> bool {
        self.mode != Mode::Off
    }
}
fn config_error(e: Error) -> Error {
    Error::invalid(format!("{e} from command-line config or configuration file"))
}
fn mode(v: &[u8]) -> Result<Mode> {
    match v {
        b"no" | b"false" | b"off" | b"0" => Ok(Mode::Off),
        b"plain" => Ok(Mode::Plain),
        b"blocks" => Ok(Mode::Blocks),
        b"zebra" | b"default" | b"true" | b"yes" | b"on" | b"1" => Ok(Mode::Zebra),
        b"dimmed-zebra" | b"zebra-dim" => Ok(Mode::Dim),
        _ => Err(Error::invalid(format!(
            "color-moved '{}' must be one of no, plain, blocks, zebra, dimmed-zebra",
            String::from_utf8_lossy(v)
        ))),
    }
}
fn spaces(v: &[u8]) -> Result<Space> {
    let mut s = Space::Exact;
    for word in v.split(|&b| b == b',') {
        let next = match word {
            b"no" => {
                s = Space::Exact;
                continue;
            }
            b"ignore-all-space" => Space::All,
            b"ignore-space-change" => Space::Change,
            b"ignore-space-at-eol" => Space::End,
            b"allow-indentation-change" => Space::Indent,
            _ => {
                return Err(Error::invalid(format!(
                    "unknown color-moved-ws mode '{}', possible values are 'ignore-space-change', 'ignore-space-at-eol', 'ignore-all-space', 'allow-indentation-change'",
                    word.escape_ascii()
                )));
            }
        };
        if s != Space::Exact && (s == Space::Indent) != (next == Space::Indent) {
            return Err(Error::invalid(
                "color-moved-ws: allow-indentation-change cannot be combined with other whitespace modes",
            ));
        }
        if s != Space::All && !(s == Space::Change && next == Space::End) {
            s = next;
        }
    }
    Ok(s)
}
struct Line {
    sign: u8,
    raw: Vec<u8>,
    key: Vec<u8>,
    indent: i64,
    range: Range<usize>,
    style: Style,
}
fn key(raw: &[u8], space: Space) -> (Vec<u8>, i64) {
    match space {
        Space::Exact => (raw.to_vec(), 0),
        Space::End => (raw.trim_ascii_end().to_vec(), 0),
        Space::All => (raw.iter().copied().filter(|b| !b.is_ascii_whitespace()).collect(), 0),
        Space::Change => {
            let mut text = Vec::new();
            let mut blank = false;
            for &b in raw.trim_ascii_end() {
                if b.is_ascii_whitespace() {
                    blank = true;
                } else {
                    if blank {
                        text.push(b' ');
                        blank = false;
                    }
                    text.push(b);
                }
            }
            (text, 0)
        }
        Space::Indent => {
            let mut width = 0i64;
            let mut remaining = raw;
            while let [b'\x0b' | b'\x0c' | b'\r', tail @ ..] = remaining {
                remaining = tail;
            }
            while let [byte, tail @ ..] = remaining {
                match byte {
                    b' ' => width += 1,
                    b'\t' => width += 8 - width % 8,
                    _ => break,
                }
                remaining = tail;
            }
            (remaining.to_vec(), width)
        }
    }
}
#[derive(Default)]
pub(in crate::diff_tree) struct Buffer {
    lines: Vec<Line>,
}
impl Buffer {
    pub(in crate::diff_tree) fn record(
        &mut self,
        settings: Settings,
        raw: &[u8],
        painted: &[u8],
        mut offset: usize,
        style: Style,
    ) {
        let mut body = false;
        for (source, colored) in raw.split_inclusive(|&b| b == b'\n').zip(painted.split_inclusive(|&b| b == b'\n')) {
            let end = offset + colored.len();
            if source.starts_with(b"diff --git ") {
                body = false;
            }
            if source.starts_with(b"@@ ") {
                body = true;
            }
            if body && let [sign @ (b'+' | b'-'), rest @ ..] = source {
                let text = rest.strip_suffix(b"\n").unwrap_or(rest);
                let (key, indent) = key(text, settings.space);
                self.lines.push(Line { sign: *sign, raw: text.to_vec(), key, indent, range: offset..end, style });
            }
            offset = end;
        }
    }
    fn classify(&self, mode: Mode) -> Vec<u8> {
        let mut positions: HashMap<(u8, &[u8]), Vec<usize>> = HashMap::new();
        for (i, l) in self.lines.iter().enumerate() {
            positions.entry((l.sign, &l.key)).or_default().push(i);
        }
        let mut marks = vec![0; self.lines.len()];
        let mut start = 0;
        let mut last = None;
        let mut stripe = 1;
        while let Some(line) = self.lines.get(start) {
            let opposite = if line.sign == b'+' { b'-' } else { b'+' };
            let Some(matches) = positions.get(&(opposite, line.key.as_slice())) else {
                start += 1;
                continue;
            };
            if mode == Mode::Plain {
                if let Some(mark) = marks.get_mut(start) {
                    *mark = 1;
                }
                start += 1;
                continue;
            }
            let mut best = 1;
            for &other in matches {
                let mut delta = None;
                let mut length = 0;
                let mut ends = None;
                for (a, b) in self.lines.iter().skip(start).zip(self.lines.iter().skip(other)) {
                    if a.sign != line.sign
                        || b.sign != opposite
                        || a.key != b.key
                        || ends.is_some_and(|e| e != (a.range.start, b.range.start))
                    {
                        break;
                    }
                    if !a.key.is_empty() && *delta.get_or_insert(a.indent - b.indent) != a.indent - b.indent {
                        break;
                    }
                    ends = Some((a.range.end, b.range.end));
                    length += 1;
                }
                best = best.max(length);
                if start + best >= self.lines.len() {
                    break;
                }
            }
            let end = start + best;
            let Some(block) = self.lines.get(start..end) else { break };
            if block.iter().flat_map(|l| l.raw.iter()).filter(|b| b.is_ascii_alphanumeric()).take(20).count() < 20 {
                start += 1;
                continue;
            }
            stripe = if mode != Mode::Blocks && last == Some((line.range.start, line.sign)) { 3 - stripe } else { 1 };
            if let Some(slice) = marks.get_mut(start..end) {
                slice.fill(stripe);
            }
            last = block.last().map(|l| (l.range.end, l.sign));
            start = end;
        }
        if mode == Mode::Dim {
            let colors = marks.clone();
            for (i, (mark, line)) in marks.iter_mut().zip(&self.lines).enumerate() {
                if *mark == 0 {
                    continue;
                }
                let boundary = |n| {
                    self.lines.get(n).is_some_and(|other: &Line| {
                        (other.range.end == line.range.start || other.range.start == line.range.end)
                            && colors.get(n).is_some_and(|&c| c != 0 && c != *mark)
                    })
                };
                if !boundary(i.saturating_sub(1)) && !boundary(i + 1) {
                    *mark += 2;
                }
            }
        }
        marks
    }
    pub(in crate::diff_tree) fn finish(
        &mut self,
        settings: Settings,
        palette: &Palette,
        mask: u8,
        patch: &mut Vec<u8>,
    ) {
        if self.lines.is_empty() {
            return;
        }
        let marks = self.classify(settings.mode);
        let mut out = Vec::with_capacity(patch.len());
        let mut offset = 0;
        for (line, mark) in self.lines.drain(..).zip(marks) {
            if mark == 0 {
                continue;
            }
            let new = line.sign == b'+';
            let (name, default) = match (new, mark) {
                (true, 1) => ("newmoved", b"\x1b[1;36m".as_slice()),
                (false, 1) => ("oldmoved", b"\x1b[1;35m".as_slice()),
                (true, 2) => ("newmovedalternative", b"\x1b[1;33m".as_slice()),
                (false, 2) => ("oldmovedalternative", b"\x1b[1;34m".as_slice()),
                (true, 3) => ("newmoveddimmed", b"\x1b[2m".as_slice()),
                (false, 3) => ("oldmoveddimmed", b"\x1b[2m".as_slice()),
                (true, _) => ("newmovedalternativedimmed", b"\x1b[2;3m".as_slice()),
                (false, _) => ("oldmovedalternativedimmed", b"\x1b[2;3m".as_slice()),
            };
            let color = palette.slot(name, default);
            out.extend_from_slice(patch.get(offset..line.range.start).unwrap_or_default());
            if mask & if new { 1 } else { 2 } != 0 {
                super::highlighted(palette, line.style, &[line.sign], &line.raw, color, &mut out);
            } else {
                out.extend_from_slice(color);
                out.push(line.sign);
                out.extend_from_slice(&line.raw);
                out.extend_from_slice(palette.reset());
            }
            out.push(b'\n');
            offset = line.range.end;
        }
        out.extend_from_slice(patch.get(offset..).unwrap_or_default());
        *patch = out;
    }
}
