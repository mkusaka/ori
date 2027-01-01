//! A word diff is a second comparison inside each group of changed lines.
//! Keep offsets into the original bytes so gaps come from the new side.
mod builtin;
use crate::{
    Context,
    colour::Palette,
    grep::pattern::{Pattern, Settings, Syntax},
};
use fori_core::{Error, Result};
use fori_diff::text::{Options, Workspace};
use fori_repo::{Attribute, Attributes};
use regex::bytes::{Regex, RegexBuilder};
use std::{cell::RefCell, ops::Range};

#[derive(Clone, Copy, Default, PartialEq)]
enum Mode {
    #[default]
    Off,
    Plain,
    Colour,
    Porcelain,
}
#[derive(Default)]
pub(super) struct Request<'a> {
    mode: Mode,
    // As Git's use_color, this stays when a later option changes the mode.
    colour: bool,
    expression: Option<&'a [u8]>,
}
impl<'a> Request<'a> {
    pub(super) fn option(&mut self, arg: &'a [u8]) -> Result<bool> {
        if arg == b"--color-words" || arg.starts_with(b"--color-words=") {
            self.mode = Mode::Colour;
            self.colour = true;
            self.expression = arg.strip_prefix(b"--color-words=");
        } else if let Some(expr) = arg.strip_prefix(b"--word-diff-regex=") {
            self.expression = Some(expr);
            if self.mode == Mode::Off {
                self.mode = Mode::Plain;
            }
        } else {
            self.mode = match arg {
                // Bare --word-diff keeps an earlier mode.
                b"--word-diff" if self.mode != Mode::Off => self.mode,
                b"--word-diff" | b"--word-diff=plain" => Mode::Plain,
                b"--word-diff=color" => Mode::Colour,
                b"--word-diff=porcelain" => Mode::Porcelain,
                b"--word-diff=none" => Mode::Off,
                _ if let Some(mode) = arg.strip_prefix(b"--word-diff=") => {
                    return Err(Error::invalid(format!("bad --word-diff argument: {}", mode.escape_ascii())));
                }
                _ => return Ok(false),
            };
            self.colour |= self.mode == Mode::Colour;
        }
        Ok(true)
    }
    pub(super) fn compile(
        self,
        ctx: Option<&Context<'_>>,
        config: &fori_repo::Config,
        options: &mut super::Options,
    ) -> Result<()> {
        if self.mode == Mode::Off {
            return Ok(());
        }
        if self.colour {
            options.colour = options.colour.clone().force(true);
        }
        let attrs = if let Some(ctx) = ctx {
            attributes(ctx)?
        } else {
            Attributes::new(config.boolean("core.ignorecase", false)?)
        };
        let mut drivers = Vec::new();
        for (_, key, value) in config.entries() {
            if let Some(name) = key.strip_prefix(b"diff.").and_then(|k| k.strip_suffix(b".wordregex"))
                && let Some(expr) = value
            {
                drivers.push((name.to_vec(), Tokenizer::custom(expr)?));
            }
        }
        let default = self
            .expression
            .or_else(|| config.get("diff.wordregex"))
            .map(Tokenizer::custom)
            .transpose()?
            .unwrap_or(Tokenizer::Space);
        options.words = Some(Box::new(Words {
            mode: self.mode,
            explicit: self.expression.is_some(),
            default,
            attrs: RefCell::new(attrs),
            drivers: RefCell::new(drivers),
        }));
        Ok(())
    }
}

