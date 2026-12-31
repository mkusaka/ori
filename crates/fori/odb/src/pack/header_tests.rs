use super::*;
use crate::produce::output::header_bytes;
use fori_core::{Sha1, Sha256};

struct Probe<'a> {
    bytes: &'a [u8],
    calls: usize,
    consumes: usize,
    fault: Option<io::ErrorKind>,
}

impl<'a> Probe<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, calls: 0, consumes: 0, fault: None }
    }
}

impl BufRead for Probe<'_> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.calls += 1;
        if let Some(kind) = self.fault.take() {
            return Err(kind.into());
        }
        Ok(self.bytes)
    }

    fn consume(&mut self, n: usize) {
        self.consumes += 1;
        self.bytes = &self.bytes[n..];
    }
}

impl Read for Probe<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = self.fill_buf()?.read(out)?;
        self.consume(n);
        Ok(n)
    }
}

#[test]
fn a_contiguous_header_needs_one_cursor_access() -> Result<()> {
    fn check<H: HashKind>() -> Result<()> {
        for tag in [1, 2, 3, 4, 6, 7] {
            for size in [0, 15, 16, 2047, 2048, 262144, usize::MAX] {
                let mut data = Vec::new();
                header_bytes(tag, size, &mut data);
                let size_len = data.len();
                match tag {
                    6 => data.extend([0x81, 0]), // OFS distance 256.
                    7 => data.extend(vec![0xab; H::LEN]),
                    _ => (),
                }
                let used = data.len();
                data.extend([0x78; 42]);
                let mut scalar = Probe::new(&data);
                let expected = header::<H>(&mut scalar, 268)?;
                assert_eq!(scalar.calls, size_len + if tag == 6 { 2 } else { usize::from(tag == 7) });
                let mut probe = Probe::new(&data);
                assert_eq!(buffered_header::<H>(&mut probe, 268)?, expected);
                assert_eq!((probe.calls, probe.consumes), (1, 1));
                assert_eq!(probe.bytes, &data[used..]);
                assert_eq!(probe.bytes, scalar.bytes);
                // Split inside every size, distance and object name. The
                // first compressed byte must still be next after the parse.
                for split in 1..=used {
                    let mut input = BufReader::with_capacity(split, data.as_slice());
                    assert_eq!(buffered_header::<H>(&mut input, 268)?, expected);
                    assert_eq!(byte(&mut input), Some(0x78));
                }
            }
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn invalid_headers_preserve_the_streaming_failure_position() {
    let mut bad_size = vec![0xbf; 9];
    bad_size.push(16); // Only four bits left in the tenth size byte.
    for mut data in [vec![0], vec![0x50], vec![0x60, 0], vec![0x60, 2], bad_size, vec![0xff; 11], {
        let mut ofs = vec![0x60];
        ofs.extend([0xff; 11]);
        ofs
    }] {
        data.extend([0; 42]);
        let mut scalar = data.as_slice();
        let mut probe = Probe::new(&data);
        assert!(header::<Sha256>(&mut scalar, 13).is_err());
        assert!(buffered_header::<Sha256>(&mut probe, 13).is_err());
        assert_eq!(probe.bytes, scalar);
        assert_eq!((probe.calls, probe.consumes), (1, 1));
    }
    let mut data = [0xab; 33];
    data[0] = 0x70;
    for n in 0..data.len() {
        let mut input = &data[..n];
        assert!(buffered_header::<Sha256>(&mut input, 13).is_err());
    }
}

#[test]
fn ofs_at_the_first_object_keeps_the_exact_cursor_at_both_width_limits() -> Result<()> {
    // Maximum size, then the biased encoding of u64::MAX - 12.
    let mut data = vec![0xef];
    data.extend([0xff; 8]);
    data.extend([15, 128]);
    data.extend([254; 8]);
    data.push(115);
    data.extend([0x78; 16]);
    for split in 1..=20 {
        let mut input = BufReader::with_capacity(split, data.as_slice());
        assert_eq!(buffered_header::<Sha1>(&mut input, u64::MAX)?, (Entry::Ofs(12), u64::MAX));
        assert_eq!(byte(&mut input), Some(0x78));
    }
    let mut probe = Probe::new(&data);
    assert_eq!(buffered_header::<Sha1>(&mut probe, u64::MAX)?, (Entry::Ofs(12), u64::MAX));
    assert_eq!(probe.bytes, &data[20..]);
    // One byte before the first object, an overflowing distance, and an
    // eleventh group after a representable but continued tenth group.
    for (pos, value, used) in [(19, 116, 20), (10, 129, 20), (19, 243, 21), (9, 143, 11), (9, 16, 10)] {
        let mut bad = data.clone();
        bad[pos] = value;
        let mut probe = Probe::new(&bad);
        assert!(buffered_header::<Sha1>(&mut probe, u64::MAX).is_err());
        assert_eq!(probe.bytes, &bad[used..]);
        assert_eq!((probe.calls, probe.consumes), (1, 1));
    }
    Ok(())
}

#[test]
fn only_interrupted_fills_retry() -> Result<()> {
    let data = [0x31; 42];
    let mut probe = Probe::new(&data);
    probe.fault = Some(io::ErrorKind::Interrupted);
    assert_eq!(buffered_header::<Sha1>(&mut probe, 12)?, (Entry::Whole(ObjectKind::Blob), 1));
    assert_eq!((probe.calls, probe.consumes), (2, 1));
    probe.fault = Some(io::ErrorKind::Other);
    assert!(buffered_header::<Sha1>(&mut probe, 12).is_err());
    assert_eq!((probe.calls, probe.consumes), (3, 1));
    Ok(())
}
