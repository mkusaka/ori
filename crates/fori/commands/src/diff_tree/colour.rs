pub(super) mod moved;
use crate::{apply::space::Style, colour::Palette};
use fori_core::Result;
use std::cell::RefCell;

pub(super) fn highlight(value: &[u8]) -> Result<u8> {
    if value.is_empty() {
        return Ok(0);
    }
    let mut mask = 0;
    for token in value.split(|&b| b == b',') {
        match token {
            b"default" => mask = 1,
            b"all" => mask = 7,
            b"none" => mask = 0,
            b"new" => mask |= 1,
            b"old" => mask |= 2,
            b"context" => mask |= 4,
            _ => return Err(fori_core::Error::invalid("invalid whitespace error highlight")),
        }
    }
    Ok(mask)
}

pub(super) struct Rules {
    style: Style,
    attributes: RefCell<fori_repo::Attributes>,
}
impl Rules {
    pub(super) fn configured(ctx: Option<&crate::Context<'_>>, config: &fori_repo::Config) -> Result<Self> {
        let style = Style::parse(config.get("core.whitespace").unwrap_or_default())?;
        let Some(ctx) = ctx else {
            return Ok(Self { style, attributes: RefCell::new(fori_repo::Attributes::new(false)) });
        };
        let mut attrs = super::words::attributes(ctx)?;
        if ctx.repo.layout.worktree.is_none() && ctx.repo.layout.index_file.is_file() {
            match ctx.repo.layout.format {
                fori_core::Format::Sha1 => indexed::<fori_core::Sha1>(ctx, &mut attrs)?,
                fori_core::Format::Sha256 => indexed::<fori_core::Sha256>(ctx, &mut attrs)?,
            }
        }
        Ok(Self { style, attributes: RefCell::new(attrs) })
    }
    pub(super) fn marker_length(&self, path: &[u8]) -> usize {
        if let fori_repo::Attribute::Value(n) =
            self.attributes.borrow_mut().query(path, false).get(b"conflict-marker-size")
            && let Ok(n) = crate::revision::number(n)
            && n > 0
        {
            n
        } else {
            7
        }
    }
    pub(super) fn style(&self, path: &[u8]) -> Result<Style> {
        self.style.resolve(self.attributes.borrow_mut().query(path, false).get(b"whitespace"))
    }
}

fn indexed<H: fori_core::HashKind>(ctx: &crate::Context<'_>, attrs: &mut fori_repo::Attributes) -> Result<()> {
    let image = crate::ls_files::snapshot::<H>(&ctx.repo)?;
    if let Some(entry) = image.index.cursor().get(b".gitattributes", 0)?
        && entry.mode & 0o170000 == 0o100000
    {
        let mut data = Vec::new();
        if ctx.objects::<H>()?.read(&entry.id, &mut data)? == fori_core::ObjectKind::Blob {
            attrs.push(b"", &data);
        }
    }
    Ok(())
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
    mask: u8,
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
    let style = if file.pair.new.mode == 0o120000 { style.symlink() } else { style };
    paint(palette, bytes, out, mask, style, threshold);
}

pub(super) fn added(palette: &Palette, style: Style, text: &[u8], blank: bool, out: &mut Vec<u8>) {
    highlighted(
        palette,
        style,
        b"+",
        text,
        if blank { palette.slot("whitespace", b"\x1b[41m") } else { palette.slot("new", b"\x1b[32m") },
        out,
    );
}
fn highlighted(palette: &Palette, style: Style, sign: &[u8], text: &[u8], color: &[u8], out: &mut Vec<u8>) {
    let ws = palette.slot("whitespace", b"\x1b[41m");
    let emit = |out: &mut Vec<u8>, c: &[u8], s: &[u8]| {
        if !s.is_empty() {
            out.extend_from_slice(c);
            out.extend_from_slice(s);
            out.extend_from_slice(palette.reset());
        }
    };
    emit(out, color, sign);
    let (bad, end, cr) = style.highlights(text);
    let body = if cr { text.strip_suffix(b"\r").unwrap_or(text) } else { text };
    let (content, space) = body.split_at(end);
    let tabs = content.iter().take_while(|&&c| c == b'\t').count();
    let (plain, content) = content.split_at(if bad != 0 && bad <= tabs { 0 } else { tabs });
    out.extend_from_slice(plain);
    let (indent, mut rest) = content.split_at(bad.saturating_sub(plain.len()));
    emit(out, ws, indent);
    if !indent.is_empty()
        && let Some(after) = rest.strip_prefix(b"\t")
    {
        out.push(b'\t');
        rest = after;
    }
    emit(out, color, rest);
    emit(out, ws, space);
    if cr {
        out.push(b'\r');
    }
}