pub(super) fn attributes(ctx: &Context<'_>) -> Result<Attributes> {
    let mut attrs = Attributes::open(&ctx.repo)?;
    if let Some(root) = &ctx.repo.layout.worktree {
        let path = root.join(".gitattributes");
        let flags = rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::CLOEXEC
            | rustix::fs::OFlags::NONBLOCK
            | rustix::fs::OFlags::NOFOLLOW;
        match rustix::fs::open(&path, flags, rustix::fs::Mode::empty()) {
            Ok(fd) => {
                use std::io::Read;
                let mut bytes = Vec::new();
                std::fs::File::from(fd)
                    .take(1 << 24)
                    .read_to_end(&mut bytes)
                    .map_err(|e| Error::io("read", &path, e))?;
                if bytes.len() >= 1 << 24 {
                    return Err(Error::unsupported("large attributes file"));
                }
                attrs.push(b"", &bytes);
            }
            Err(rustix::io::Errno::NOENT) => attrs.push(b"", b""),
            Err(rustix::io::Errno::LOOP) => {
                eprintln!("warning: unable to access '.gitattributes': Too many levels of symbolic links");
                let bytes = match ctx.repo.layout.format {
                    fori_core::Format::Sha1 => indexed_attributes::<fori_core::Sha1>(ctx)?,
                    fori_core::Format::Sha256 => indexed_attributes::<fori_core::Sha256>(ctx)?,
                };
                attrs.push(b"", &bytes);
            }
            Err(e) => return Err(Error::io("open", &path, e.into())),
        }
    }
    Ok(attrs)
}

fn indexed_attributes<H: fori_core::HashKind>(ctx: &Context<'_>) -> Result<Vec<u8>> {
    let base = crate::ls_files::snapshot::<H>(&ctx.repo)?;
    let mut bytes = Vec::new();
    if let Some(entry) = base.index.cursor().get(b".gitattributes", 0)? {
        let store = ctx.objects::<H>()?;
        if store.read(&entry.id, &mut bytes)? != fori_core::ObjectKind::Blob {
            bytes.clear();
        }
    }
    Ok(bytes)
}

pub(super) struct Words {
    mode: Mode,
    explicit: bool,
    default: Tokenizer,
    attrs: RefCell<Attributes>,
    drivers: RefCell<Vec<(Vec<u8>, Tokenizer)>>,
}

enum Tokenizer {
    Space,
    User(Pattern),
    Builtin(Vec<Regex>),
}
impl Tokenizer {
    fn custom(expr: &[u8]) -> Result<Self> {
        Ok(Self::User(Pattern::compile(expr, Settings { syntax: Syntax::Extended, ..Settings::default() })?))
    }
    fn builtin(expr: &str) -> Result<Self> {
        // POSIX chooses the longest branch, not the first one. Separate only
        // top-level alternatives, preserving nested groups and classes.
        let mut depth = 0usize;
        let mut escape = false;
        let mut class = false;
        let mut start = 0;
        let mut patterns = Vec::new();
        for (at, c) in expr.char_indices().chain(std::iter::once((expr.len(), '|'))) {
            if escape {
                escape = false;
                continue;
            }
            if c == '\\' {
                escape = true;
                continue;
            }
            if class {
                class = c != ']';
                continue;
            }
            match c {
                '[' => class = true,
                '(' => depth = depth.saturating_add(1),
                ')' => depth = depth.saturating_sub(1),
                '|' if depth == 0 => {
                    let part = expr.get(start..at).ok_or_else(|| Error::corrupt("word pattern"))?;
                    patterns.push(
                        RegexBuilder::new(&format!(r"\A(?:{part})"))
                            .unicode(false)
                            .build()
                            .map_err(|_| Error::unsupported("word driver pattern"))?,
                    );
                    start = at.saturating_add(1);
                }
                _ => (),
            }
        }
        Ok(Self::Builtin(patterns))
    }
    fn next(&self, bytes: &[u8]) -> Result<Option<Range<usize>>> {
        if let Self::User(pattern) = self {
            return pattern.find(bytes, 0);
        }
        let Some(start) = bytes.iter().position(|b| !b.is_ascii_whitespace()) else { return Ok(None) };
        let tail = bytes.get(start..).unwrap_or_default();
        let width = if let Self::Builtin(patterns) = self {
            let char_len = if tail.first().is_some_and(|b| *b >= 0xc0) {
                1usize.saturating_add(tail.iter().skip(1).take_while(|b| **b & 0xc0 == 0x80).count())
            } else {
                1
            };
            patterns.iter().filter_map(|re| re.find(tail)).map(|m| m.end()).max().unwrap_or(0).max(char_len)
        } else {
            tail.iter().position(u8::is_ascii_whitespace).unwrap_or(tail.len())
        };
        Ok(Some(start..start.saturating_add(width)))
    }
}

