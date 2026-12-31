//! Check selected files with an exact edit script, independently of patch formatting.
use super::{options::Options, render::File};
use crate::output_error;
use fori_core::{HashKind, Result};
use fori_diff::text::{Workspace, is_binary};
use std::io::Write;

fn blank_count(data: &[u8]) -> usize {
    if data.is_empty() {
        return 0;
    }
    data.strip_suffix(b"\n").unwrap_or(data).rsplit(|&c| c == b'\n').take_while(|l| l.trim_ascii().is_empty()).count()
}
fn marker(line: &[u8], length: usize) -> bool {
    let Some((&ch, _)) = line.split_first() else { return false };
    matches!(ch, b'<' | b'>' | b'=' | b'|')
        && line.get(..length).is_some_and(|s| s.iter().all(|&c| c == ch))
        && line.get(length).is_some_and(u8::is_ascii_whitespace)
}

pub(super) fn inspect<H: HashKind>(
    opts: &Options,
    file: &File<'_, H>,
    work: &mut Workspace,
    out: &mut Vec<u8>,
) -> Result<bool> {
    let mode = file.pair.new.mode;
    if mode == 0 {
        return Ok(false);
    }
    // Git loads the postimage before testing for binary data, bypassing the size shortcut and -a.
    let binary = opts.drivers.as_ref().and_then(|drivers| drivers.choose(file.path, mode).binary);
    if binary.unwrap_or_else(|| is_binary(file.new)) {
        return Ok(false);
    }
    let mut style = opts.whitespace.as_ref().map(|r| r.style(file.path)).transpose()?.unwrap_or_default();
    if file.pair.new.mode == 0o120000 {
        style = style.symlink();
    }
    let length = opts.whitespace.as_ref().map_or(7, |r| r.marker_length(file.path));
    let path = opts.display_path(file.path);
    let mut lines = file.new.split_inclusive(|&c| c == b'\n').enumerate().peekable();
    let start = out.len();
    let prefix = if opts.record_prefix { opts.line_prefix.as_slice() } else { &[] };
    let exact = fori_diff::text::Options { indent_heuristic: false, ..Default::default() };
    for edit in work.diff(file.old, file.new, exact) {
        if edit.ignorable || edit.new.is_empty() {
            continue;
        }
        while let Some((n, line)) = lines.next_if(|(n, _)| *n < edit.new.end) {
            if n < edit.new.start {
                continue;
            }
            if marker(line, length) {
                out.extend_from_slice(prefix);
                out.extend_from_slice(path);
                writeln!(out, ":{}: leftover conflict marker", n + 1).map_err(output_error)?;
            }
            let desc = style.describe(line, false);
            if desc.is_empty() {
                continue;
            }
            out.extend_from_slice(prefix);
            out.extend_from_slice(path);
            writeln!(out, ":{}: {desc}.", n + 1).map_err(output_error)?;
            if desc == "no newline at the end of file" {
                continue;
            }
            out.extend_from_slice(prefix);
            if opts.colour.enabled() {
                super::colour::added(&opts.colour, style, line.strip_suffix(b"\n").unwrap_or(line), false, out);
            } else {
                out.push(b'+');
                out.extend_from_slice(line.strip_suffix(b"\n").unwrap_or(line));
            }
            out.push(b'\n');
        }
    }
    if style.eof() {
        let trailing = blank_count(file.new);
        if trailing > blank_count(file.old) {
            let number = file.new.split_inclusive(|&c| c == b'\n').count().saturating_sub(trailing) + 1;
            out.extend_from_slice(path);
            writeln!(out, ":{number}: new blank line at EOF.").map_err(output_error)?;
        }
    }
    Ok(out.len() != start)
}
