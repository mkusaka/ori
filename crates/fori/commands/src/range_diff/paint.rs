use crate::{colour::Palette, output_error};
use fori_core::Result;
use fori_diff::text::Stat;
use std::io::Write;

pub(super) fn line(out: &mut Vec<u8>, p: &Palette, dual: bool, line: &[u8]) {
    let Some((&sign, body)) = line.split_first() else {
        return;
    };
    let body = body.strip_suffix(b"\n").unwrap_or(body);
    let old = p.slot("old", b"\x1b[31m");
    let new = p.slot("new", b"\x1b[32m");
    let context = p.slot("context", b"");
    let reset = p.reset();
    let base = match sign {
        b'+' => new,
        b'-' => old,
        _ => context,
    };
    let inner = if !dual {
        base
    } else {
        match (sign, body.first()) {
            (_, Some(b'@')) => p.slot("frag", b"\x1b[36m"),
            (b'+', Some(b'+')) => p.slot("newbold", b"\x1b[1;32m"),
            (b'+', Some(b'-')) => p.slot("oldbold", b"\x1b[1;31m"),
            (b'+', _) => p.slot("contextbold", b"\x1b[1m"),
            (b'-', Some(b'+')) => p.slot("newdimmed", b"\x1b[2;32m"),
            (b'-', Some(b'-')) => p.slot("olddimmed", b"\x1b[2;31m"),
            (b'-', _) => p.slot("contextdimmed", b"\x1b[2m"),
            (_, Some(b'+')) => new,
            (_, Some(b'-')) => old,
            _ => context,
        }
    };
    if sign == b'+' || dual && sign == b'-' {
        if dual && p.enabled() {
            out.extend_from_slice(b"\x1b[7m");
        }
        out.extend_from_slice(base);
        out.push(sign);
        out.extend_from_slice(reset);
        if !body.is_empty() {
            out.extend_from_slice(inner);
            out.extend_from_slice(body);
            out.extend_from_slice(reset);
        }
    } else {
        out.extend_from_slice(inner);
        out.push(sign);
        out.extend_from_slice(body);
        out.extend_from_slice(reset);
    }
    out.push(b'\n');
}

pub(super) fn stat(out: &mut Vec<u8>, stat: Stat, p: &Palette, short: bool) -> Result<()> {
    let Stat::Text { added, deleted } = stat else { return Ok(()) };
    if !short {
        write!(out, "     a => b | {} ", added + deleted).map_err(output_error)?;
        for (count, sign, code) in
            [(added, b'+', p.slot("new", b"\x1b[32m")), (deleted, b'-', p.slot("old", b"\x1b[31m"))]
        {
            if count > 0 {
                out.extend_from_slice(code);
                out.extend(std::iter::repeat_n(sign, count.min(65)));
                out.extend_from_slice(p.reset());
            }
        }
        out.push(b'\n');
    }
    out.extend_from_slice(b"     1 file changed");
    for (count, word, sign) in [(added, "insertion", '+'), (deleted, "deletion", '-')] {
        if count > 0 {
            write!(out, ", {count} {word}{}({sign})", if count == 1 { "" } else { "s" }).map_err(output_error)?;
        }
    }
    out.push(b'\n');
    Ok(())
}
