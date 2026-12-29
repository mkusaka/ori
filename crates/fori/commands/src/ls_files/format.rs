use crate::output_error;
use fori_core::{Error, HashKind, Result};
use fori_index::Entry;
use fori_odb::ObjectStore;
use std::io::Write;

pub(crate) enum Field {
    Text(Vec<u8>),
    Mode,
    Name,
    Type,
    Size(bool),
    Stage,
    Eol(usize),
    Path,
}

pub(crate) fn parse(mut raw: &[u8]) -> Result<Vec<Field>> {
    let mut parts = Vec::new();
    let mut text = Vec::new();
    while let Some((&c, rest)) = raw.split_first() {
        raw = rest;
        if c != b'%' {
            text.push(c);
            continue;
        }
        if let Some(tail) = raw.strip_prefix(b"%") {
            text.push(b'%');
            raw = tail;
            continue;
        }
        if let Some((hex, tail)) = raw.strip_prefix(b"x").and_then(|s| s.split_at_checked(2))
            && hex.iter().all(u8::is_ascii_hexdigit)
        {
            let value = std::str::from_utf8(hex)
                .ok()
                .and_then(|v| u8::from_str_radix(v, 16).ok())
                .ok_or_else(|| Error::invalid("invalid format byte"))?;
            text.push(value);
            raw = tail;
            continue;
        }
        let spec = raw.strip_prefix(b"(").ok_or_else(|| Error::invalid("expected format field"))?;
        let end = spec.iter().position(|&b| b == b')').ok_or_else(|| Error::invalid("unterminated format field"))?;
        let (key, tail) = spec.split_at(end);
        raw = tail.strip_prefix(b")").ok_or_else(|| Error::invalid("missing delimiter"))?;
        if !text.is_empty() {
            parts.push(Field::Text(std::mem::take(&mut text)));
        }
        parts.push(match key {
            b"objectmode" => Field::Mode,
            b"objectname" => Field::Name,
            b"objecttype" => Field::Type,
            b"stage" => Field::Stage,
            b"path" => Field::Path,
            b"objectsize" => Field::Size(false),
            b"objectsize:padded" => Field::Size(true),
            b"eolinfo:index" => Field::Eol(0),
            b"eolinfo:worktree" => Field::Eol(1),
            b"eolattr" => Field::Eol(2),
            _ => return Err(Error::invalid(format!("bad ls-files format: %({})", String::from_utf8_lossy(key)))),
        });
    }
    if !text.is_empty() {
        parts.push(Field::Text(text));
    }
    Ok(parts)
}

pub(super) fn render<H: HashKind>(
    fields: &[Field],
    entry: &Entry<'_, H>,
    store: &ObjectStore<H>,
    path: &[u8],
    id: &[u8],
    endings: [&str; 3],
    out: &mut Vec<u8>,
) -> Result<()> {
    let kind = match entry.mode {
        0o160000 => "commit",
        0o040000 => "tree",
        _ => "blob",
    };
    for field in fields {
        match field {
            Field::Text(text) => out.extend_from_slice(text),
            Field::Mode => write!(out, "{:06o}", entry.mode).map_err(output_error)?,
            Field::Name => out.extend_from_slice(id),
            Field::Type => out.extend_from_slice(kind.as_bytes()),
            Field::Size(padded) => {
                let width = if *padded { 7 } else { 0 };
                if kind == "blob" {
                    write!(out, "{:width$}", store.header(&entry.id)?.1).map_err(output_error)?;
                } else {
                    write!(out, "{:>width$}", "-").map_err(output_error)?;
                }
            }
            Field::Stage => out.push(b'0'.saturating_add(entry.stage)),
            Field::Eol(i) => out.extend_from_slice(endings[*i].as_bytes()),
            Field::Path => out.extend_from_slice(path),
        }
    }
    Ok(())
}
