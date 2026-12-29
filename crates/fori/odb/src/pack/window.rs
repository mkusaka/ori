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
    previous: Option<(u64, Vec<u8>)>,
}
#[derive(Default)]
pub(super) struct Scratch<H: HashKind> {
    pub(super) windows: Vec<Window<H>>,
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
            self.previous = None;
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
        // Consecutive reads are a scan or a large object. A jump is often
        // a tree followed by its parent just before it in the same page.
        const PAGE: usize = 4096;
        let sequential = w.used != 0 && skip.saturating_sub(w.used as u64) < PAGE as u64;
        let start = if w.used != 0 && !sequential && w.bytes.len() == PAGE {
            pos & !(PAGE as u64 - 1)
        } else if w.used != 0 && pos < w.start && w.start - pos < PAGE as u64 {
            // A newest-first walk can scan a pack backwards. Leave a page
            // ahead for this object and cover earlier siblings with the rest.
            pos.saturating_sub((w.bytes.len() - PAGE) as u64)
        } else {
            pos
        };
        if w.bytes.is_empty() {
            w.bytes.resize(PAGE, 0);
        } else if sequential && w.bytes.len() == PAGE {
            w.previous = None;
            w.bytes.resize(65536, 0);
        } else if w.used == PAGE && w.bytes.len() == PAGE && (pos < w.start || w.previous.is_some()) {
            // Comparing two trees can alternate repeatedly between two pages.
            // Keep the last complete page only after the first backward jump.
            let (old_start, old) = w.previous.get_or_insert_with(|| (0, Vec::new()));
            std::mem::swap(old, &mut w.bytes);
            std::mem::swap(old_start, &mut w.start);
            if w.bytes.len() == PAGE && pos.wrapping_sub(w.start) < PAGE as u64 {
                return Ok(&w.bytes[(pos - w.start) as usize..]);
            }
            w.bytes.resize(PAGE, 0);
        }
        w.used = 0;
        let mut source = Region { file: self.region.file, pos: start, end: self.region.end };
        w.used = source.read(&mut w.bytes)?;
        w.start = start;
        let offset = (pos - start) as usize;
        if offset != 0 && w.used <= offset {
            // A short pread of the page prefix says nothing about the target.
            w.used = 0;
            source.pos = pos;
            w.used = source.read(&mut w.bytes)?;
            w.start = pos;
            return Ok(&w.bytes[..w.used]);
        }
        Ok(&w.bytes[offset..w.used])
    }
    fn consume(&mut self, n: usize) {
        self.region.pos = self.region.pos.saturating_add(n as u64);
    }
}
#[test]
fn random_probes_share_a_page_before_scanning() -> io::Result<()> {
    use fori_core::Sha1;
    use std::os::unix::fs::FileExt;

    let file = std::fs::File::open(std::env::current_exe()?)?;
    let end = file.metadata()?.len();
    let mut window = Window::<Sha1>::default();
    let pack = Id::null();
    for pos in [12, 50342, 38194, 37921, 50342, 38194, 50342, 37921] {
        let mut expected = [0; 64];
        let mut actual = [0; 64];
        file.read_exact_at(&mut expected, pos)?;
        window.cursor(pack, Region { file: &file, pos, end }).read_exact(&mut actual)?;
        assert_eq!(actual, expected);
        assert_eq!(window.bytes.len(), 4096);
    }
    assert_eq!(window.start, 36864);
    assert_eq!(window.previous.as_ref().map(|(start, _)| *start), Some(49152));
    let mut actual = [0; 64];
    let mut expected = [0; 64];
    file.read_exact_at(&mut expected, 40950)?;
    window.cursor(pack, Region { file: &file, pos: 40950, end }).read_exact(&mut actual)?;
    assert_eq!(actual, expected);
    assert_eq!(window.bytes.len(), 65536);
    for pos in [40900, 40500, 38000, 12000] {
        file.read_exact_at(&mut expected, pos)?;
        window.cursor(pack, Region { file: &file, pos, end }).read_exact(&mut actual)?;
        assert_eq!(actual, expected);
        assert_eq!(window.start, 0);
    }
    Ok(())
}

impl<H: HashKind> Read for Cursor<'_, H> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.fill_buf()?.read(buf)?;
        self.consume(n);
        Ok(n)
    }
}
