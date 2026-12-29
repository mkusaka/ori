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
            self.bytes.clear();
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
        if pos >= self.region.end {
            return Ok(&[]);
        }
        let used = w.bytes.len();
        let skip = pos.wrapping_sub(w.start);
        if skip < used as u64 {
            return Ok(&w.bytes[skip as usize..]);
        }
        // Consecutive reads are a scan or a large object. A jump is often
        // a tree followed by its parent just before it in the same page.
        const PAGE: usize = 4096;
        const SCAN: usize = 65536;
        let sequential = used != 0 && skip.saturating_sub(used as u64) < PAGE as u64;
        let backward = used != 0 && pos < w.start && w.start - pos < w.bytes.capacity() as u64;
        let tail = w.start.saturating_add(used as u64) == self.region.end;
        let scan = w.bytes.capacity() >= SCAN || sequential || backward && tail && used == PAGE;
        let mut start = if scan && backward {
            // Leave a page ahead for this object and cover earlier siblings.
            pos.saturating_sub((SCAN - PAGE) as u64)
        } else if !scan && backward && tail {
            pos.min(self.region.end.saturating_sub(PAGE as u64))
        } else if !scan && used != 0 {
            pos & !(PAGE as u64 - 1)
        } else {
            pos
        };
        if scan {
            w.previous = None;
        } else if used == PAGE && (pos < w.start || w.previous.is_some()) {
            // Comparing two trees can alternate repeatedly between two pages.
            // Keep the last complete page only after the first backward jump.
            let (old_start, old) = w.previous.get_or_insert_with(|| (0, Vec::new()));
            std::mem::swap(old, &mut w.bytes);
            std::mem::swap(old_start, &mut w.start);
            if w.bytes.len() == PAGE && pos.wrapping_sub(w.start) < PAGE as u64 {
                return Ok(&w.bytes[(pos - w.start) as usize..]);
            }
        }
        loop {
            w.bytes.clear();
            w.bytes.reserve_exact(if scan { SCAN } else { PAGE });
            rustix::io::pread(self.region.file, rustix::buffer::spare_capacity(&mut w.bytes), start)?;
            // Never expose trailer bytes or growth past the pinned end.
            w.bytes.truncate(usize::try_from(self.region.end - start).unwrap_or(usize::MAX));
            w.start = start;
            let offset = (pos - start) as usize;
            if offset == 0 || offset < w.bytes.len() {
                return Ok(&w.bytes[offset..]);
            }
            // A short pread of the page prefix says nothing about the target.
            start = pos;
        }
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
    assert_eq!(window.bytes.capacity(), 65536);
    for pos in [40900, 40500, 38000, 12000] {
        file.read_exact_at(&mut expected, pos)?;
        window.cursor(pack, Region { file: &file, pos, end }).read_exact(&mut actual)?;
        assert_eq!(actual, expected);
        assert_eq!(window.start, 0);
    }
    // A backwards scan starts at a clipped final page. Never return the trailer.
    let mut tail = Window::<Sha1>::default();
    let end = 100_000;
    for pos in [end - 100, end - 300, end - 4200, end - 24000] {
        file.read_exact_at(&mut expected, pos)?;
        let mut cursor = tail.cursor(pack, Region { file: &file, pos, end });
        assert!(cursor.fill_buf()?.len() as u64 <= end - pos);
        cursor.read_exact(&mut actual)?;
        assert_eq!(actual, expected);
    }
    assert_eq!(tail.start, end - 4200 - (65536 - 4096));
    Ok(())
}

impl<H: HashKind> Read for Cursor<'_, H> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.fill_buf()?.read(buf)?;
        self.consume(n);
        Ok(n)
    }
}
