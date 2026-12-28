use fori_core::{Error, Result, child};
use fori_repo::{Attribute, Repository};
use std::{ffi::OsStr, io::Write, os::unix::ffi::OsStrExt, process::Command};
fn command(cmd: &[u8], path: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = cmd;
    while let Some(i) = memchr::memchr(b'%', rest) {
        let (before, after) = rest.split_at(i);
        out.extend_from_slice(before);
        match after {
            [b'%', b'f', tail @ ..] => {
                out.push(b'\'');
                for &b in path {
                    if matches!(b, b'\'' | b'!') {
                        out.extend_from_slice(&[b'\'', b'\\', b, b'\''])
                    } else {
                        out.push(b)
                    }
                }
                out.push(b'\'');
                rest = tail
            }
            [b'%', b'%', tail @ ..] => {
                out.push(b'%');
                rest = tail
            }
            [_, tail @ ..] => {
                out.push(b'%');
                rest = tail
            }
            _ => break,
        }
    }
    out.extend_from_slice(rest);
    out
}
pub(crate) fn clean(
    filters: &mut crate::process::Filters,
    repo: &Repository,
    attribute: Attribute<'_>,
    name: &[u8],
    data: &mut Vec<u8>,
) -> Result<bool> {
    let Attribute::Value(driver) = attribute else { return Ok(false) };
    let driver = std::str::from_utf8(driver).map_err(|_| Error::unsupported("non-UTF8 filter name"))?;
    let cfg = &repo.config;
    let required = cfg.boolean(&format!("filter.{driver}.required"), false)?;
    if let Some(cmd) = cfg.get(&format!("filter.{driver}.process")).filter(|p| !p.is_empty()) {
        let root = repo.layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing worktree"))?;
        return filters.clean(root, repo, cmd, name, data, required);
    }
    let Some(cmd) = cfg.get(&format!("filter.{driver}.clean")).filter(|s| !s.is_empty()) else {
        if required {
            return Err(Error::invalid("missing required clean filter"));
        }
        return Ok(false);
    };
    let mut process = Command::new("/bin/sh");
    repo.child_env(&mut process);
    process
        .arg("-c")
        .arg(OsStr::from_bytes(&command(cmd, name)))
        .current_dir(repo.layout.worktree.as_ref().ok_or_else(|| Error::invalid("missing worktree"))?);
    let output = child::capture(process, data)?;
    std::io::stderr().write_all(&output.stderr).map_err(|e| Error::io("filter stderr", "stderr", e))?;
    if output.status.success() {
        *data = output.stdout
    } else if required {
        return Err(Error::invalid("required clean filter failed"));
    }
    Ok(true)
}
pub(crate) fn preflight(attrs: &fori_repo::Resolved<'_>) -> Result<()> {
    if let Attribute::Value(driver) = attrs.get(b"filter")
        && std::str::from_utf8(driver).is_err()
    {
        return Err(Error::unsupported("non-UTF8 filter name"));
    }
    match attrs.get(b"working-tree-encoding") {
        Attribute::Unspecified => Ok(()),
        Attribute::Value(v)
            if matches!(
                v.to_ascii_uppercase().as_slice(),
                b"UTF8"
                    | b"UTF-8"
                    | b"UTF16"
                    | b"UTF-16"
                    | b"UTF16LE"
                    | b"UTF-16LE"
                    | b"UTF16BE"
                    | b"UTF-16BE"
                    | b"ISO-8859-1"
                    | b"LATIN1"
            ) =>
        {
            Ok(())
        }
        _ => Err(Error::unsupported("working-tree-encoding")),
    }
}
pub(crate) fn encode(attr: Attribute<'_>, data: &mut Vec<u8>) -> Result<()> {
    let encoding = match attr {
        Attribute::Value(v) => v,
        Attribute::Unspecified => return Ok(()),
        _ => return Err(Error::invalid("missing working-tree-encoding value")),
    };
    if data.is_empty() || encoding.eq_ignore_ascii_case(b"utf-8") || encoding.eq_ignore_ascii_case(b"utf8") {
        return Ok(());
    }
    let mut input = data.as_slice();
    let bom = match input {
        [0xff, 0xfe, ..] => Some(true),
        [0xfe, 0xff, ..] => Some(false),
        _ => None,
    };
    let little = match encoding.to_ascii_uppercase().as_slice() {
        b"UTF-16" | b"UTF16" => {
            let little = bom.ok_or_else(|| Error::invalid("UTF-16 missing BOM"))?;
            input = input.get(2..).ok_or_else(|| Error::invalid("short UTF-16"))?;
            little
        }
        b"UTF-16LE" | b"UTF16LE" if bom.is_none() => true,
        b"UTF-16BE" | b"UTF16BE" if bom.is_none() => false,
        b"ISO-8859-1" | b"LATIN1" => {
            *data = input.iter().copied().map(char::from).collect::<String>().into_bytes();
            return Ok(());
        }
        _ => return Err(Error::unsupported("working-tree-encoding")),
    };
    let (pairs, tail) = input.as_chunks::<2>();
    if !tail.is_empty() {
        return Err(Error::invalid("odd UTF-16 length"));
    }
    let words = pairs.iter().map(|p| if little { u16::from_le_bytes(*p) } else { u16::from_be_bytes(*p) });
    *data = char::decode_utf16(words)
        .collect::<std::result::Result<String, _>>()
        .map_err(|_| Error::invalid("invalid UTF-16"))?
        .into_bytes();
    Ok(())
}
