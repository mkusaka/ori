//! Read ahead to known header positions, rather than guessing the stream
//! direction from the last two misses. Random delta bases use their own window.
use super::Region;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};

const SPAN: usize = 65536;
const PREFIX: usize = 128;

pub(super) struct Scan<'a> {
    region: Region<'a>,
    last: u64,
    pub(super) calls: u64,
    pub(super) bytes: u64,
}

impl<'a> Scan<'a> {
    pub(super) fn buffered(file: &'a File, end: u64) -> BufReader<Self> {
        let region = Region { file, pos: 0, end };
        BufReader::with_capacity(SPAN, Self { region, last: 0, calls: 0, bytes: 0 })
    }

    pub(super) fn buffered_at(input: &BufReader<Self>, pos: u64) -> &[u8] {
        let bytes = input.buffer();
        let start = input.get_ref().region.pos - bytes.len() as u64;
        let skip = pos.wrapping_sub(start);
        if skip < bytes.len() as u64 { &bytes[skip as usize..] } else { &[] }
    }

    pub(super) fn position(input: &mut BufReader<Self>, pos: u64, following: &[u64]) {
        let available = Self::buffered_at(input, pos).len();
        input.consume(input.buffer().len() - available);
        if available != 0 {
            return;
        }
        let scan = input.get_mut();
        scan.region.pos = pos;
        // Keep the plan across short reads so each offset is considered once.
        if pos > scan.last {
            scan.last = pos;
            for &next in following {
                // Skip large intervening objects rather than copying them.
                if next - pos > (SPAN - PREFIX) as u64 || next - scan.last > 16384 {
                    break;
                }
                scan.last = next;
            }
        }
    }
}

impl Read for Scan<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // PREFIX is a read-ahead allowance, not a limit on compressed input.
        let limit = if self.region.pos <= self.last { (self.last - self.region.pos) as usize + PREFIX } else { 4096 };
        let len = buf.len().min(limit);
        let n = self.region.read(&mut buf[..len])?;
        if super::trace_ranges() {
            let start = self.region.pos - n as u64;
            fori_core::trace::number("odb", "pack_ordered", format_args!("{start} {n}"));
        }
        self.calls += 1;
        self.bytes += n as u64;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::FileExt;

    #[test]
    fn sparse_clusters_stop_after_the_last_header() -> io::Result<()> {
        let file = File::open(std::env::current_exe()?)?;
        let mut scan = Scan::buffered(&file, 600_000);
        let positions = [12, 4200, 4250, 75_000, 75_064, 180_000, 300_000];
        for (i, &pos) in positions.iter().enumerate() {
            Scan::position(&mut scan, pos, &positions[i + 1..]);
            let mut expected = [0; 42];
            file.read_exact_at(&mut expected, pos)?;
            let mut actual = [0; 42];
            scan.read_exact(&mut actual)?;
            assert_eq!(actual, expected);
        }
        let result = scan.into_inner();
        assert_eq!(result.calls, 4);
        assert_eq!(result.bytes, 4250 - 12 + 64 + 4 * PREFIX as u64);
        Ok(())
    }

    #[test]
    fn dense_scan_crosses_the_span_and_stops_at_the_pinned_end() -> io::Result<()> {
        let file = File::open(std::env::current_exe()?)?;
        let positions = (12..150_000).step_by(1024).collect::<Vec<_>>();
        let end = positions.last().copied().expect("positions") + 7;
        let mut scan = Scan::buffered(&file, end);
        for (i, &pos) in positions.iter().enumerate() {
            Scan::position(&mut scan, pos, &positions[i + 1..]);
            let mut expected = [0; 7];
            file.read_exact_at(&mut expected, pos)?;
            let mut actual = [0; 7];
            scan.read_exact(&mut actual)?;
            assert_eq!(actual, expected);
        }
        assert_eq!(scan.get_ref().calls, 3);
        assert!(scan.get_ref().bytes <= end - 12);
        assert!(scan.fill_buf()?.is_empty());
        Ok(())
    }

    #[test]
    fn forward_base_borrows_only_unconsumed_bytes_and_continues_at_their_end() -> io::Result<()> {
        use super::super::window::Window;
        use fori_core::{Id, Sha1};

        let file = File::open(std::env::current_exe()?)?;
        let end = 10_000;
        let mut scan = Scan::buffered(&file, end);
        Scan::position(&mut scan, 500, &[]);
        scan.read_exact(&mut [0; 20])?;
        let mut bases = Window::<Sha1>::default();
        for (pos, available) in [(520, 108), (627, 1), (628, 0), (519, 0), (0, 0), (9000, 0)] {
            let prefix = Scan::buffered_at(&scan, pos);
            assert_eq!(prefix.len(), available);
            let mut expected = [0; 40];
            file.read_exact_at(&mut expected, pos)?;
            let mut actual = [0; 40];
            let tail = bases.cursor(Id::null(), Region { file: &file, pos: pos + prefix.len() as u64, end });
            prefix.chain(tail).read_exact(&mut actual)?;
            assert_eq!(actual, expected);
        }
        assert_eq!(scan.buffer().len(), 108);
        assert_eq!(scan.get_ref().calls, 1);
        Ok(())
    }

    #[test]
    fn continuation_and_reposition_do_not_splice_bytes() -> io::Result<()> {
        let file = File::open(std::env::current_exe()?)?;
        let mut scan = Scan::buffered(&file, 90_000);
        let mut actual = [0; 4300];
        for pos in [500, 501, 6000] {
            Scan::position(&mut scan, pos, &[]);
            let mut expected = [0; 4300];
            file.read_exact_at(&mut expected, pos)?;
            scan.read_exact(&mut actual)?;
            assert_eq!(actual, expected);
        }
        Ok(())
    }
}
