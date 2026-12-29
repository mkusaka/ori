use crate::{apply::space::Style, colour::Palette};
use fori_core::Result;
use std::cell::RefCell;

pub(super) struct Rules {
    style: Style,
    attributes: RefCell<fori_repo::Attributes>,
}
impl Rules {
    pub(super) fn new(ctx: &crate::Context<'_>) -> Result<Self> {
        let style = Style::parse(ctx.repo.config.get("core.whitespace").unwrap_or_default())?;
        Ok(Self { style, attributes: RefCell::new(super::words::attributes(ctx)?) })
    }
    pub(super) fn style(&self, path: &[u8]) -> Result<Style> {
        self.style.resolve(self.attributes.borrow_mut().query(path, false).get(b"whitespace"))
    }
}

fn blanks(data: &[u8]) -> usize {
    data.strip_suffix(b"\n")
        .unwrap_or(data)
        .rsplit(|b| *b == b'\n')
        .take_while(|line| line.trim_ascii().is_empty())
        .count()
}

pub(super) fn file<H: fori_core::HashKind>(
    palette: &Palette,
    bytes: &[u8],
    out: &mut Vec<u8>,
    style: Style,
    file: &super::render::File<'_, H>,
) {
    let threshold = if style.eof() && !file.old.is_empty() {
        // Existing blank lines may be retained as context *after* the additions.
        let trailing = blanks(file.new);
        if trailing <= blanks(file.old) {
            usize::MAX
        } else {
            file.new.split_inclusive(|b| *b == b'\n').count().saturating_sub(trailing)
        }
    } else {
        usize::MAX
    };
    paint(palette, bytes, out, false, style, threshold);
}

// Structural lines precede the first hunk. Inside a hunk, a line starting
// with +++ or --- is content, never a filename.
pub(super) fn patch(palette: &Palette, bytes: &[u8], out: &mut Vec<u8>) {
    render(palette, bytes, out, false);
}

pub(crate) fn render(palette: &Palette, bytes: &[u8], out: &mut Vec<u8>, highlight_old: bool) {
    paint(palette, bytes, out, highlight_old, Style::default(), usize::MAX);
}

fn paint(palette: &Palette, bytes: &[u8], out: &mut Vec<u8>, highlight_old: bool, style: Style, threshold: usize) {
    let mut number = 0usize;
    let meta = palette.slot("meta", b"\x1b[1m");
    let hunk = palette.slot("frag", b"\x1b[36m");
    let function = palette.slot("func", b"");
    let old = palette.slot("old", b"\x1b[31m");
    let new = palette.slot("new", b"\x1b[32m");
    let whitespace = palette.slot("whitespace", b"\x1b[41m");
    let context = palette.slot("context", b"");
    let mut body = false;
    for raw in bytes.split_inclusive(|&c| c == b'\n') {
        let mut emit = |colour: &[u8], text: &[u8]| {
            out.extend_from_slice(colour);
            out.extend_from_slice(text);
            out.extend_from_slice(palette.reset());
        };
        let line = raw.strip_suffix(b"\n").unwrap_or(raw);
        if line.starts_with(b"@@ ") {
            body = true;
            number = line
                .split(|b| *b == b'+')
                .nth(1)
                .and_then(|s| s.split(|b| matches!(b, b',' | b' ')).next())
                .and_then(|n| crate::revision::number(n).ok())
                .unwrap_or(1)
                .saturating_sub(1);
            if let Some(at) = line.windows(4).position(|s| s == b" @@ ") {
                let (header, rest) = line.split_at(at + 3);
                emit(hunk, header);
                emit(context, b" ");
                emit(function, rest.strip_prefix(b" ").unwrap_or(rest));
            } else {
                emit(hunk, line);
            }
        } else if !body {
            if line.starts_with(b"Binary files ") {
                out.extend_from_slice(raw);
                return;
            }
            emit(meta, line);
        } else if let Some(added) = line.strip_prefix(b"+") {
            number = number.saturating_add(1);
            emit(if number > threshold && added.trim_ascii().is_empty() { whitespace } else { new }, b"+");
            let (bad, end, cr) = style.highlights(added);
            let body = if cr { added.strip_suffix(b"\r").unwrap_or(added) } else { added };
            let (content, space) = body.split_at(end);
            let (indent, rest) = content.split_at(bad);
            if !indent.is_empty() {
                emit(whitespace, indent);
            }
            let rest = if !indent.is_empty() && rest.starts_with(b"\t") {
                out.push(b'\t');
                rest.strip_prefix(b"\t").unwrap_or(rest)
            } else {
                rest
            };
            if !rest.is_empty() {
                out.extend_from_slice(new);
                out.extend_from_slice(rest);
                out.extend_from_slice(palette.reset());
            }
            if !space.is_empty() {
                out.extend_from_slice(whitespace);
                out.extend_from_slice(space);
                out.extend_from_slice(palette.reset());
            }
            if cr {
                out.push(b'\r');
            }
        } else if highlight_old && line.starts_with(b"-") {
            let content = line.trim_ascii_end();
            emit(old, content);
            if let Some(space) = line.strip_prefix(content).filter(|s| !s.is_empty()) {
                emit(whitespace, space);
            }
        } else {
            if line.starts_with(b" ") {
                number = number.saturating_add(1);
            }
            let content = line.strip_suffix(b"\r").unwrap_or(line);
            emit(if line.starts_with(b"-") { old } else { context }, content);
            if content.len() != line.len() {
                out.push(b'\r');
            }
        }
        if raw.ends_with(b"\n") {
            out.push(b'\n');
        }
    }
}