#[test]
fn interactive_label_tabs() {
    let palette = Palette::default().force(true);
    let mut out = Vec::new();
    render(&palette, b"--- \"a/a space\\ttab\"\t\n+++ b/a space\t\n", &mut out, true, Style::default());
    assert_eq!(out, b"\x1b[1m--- \"a/a space\\ttab\"\x1b[m\t\n\x1b[1m+++ b/a space\x1b[m\t\n");
}

// Structural lines precede the first hunk. Inside a hunk, a line starting
// with +++ or --- is content, never a filename.
pub(super) fn patch(palette: &Palette, bytes: &[u8], out: &mut Vec<u8>) {
    render(palette, bytes, out, false, Style::default());
}

pub(crate) fn render(palette: &Palette, bytes: &[u8], out: &mut Vec<u8>, highlight_old: bool, style: Style) {
    paint(palette, bytes, out, if highlight_old { 3 } else { 1 }, style, usize::MAX);
}

fn paint(palette: &Palette, bytes: &[u8], out: &mut Vec<u8>, mask: u8, style: Style, threshold: usize) {
    let mut number = 0usize;
    let mut prior = 0;
    let meta = palette.slot("meta", b"\x1b[1m");
    let hunk = palette.slot("frag", b"\x1b[36m");
    let function = palette.slot("func", b"");
    let old = palette.slot("old", b"\x1b[31m");

    let whitespace = palette.slot("whitespace", b"\x1b[41m");
    let context = palette.slot("context", b"");
    let mut body = false;
    let mut binary = false;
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
        } else if line.starts_with(b"diff --git ") {
            body = false;
            binary = false;
            emit(meta, line);
        } else if !body {
            binary |= line == b"GIT binary patch";
            if binary || line.starts_with(b"Binary files ") {
                out.extend_from_slice(raw);
                continue;
            }
            if (line.starts_with(b"--- ") || line.starts_with(b"+++ "))
                && let Some(label) = line.strip_suffix(b"\t")
            {
                emit(meta, label);
                out.push(b'\t');
            } else {
                emit(meta, line);
            }
        } else if let Some(text) = line.strip_prefix(b"+") {
            number = number.saturating_add(1);
            prior = 1;
            if mask & 1 != 0 {
                added(palette, style, text, number > threshold && text.trim_ascii().is_empty(), out);
            } else {
                emit(palette.slot("new", b"\x1b[32m"), line);
            }
        } else if line.starts_with(b"\\ ") {
            emit(if style.incomplete() && mask & prior != 0 { whitespace } else { context }, line);
        } else if mask & 8 != 0 && line.starts_with(b"-") {
            let content = line.trim_ascii_end();
            emit(old, content);
            if let Some(space) = line.strip_prefix(content).filter(|s| !s.is_empty()) {
                emit(whitespace, space);
            }
        } else {
            if line.starts_with(b" ") {
                number = number.saturating_add(1);
            }
            prior = if line.starts_with(b"-") { 2 } else { 4 };
            let color = if prior == 2 { old } else { context };
            if mask & prior != 0 && !line.is_empty() {
                let (sign, text) = line.split_at(1);
                highlighted(palette, style, sign, text, color, out);
            } else {
                let content = line.strip_suffix(b"\r").unwrap_or(line);
                emit(color, content);
                if content.len() != line.len() {
                    out.push(b'\r');
                }
            }
        }
        if raw.ends_with(b"\n") {
            out.push(b'\n');
        }
    }
}
