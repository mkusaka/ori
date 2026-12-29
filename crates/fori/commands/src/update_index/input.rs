//! Parse the complete stream before reserving the index. Store decoded names
//! together so sorting duplicate paths never copies a pathname.
use crate::working::{Action, Updates};
use fori_core::{Error, HashKind, Id, RepoPath, Result};
use std::{
    io::{self, Read},
    ops::Range,
};

pub(super) fn input() -> Result<Vec<u8>> {
    const MAX: u64 = 128 * 1024 * 1024;
    let mut bytes = Vec::new();
    io::stdin().lock().take(MAX + 1).read_to_end(&mut bytes).map_err(|e| Error::io("read", "stdin", e))?;
    if bytes.len() as u64 > MAX {
        return Err(Error::invalid("index input too large"));
    }
    Ok(bytes)
}

pub(super) fn records(bytes: &[u8], nul: bool) -> impl Iterator<Item = &[u8]> {
    let sep = if nul { 0 } else { b'\n' };
    let mut entries = bytes.split(move |&c| c == sep).peekable();
    std::iter::from_fn(move || {
        let line = entries.next()?;
        if line.is_empty() && entries.peek().is_none() {
            return None;
        }
        Some(if nul { line } else { line.strip_suffix(b"\r").unwrap_or(line) })
    })
}

fn invalid() -> Error {
    Error::invalid("malformed index info")
}

pub(crate) fn decode(path: &[u8], nul: bool, out: &mut Vec<u8>) -> Result<()> {
    if nul || !path.starts_with(b"\"") {
        out.extend_from_slice(path);
        return Ok(());
    }
    let mut bytes = path.strip_prefix(b"\"").and_then(|s| s.strip_suffix(b"\"")).ok_or_else(invalid)?.iter().copied();
    while let Some(c) = bytes.next() {
        if c == b'"' {
            return Err(invalid());
        }
        if c != b'\\' {
            out.push(c);
            continue;
        }
        out.push(match bytes.next().ok_or_else(invalid)? {
            b'a' => 7,
            b'b' => 8,
            b't' => 9,
            b'n' => 10,
            b'v' => 11,
            b'f' => 12,
            b'r' => 13,
            c @ (b'"' | b'\\') => c,
            c @ b'0'..=b'3' => {
                let digit =
                    |c: Option<u8>| c.filter(|d| matches!(d, b'0'..=b'7')).map(|d| d - b'0').ok_or_else(invalid);
                ((c - b'0') << 6) | (digit(bytes.next())? << 3) | digit(bytes.next())?
            }
            _ => return Err(invalid()),
        });
    }
    Ok(())
}

pub(super) fn mode(text: &[u8]) -> Result<u32> {
    let raw = u32::from_str_radix(std::str::from_utf8(text).map_err(|_| invalid())?, 8).map_err(|_| invalid())?;
    Ok(match raw {
        0 => 0,
        _ if raw & 0o170000 == 0o120000 => 0o120000,
        _ if matches!(raw & 0o170000, 0o160000 | 0o040000) => 0o160000,
        _ if raw & 0o100 != 0 => 0o100755,
        _ => 0o100644,
    })
}

struct Record<H: HashKind> {
    name: Range<usize>,
    stage: u8,
    mode: u32,
    id: Id<H>,
}

pub(super) fn valid_link(path: RepoPath<'_>, config: &fori_repo::Config) -> Result<bool> {
    let hfs = config.boolean("core.protecthfs", cfg!(target_os = "macos"))?;
    let ntfs = config.boolean("core.protectntfs", true)?;
    Ok(path.check_symlink(hfs, ntfs).is_ok())
}

pub(super) fn info<H: HashKind>(
    bytes: &[u8],
    nul: bool,
    updates: &mut Updates<H>,
    config: &fori_repo::Config,
) -> Result<()> {
    let mut names = Vec::new();
    let mut rows = Vec::new();
    for line in records(bytes, nul) {
        let mut pair = line.splitn(2, |&b| b == b'\t');
        let header = pair.next().ok_or_else(invalid)?;
        let path = pair.next().ok_or_else(invalid)?;
        let mut fields = header.split(|&b| b == b' ');
        let mode = mode(fields.next().ok_or_else(invalid)?)?;
        let last = fields.next_back().ok_or_else(invalid)?;
        let (stage, hex) = match last {
            [s @ b'0'..=b'3'] => (*s - b'0', fields.next_back().ok_or_else(invalid)?),
            _ => (0, last),
        };
        let id = Id::<H>::from_hex(hex).ok_or_else(invalid)?;
        let start = names.len();
        decode(path, nul, &mut names)?;
        let name = start..names.len();
        let decoded = names.get(name.clone()).ok_or_else(invalid)?;
        let valid = match RepoPath::new(decoded) {
            Ok(path) if mode == 0o120000 => valid_link(path, config)?,
            other => other.is_ok(),
        };
        if !valid {
            eprintln!("Ignoring path {}", String::from_utf8_lossy(decoded));
            continue;
        }
        rows.push(Record { name, stage, mode, id });
    }
    let name = |r: &Record<H>| names.get(r.name.clone()).unwrap_or_default();
    rows.sort_by_key(name);
    for group in rows.chunk_by(|a, b| name(a) == name(b)) {
        let path = name(group.first().ok_or_else(invalid)?);
        let mut stages = [None; 4];
        for row in group {
            if row.mode == 0 || row.stage == 0 {
                stages.fill(None);
            } else if let Some(zero) = stages.first_mut() {
                *zero = None;
            }
            if row.mode != 0 {
                *stages.get_mut(usize::from(row.stage)).ok_or_else(invalid)? = Some(row);
            }
        }
        if stages.iter().all(Option::is_none) {
            updates.push(path, Action::Remove);
        }
        for row in stages.into_iter().flatten() {
            updates.push(path, Action::Stage(row.stage, row.id, row.mode, Default::default(), Default::default()));
        }
    }
    Ok(())
}
