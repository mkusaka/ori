use super::Entry;
use crate::output_error;
use fori_core::{Error, HashKind, Id, Result};
use std::io::Write;

const MAX: u64 = 0o77777777777;
fn invalid() -> Error {
    Error::invalid("invalid tar header")
}
fn pax(out: &mut Vec<u8>, key: &str, value: &[u8]) -> Result<()> {
    let body = key.len().checked_add(value.len()).and_then(|v| v.checked_add(3)).ok_or_else(invalid)?;
    let mut n = body;
    loop {
        let next = body.checked_add(n.to_string().len()).ok_or_else(invalid)?;
        if n == next {
            break;
        }
        n = next;
    }
    write!(out, "{n} {key}=").map_err(output_error)?;
    out.extend_from_slice(value);
    out.push(b'\n');
    Ok(())
}
struct Header([u8; 512]);
impl Header {
    fn new(kind: u8, time: u64, mode: u32, size: u64) -> Result<Self> {
        let mut h = Self([0; 512]);
        h.0[156] = kind;
        h.put(100, format!("{:07o}", mode & 0o7777).as_bytes())?;
        h.put(124, format!("{size:011o}").as_bytes())?;
        h.put(136, format!("{time:011o}").as_bytes())?;
        for start in [108, 116, 329, 337] {
            h.put(start, b"0000000")?;
        }
        h.put(257, b"ustar\x0000root")?;
        h.put(297, b"root")?;
        Ok(h)
    }
    fn put(&mut self, start: usize, data: &[u8]) -> Result<()> {
        let end = start.checked_add(data.len()).ok_or_else(invalid)?;
        self.0.get_mut(start..end).ok_or_else(invalid)?.copy_from_slice(data);
        Ok(())
    }
    fn send(mut self, out: &mut Vec<u8>, body: &[u8]) -> Result<()> {
        self.put(148, b"        ")?;
        let sum: u32 = self.0.iter().map(|&b| u32::from(b)).sum();
        self.put(148, format!("{sum:07o}\0").as_bytes())?;
        out.extend_from_slice(&self.0);
        out.extend_from_slice(body);
        out.extend(std::iter::repeat_n(0, (512 - body.len() % 512) % 512));
        Ok(())
    }
}
pub(super) fn encode<H: HashKind>(
    entries: &[Entry<H>],
    commit: Option<Id<H>>,
    time: u64,
    mask: u32,
) -> Result<Vec<u8>> {
    encode_with(entries, commit, time, mask, usize::MAX, |_, _| Err(invalid()))
}

/// Send each deferred blob after the records preceding it. Return the
/// buffered suffix, including the end markers for the entire archive.
pub(super) fn encode_with<H: HashKind>(
    entries: &[Entry<H>],
    commit: Option<Id<H>>,
    time: u64,
    mask: u32,
    limit: usize,
    mut stream: impl FnMut(&[u8], Option<(&Id<H>, u64)>) -> Result<()>,
) -> Result<Vec<u8>> {
    let mut sent = 0;
    let mut out = Vec::new();
    let mut extended = Vec::new();
    if let Some(id) = commit {
        pax(&mut extended, "comment", id.hex().as_bytes())?;
    }
    if time > MAX {
        pax(&mut extended, "mtime", time.to_string().as_bytes())?;
    }
    let time = time.min(MAX);
    if !extended.is_empty() {
        let mut h = Header::new(b'g', time, 0o666, extended.len() as u64)?;
        h.put(0, b"pax_global_header")?;
        h.send(&mut out, &extended)?;
    }
    for entry in entries {
        extended.clear();
        let data = entry.data.as_slice();
        let path = entry.name.as_slice();
        let (kind, mode, body) = match entry.mode {
            0o040000 | 0o160000 => (b'5', 0o777 & !mask, &[][..]),
            0o120000 => (b'2', 0o777, &[][..]),
            0o100755 => (b'0', 0o777 & !mask, data),
            0o100644 => (b'0', 0o666 & !mask, data),
            _ => return Err(invalid()),
        };
        let size = entry.stream_size.unwrap_or(body.len() as u64);
        let mut h = Header::new(kind, time, mode, if size > MAX { 0 } else { size })?;
        if path.len() <= 100 {
            h.put(0, path)?;
        } else {
            let part = path.strip_suffix(b"/").unwrap_or(path);
            let split = part.iter().take(155).rposition(|&c| c == b'/').filter(|&i| i > 0);
            if let Some(n) = split
                && let Some((prefix, rest)) = path.split_at_checked(n)
                && rest.len() <= 101
            {
                h.put(345, prefix)?;
                h.put(0, rest.strip_prefix(b"/").ok_or_else(invalid)?)?;
            } else {
                h.put(0, format!("{}.data", entry.id).as_bytes())?;
                pax(&mut extended, "path", path)?;
            }
        }
        if kind == b'2' {
            if data.len() > 100 {
                h.put(157, format!("see {}.paxheader", entry.id).as_bytes())?;
                pax(&mut extended, "linkpath", data)?;
            } else {
                h.put(157, data)?;
            }
        }
        if size > MAX {
            pax(&mut extended, "size", size.to_string().as_bytes())?;
        }
        if !extended.is_empty() {
            let mut extra = Header::new(b'x', time, 0o666, extended.len() as u64)?;
            extra.put(0, format!("{}.paxheader", entry.id).as_bytes())?;
            extra.send(&mut out, &extended)?;
        }
        h.send(&mut out, body)?;
        if entry.stream_size.is_some() {
            if kind != b'0' || !body.is_empty() {
                return Err(invalid());
            }
            stream(&out, Some((&entry.id, size)))?;
            sent = (sent + out.len() % 10240 + (size % 10240) as usize) % 10240;
            out.clear();
            out.resize((512 - sent % 512) % 512, 0);
        } else if out.len() >= limit {
            stream(&out, None)?;
            sent = (sent + out.len() % 10240) % 10240;
            out.clear();
        }
    }
    let tail = 10240 - (sent + out.len() % 10240) % 10240;
    out.extend(std::iter::repeat_n(0, if tail < 1024 { tail + 10240 } else { tail }));
    Ok(out)
}
