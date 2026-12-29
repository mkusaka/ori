use super::Region;
use fori_core::{HashKind, Id};
use std::io::{self, BufRead, Read};
use zlib_rs::Inflate;

/// The window belongs to one reader, not to the file descriptor. A nearby
/// request can start anywhere in the last pread, even before the last cursor.
#[derive(Default)]
pub(super) struct Window<H: HashKind> {
    pack: Option<Id<H>>,
    start: u64,
    used: usize,
    bytes: Vec<u8>,
}
#[derive(Default)]
pub(super) struct Scratch<H: HashKind> {
    pub(super) window: Window<H>,
    pub(super) state: Option<Inflate>,
    pub(super) output: Vec<u8>,
    pub(super) delta: Vec<u8>,
    pub(super) result: Vec<u8>,
    pub(super) chain: Vec<(u64, u64, u64)>,
    pub(super) seen: std::collections::HashSet<u64>,
}
impl<H: HashKind> Window<H> {
    pub(super) fn cursor<'a>(&'a mut self, pack: Id<H>, region: Region<'a>) -> Cursor<'a, H> {
        if self.pack != Some(pack) {
            self.pack = Some(pack);
            self.used = 0;
        }
        Cursor { window: self, region }
    }
}
pub(super) struct Cursor<'a, H: HashKind> {
    window: &'a mut Window<H>,
    pub(super) region: Region<'a>,
}
impl<H: HashKind> BufRead for Cursor<'_, H> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        let pos = self.region.pos;
        let w = &mut self.window;
        let skip = pos.wrapping_sub(w.start);
        if skip < w.used as u64 {
            return Ok(&w.bytes[skip as usize..w.used]);
        }
        // A header probe or a single tip usually fits in one page. Once a
        // reader needs another window, keep the larger read-ahead for scans.
        if w.bytes.len() < 65536 {
            w.bytes.resize(if w.bytes.is_empty() { 4096 } else { 65536 }, 0);
        }
        w.used = 0;
        let mut source = Region { file: self.region.file, pos, end: self.region.end };
        w.used = source.read(&mut w.bytes)?;
        w.start = pos;
        Ok(&w.bytes[..w.used])
    }
    fn consume(&mut self, n: usize) {
        self.region.pos = self.region.pos.saturating_add(n as u64);
    }
}
impl<H: HashKind> Read for Cursor<'_, H> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.fill_buf()?.read(buf)?;
        self.consume(n);
        Ok(n)
    }
}