#[derive(Default)]
struct Side {
    bytes: Vec<u8>,
    tokens: Vec<u8>,
    spans: Vec<Range<usize>>,
}
impl Side {
    fn split(&mut self, tokenizer: &Tokenizer) -> Result<()> {
        self.spans.clear();
        self.tokens.clear();
        let mut offset = 0usize;
        for line in self.bytes.split_inclusive(|c| *c == b'\n') {
            let mut tail = line.strip_suffix(b"\n").unwrap_or(line);
            let mut cursor = offset;
            while !tail.is_empty() {
                let Some(span) = tokenizer.next(tail)? else { break };
                let advance = if span.is_empty() {
                    span.end.saturating_add(1)
                } else {
                    self.spans.push(cursor.saturating_add(span.start)..cursor.saturating_add(span.end));
                    self.tokens.extend_from_slice(tail.get(span.clone()).unwrap_or_default());
                    self.tokens.push(b'\n');
                    span.end
                };
                tail = tail.get(advance..).unwrap_or_default();
                cursor = cursor.saturating_add(advance);
            }
            offset = offset.saturating_add(line.len());
        }
        Ok(())
    }
    fn region(&self, span: &Range<usize>) -> Range<usize> {
        let end = span.end.checked_sub(1).and_then(|n| self.spans.get(n)).map_or(0, |r| r.end);
        if span.is_empty() { end..end } else { self.spans.get(span.start).map_or(end, |r| r.start)..end }
    }
}
#[derive(Default)]
pub(super) struct Buffer {
    old: Side,
    new: Side,
    workspace: Workspace,
}
struct Output<'a> {
    mode: Mode,
    palette: &'a Palette,
    continuations: Option<&'a mut Vec<usize>>,
    out: &'a mut Vec<u8>,
}
impl Output<'_> {
    // Porcelain splits a source line into records, not new prefixed lines.
    fn record_end(&mut self) {
        self.out.push(b'\n');
        if let Some(offsets) = &mut self.continuations {
            offsets.push(self.out.len());
        }
    }
    fn fragment(&mut self, kind: u8, bytes: &[u8]) {
        let (slot, colour, open, close) = match kind {
            b'-' => ("old", b"\x1b[31m".as_slice(), b"[-".as_slice(), b"-]".as_slice()),
            b'+' => ("new", b"\x1b[32m".as_slice(), b"{+".as_slice(), b"+}".as_slice()),
            _ => ("context", b"".as_slice(), b"".as_slice(), b"".as_slice()),
        };
        let colour = self.palette.slot(slot, colour);
        for line in bytes.split_inclusive(|c| *c == b'\n') {
            let text = line.strip_suffix(b"\n").unwrap_or(line);
            if !text.is_empty() {
                self.out.extend_from_slice(colour);
                if self.mode == Mode::Porcelain {
                    self.out.push(kind);
                }
                if self.mode == Mode::Plain {
                    self.out.extend_from_slice(open);
                }
                self.out.extend_from_slice(text);
                if self.mode == Mode::Plain {
                    self.out.extend_from_slice(close);
                }
                if self.mode == Mode::Porcelain {
                    self.record_end();
                }
                if !colour.is_empty() {
                    self.out.extend_from_slice(self.palette.reset());
                }
            }
            if line.ends_with(b"\n") {
                if self.mode == Mode::Porcelain {
                    self.out.push(b'~');
                }
                self.out.push(b'\n');
            }
        }
    }
    fn context(&mut self, line: &[u8]) {
        if self.mode == Mode::Porcelain {
            self.out.push(b' ');
        }
        let text = line.strip_suffix(b"\n").unwrap_or(line);
        let cr = text.ends_with(b"\r");
        let text = text.strip_suffix(b"\r").unwrap_or(text);
        if !text.is_empty() || self.mode == Mode::Porcelain {
            self.out.extend_from_slice(self.palette.slot("context", b""));
            self.out.extend_from_slice(text);
            self.out.extend_from_slice(self.palette.reset());
        }
        if cr {
            self.out.push(b'\r');
        }
        if self.mode == Mode::Porcelain {
            self.record_end();
            self.out.push(b'~');
        }
        self.out.push(b'\n');
    }
}
impl Buffer {
    fn flush(&mut self, tokenizer: &Tokenizer, output: &mut Output<'_>) -> Result<()> {
        if self.new.bytes.is_empty() {
            output.fragment(b'-', &self.old.bytes);
        } else {
            self.old.split(tokenizer)?;
            self.new.split(tokenizer)?;
            let mut at = 0;
            // xdi_diff drops the common tail first, which can move a choice.
            for edit in self.workspace.diff_without_context(
                &self.old.tokens,
                &self.new.tokens,
                Options { indent_heuristic: false, ..Options::default() },
            ) {
                let old = self.old.region(&edit.old);
                let new = self.new.region(&edit.new);
                output.fragment(b' ', self.new.bytes.get(at..new.start).unwrap_or_default());
                output.fragment(b'-', self.old.bytes.get(old).unwrap_or_default());
                at = new.end;
                output.fragment(b'+', self.new.bytes.get(new).unwrap_or_default());
            }
            output.fragment(b' ', self.new.bytes.get(at..).unwrap_or_default());
        }
        self.old.bytes.clear();
        self.new.bytes.clear();
        Ok(())
    }
}
impl Words {
    pub(super) fn unified<H: fori_core::HashKind>(
        &self,
        text: &mut Workspace,
        file: &super::render::File<'_, H>,
        options: fori_diff::text::Unified<'_>,
        out: &mut Vec<u8>,
    ) -> Result<fori_diff::text::Stat> {
        let mut attrs = self.attrs.borrow_mut();
        if options.driver == "default"
            && let Attribute::Value(name) = attrs.query(file.path, false).get(b"diff")
            && builtin::expression(name).is_some()
            && let Ok(driver) = std::str::from_utf8(name)
        {
            let opts = fori_diff::text::Unified { driver, ..options };
            return text.unified(file.old, file.new, opts, out);
        }
        text.unified(file.old, file.new, options, out)
    }
    pub(super) fn render(
        &self,
        buffer: &mut Buffer,
        palette: &Palette,
        path: &[u8],
        patch: &[u8],
        continuations: Option<&mut Vec<usize>>,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        let mut attrs = self.attrs.borrow_mut();
        let mut drivers = self.drivers.borrow_mut();
        let mut tokenizer = &self.default;
        if !self.explicit
            && let Attribute::Value(name) = attrs.query(path, false).get(b"diff")
        {
            if !drivers.iter().any(|(n, _)| n == name)
                && let Some(expr) = builtin::expression(name)
            {
                drivers.push((name.to_vec(), Tokenizer::builtin(expr)?));
            }
            if let Some((_, driver)) = drivers.iter().rev().find(|(n, _)| n == name) {
                tokenizer = driver;
            }
        }
        let mut output = Output { mode: self.mode, palette, continuations, out };
        let mut body = false;
        for line in patch.split_inclusive(|b| *b == b'\n') {
            if !body || line.starts_with(b"@@ ") {
                buffer.flush(tokenizer, &mut output)?;
                body |= line.starts_with(b"@@ ");
                if palette.enabled() {
                    super::colour::patch(palette, line, output.out);
                } else {
                    output.out.extend_from_slice(line);
                }
            } else if let Some(old) = line.strip_prefix(b"-") {
                buffer.old.bytes.extend_from_slice(old);
            } else if let Some(new) = line.strip_prefix(b"+") {
                buffer.new.bytes.extend_from_slice(new);
            } else if !line.starts_with(b"\\ ") {
                buffer.flush(tokenizer, &mut output)?;
                output.context(line.strip_prefix(b" ").unwrap_or(line));
            }
        }
        buffer.flush(tokenizer, &mut output)
    }
}
