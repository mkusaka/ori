use crate::{ExitStatus, Standalone, output_error};
use fori_core::{Error, Result};
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::io::{self, BufRead, Read, Write};
use std::os::unix::ffi::OsStrExt;

// Input starts immediately after a dollar. No shell expansion or locale rules.
fn variable(input: &[u8]) -> Option<(&[u8], &[u8])> {
    let braced = input.strip_prefix(b"{");
    let body = braced.unwrap_or(input);
    if !matches!(body.first(), Some(b'a'..=b'z' | b'A'..=b'Z' | b'_')) {
        return None;
    }
    let len = body.iter().take_while(|&&c| c.is_ascii_alphanumeric() || c == b'_').count();
    let (name, tail) = body.split_at(len);
    Some((name, if braced.is_some() { tail.strip_prefix(b"}")? } else { tail }))
}

fn names(format: &[u8]) -> impl Iterator<Item = &[u8]> {
    format.split(|&c| c == b'$').skip(1).filter_map(|part| variable(part).map(|(name, _)| name))
}

fn substitute(mut input: impl BufRead, out: &mut dyn Write, format: &[u8]) -> Result<()> {
    let allowed: HashSet<_> = names(format).collect();
    // A longer token cannot be in the allowlist. Bound memory even without delimiters.
    let longest = allowed.iter().map(|name| name.len()).max().unwrap_or_default();
    let limit = u64::try_from(longest).unwrap_or_default().saturating_add(3).max(8192);
    let mut pending = false;
    let mut buf = Vec::new();
    loop {
        buf.clear();
        input.by_ref().take(limit).read_until(b'$', &mut buf).map_err(|e| Error::io("read", "stdin", e))?;
        let mut part = buf.strip_suffix(b"$").unwrap_or(&buf);
        if pending {
            if let Some((name, tail)) = variable(part).filter(|(name, _)| allowed.contains(name)) {
                if let Some(value) = std::env::var_os(OsStr::from_bytes(name)) {
                    out.write_all(value.as_bytes()).map_err(output_error)?;
                }
                part = tail;
            } else {
                out.write_all(b"$").map_err(output_error)?;
            }
        }
        out.write_all(part).map_err(output_error)?;
        if buf.is_empty() {
            return Ok(());
        }
        pending = buf.ends_with(b"$");
    }
}

pub(crate) fn run(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    match args {
        [] => eprintln!("error: we won't substitute all variables on stdin for you"),
        [format] => substitute(io::stdin().lock(), ctx.out, format.as_bytes())?,
        [flag, format] => {
            if flag != "--variables" {
                eprintln!("error: first argument must be --variables when two are given");
            }
            for name in names(format.as_bytes()) {
                ctx.out.write_all(name).map_err(output_error)?;
                ctx.out.write_all(b"\n").map_err(output_error)?;
            }
        }
        _ => eprintln!("error: too many arguments"),
    }
    Ok(ExitStatus::Success)
}

#[test]
fn literal_unlisted_and_malformed_references() -> Result<()> {
    let mut out = Vec::new();
    substitute(b"$PATH:${PATH}:$A:${A:-x}:$1:$$".as_slice(), &mut out, b"${PATH}")?;
    let path = std::env::var_os("PATH").unwrap_or_default();
    assert_eq!(out, [path.as_bytes(), b":", path.as_bytes(), b":$A:${A:-x}:$1:$$"].concat());
    Ok(())
}
