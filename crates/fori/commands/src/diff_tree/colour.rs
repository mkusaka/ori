use crate::colour::Palette;

// Structural lines precede the first hunk. Inside a hunk, a line starting
// with +++ or --- is content, never a filename.
pub(super) fn patch(palette: &Palette, bytes: &[u8], out: &mut Vec<u8>) {
    render(palette, bytes, out, false);
}

pub(crate) fn render(palette: &Palette, bytes: &[u8], out: &mut Vec<u8>, highlight_old: bool) {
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
            emit(new, b"+");
            let content = added.trim_ascii_end();
            if !content.is_empty() {
                emit(new, content);
            }
            if let Some(space) = added.strip_prefix(content).filter(|s| !s.is_empty()) {
                emit(whitespace, space);
            }
        } else if highlight_old && line.starts_with(b"-") {
            let content = line.trim_ascii_end();
            emit(old, content);
            if let Some(space) = line.strip_prefix(content).filter(|s| !s.is_empty()) {
                emit(whitespace, space);
            }
        } else {
            emit(if line.starts_with(b"-") { old } else { context }, line);
        }
        if raw.ends_with(b"\n") {
            out.push(b'\n');
        }
    }
}
