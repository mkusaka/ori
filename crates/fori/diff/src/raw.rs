use super::{Change, Item};
use fori_core::{Error, HashKind, Id, Result};
use std::io::Write;

#[derive(Clone, Copy, Debug)]
pub struct Raw {
    pub nul: bool,
    pub quote_path: bool,
}
impl Raw {
    pub fn append<H: HashKind>(self, out: &mut Vec<u8>, change: Change<'_, H>) -> Result<()> {
        let empty = Item { mode: 0, id: Id::null() };
        let a = change.before.unwrap_or(empty);
        let b = change.after.unwrap_or(empty);
        let status = match (change.before, change.after) {
            _ if change.unmerged => b'U',
            (None, None) => b'U',
            (None, _) => b'A',
            (_, None) => b'D',
            _ if (a.mode ^ b.mode) & 0o170000 != 0 => b'T',
            _ => b'M',
        };
        write!(out, ":{:06o} {:06o} {} {} ", a.mode, b.mode, a.id.hex().as_str(), b.id.hex().as_str())
            .map_err(|e| Error::io("format raw diff", "", e))?;
        out.push(status);
        if self.nul {
            out.push(0);
            out.extend_from_slice(change.path);
            out.push(0);
        } else {
            out.push(b'\t');
            quote_path(out, change.path, self.quote_path);
            out.push(b'\n');
        }
        Ok(())
    }
}
pub fn quote_path(out: &mut Vec<u8>, path: &[u8], high: bool) {
    let escape = |c: u8| c < 32 || matches!(c, b'"' | b'\\' | 127) || (high && c >= 128);
    if !path.iter().copied().any(escape) {
        out.extend_from_slice(path);
        return;
    }
    out.push(b'"');
    for &c in path {
        if !escape(c) {
            out.push(c);
            continue;
        }
        out.push(b'\\');
        match c {
            7 => out.push(b'a'),
            8 => out.push(b'b'),
            9 => out.push(b't'),
            10 => out.push(b'n'),
            11 => out.push(b'v'),
            12 => out.push(b'f'),
            13 => out.push(b'r'),
            b'"' | b'\\' => out.push(c),
            _ => out.extend_from_slice(&[b'0' + (c >> 6), b'0' + ((c >> 3) & 7), b'0' + (c & 7)]),
        }
    }
    out.push(b'"');
}
