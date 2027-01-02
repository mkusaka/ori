use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;

use fori_core::{Error, HashKind, Id, ObjectHasher, ObjectKind, Result};
use zlib_rs::{Inflate, InflateFlush, Status};

/// Reuse only storage: unread compressed bytes and the file belong to this lookup.
pub(super) struct Input<'a, R> {
    file: R,
    buf: &'a mut [u8],
    unread: std::ops::Range<usize>,
}

impl<'a, R> Input<'a, R> {
    pub(super) fn new(file: R, buf: &'a mut Vec<u8>) -> Self {
        const SIZE: usize = 8192;
        if buf.len() < SIZE {
            buf.resize(SIZE, 0);
        }
        Self { file, buf: &mut buf[..SIZE], unread: 0..0 }
    }
}

impl<R: Read> BufRead for Input<'_, R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.unread.is_empty() {
            self.unread = 0..self.file.read(self.buf)?;
        }
        Ok(&self.buf[self.unread.clone()])
    }

    fn consume(&mut self, n: usize) {
        self.unread.start += n.min(self.unread.len());
    }
}

impl<R: Read> Read for Input<'_, R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let n = self.fill_buf()?.read(out)?;
        self.consume(n);
        Ok(n)
    }
}

// zlib-rs needs 260 output bytes to enter its fast loop.
pub(super) const BODY_SPARE: usize = 260;

// Keep the old decode limit even when the first commit only needs 1 KiB.
pub(super) fn body_capacity(size: u64) -> usize {
    if size <= (1024 - BODY_SPARE) as u64 {
        1024
    } else if size <= 32 << 20 {
        (size as usize).max(4096).next_power_of_two()
    } else {
        128 << 10
    }
}

pub(super) struct Decoder<R> {
    input: R,
    z: Inflate,
    finished: bool,
}

impl<R: BufRead> Decoder<R> {
    pub(super) fn new(input: R) -> Self {
        Self { input, z: Inflate::new(true, 15), finished: false }
    }

    pub(super) fn reuse(input: R, mut z: Inflate) -> Self {
        z.reset(true);
        Self { input, z, finished: false }
    }
    /// Decode exactly one buffered pack body. Give the inflater available
    /// scratch space for its fast loop, but never expose bytes past the size.
    pub(super) fn body<'a>(&mut self, buf: &'a mut [u8], size: usize) -> io::Result<&'a [u8]> {
        if size > buf.len() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        // Bound speculative output for a stream longer than its declared size.
        let limit = size.saturating_add(BODY_SPARE).min(buf.len());
        let mut written = 0;
        while !self.finished {
            let mut extra = [0];
            let tail = if written < limit { &mut buf[written..limit] } else { &mut extra };
            match self.read(tail) {
                Ok(n) if n <= size - written => written += n,
                Ok(_) => return Err(io::ErrorKind::InvalidData.into()),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        if written != size {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(&buf[..size])
    }

    pub(super) fn state(self) -> Inflate {
        self.z
    }
    pub(super) fn into_inner(self) -> R {
        self.input
    }
}

impl<R: BufRead> Read for Decoder<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while !self.finished && !buf.is_empty() {
            let input = self.input.fill_buf()?;
            let before = (self.z.total_in(), self.z.total_out());
            let status = self
                .z
                .decompress(input, buf, InflateFlush::NoFlush)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid compressed object"))?;
            let consumed = (self.z.total_in() - before.0) as usize;
            let written = (self.z.total_out() - before.1) as usize;
            #[cfg(feature = "inflate-count")]
            count_inflated(written);
            self.input.consume(consumed);
            self.finished = status == Status::StreamEnd;
            if written != 0 || self.finished {
                return Ok(written);
            }
            if consumed == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
        }
        Ok(0)
    }
}

// Only the separate instrumentation pass sets this variable. Emit one
// record per chunk so worker and main-thread totals survive process::exit.
#[cfg(feature = "inflate-count")]
fn count_inflated(bytes: usize) {
    use std::sync::{Mutex, OnceLock};
    static SINK: OnceLock<Option<Mutex<File>>> = OnceLock::new();
    let sink = SINK.get_or_init(|| {
        let path = std::env::var_os("FORI_INFLATE_LOG")?;
        File::options().create(true).append(true).open(path).ok().map(Mutex::new)
    });
    if let Some(sink) = sink
        && let Ok(mut file) = sink.lock()
    {
        let _ = writeln!(file, "{bytes}");
    }
}

fn invalid() -> Error {
    Error::corrupt("invalid loose object")
}

fn parse(header: &[u8]) -> Result<(ObjectKind, u64)> {
    let space = memchr::memchr(b' ', header).ok_or_else(invalid)?;
    let (name, suffix) = header.split_at(space);
    let kind = ObjectKind::from_name(name).ok_or_else(invalid)?;
    let digits = suffix.strip_prefix(b" ").ok_or_else(invalid)?;
    if digits.is_empty() || (digits.starts_with(b"0") && digits.len() > 1) || !digits.iter().all(u8::is_ascii_digit) {
        return Err(invalid());
    }
    let size = std::str::from_utf8(digits).ok().and_then(|s| s.parse().ok()).ok_or_else(invalid)?;
    Ok((kind, size))
}

pub(super) fn read<H: HashKind>(path: &Path, id: &Id<H>, output: Option<&mut impl Write>) -> Result<(ObjectKind, u64)> {
    let io = |e| Error::io("read loose object", path, e);
    decode(BufReader::new(File::open(path).map_err(io)?), path, id, output)
}

pub(super) fn decode<H: HashKind>(
    input: impl BufRead,
    path: &Path,
    id: &Id<H>,
    output: Option<&mut impl Write>,
) -> Result<(ObjectKind, u64)> {
    decode_with(input, &mut None, path, id, output, false, |_, _, _| Ok(true))
}

pub(super) fn decode_with<H: HashKind, W: Write>(
    input: impl BufRead,
    state: &mut Option<Inflate>,
    path: &Path,
    id: &Id<H>,
    output: Option<&mut W>,
    exact_header: bool,
    prefix: impl FnOnce(&mut W, ObjectKind, u64) -> Result<bool>,
) -> Result<(ObjectKind, u64)> {
    let io = |e| Error::io("read loose object", path, e);
    let mut decoder = match state.take() {
        Some(z) => Decoder::reuse(input, z),
        None => Decoder::new(input),
    };
    // Also used under ref validation and checkout on a limited stack.
    let mut buf = [0; 8192];
    let mut used = 0;
    let mut header_error = None;
    let end = loop {
        let limit = if exact_header { (used + 1).min(32) } else { 32 };
        let tail = buf.get_mut(used..limit).ok_or_else(invalid)?;
        let n = match decoder.read(tail) {
            // The inflater can report a bad trailer after emitting the last
            // header byte of an empty blob. Only a header-only read may use it.
            Err(err) if exact_header && decoder.z.total_out() == used as u64 + 1 && tail.first() == Some(&0) => {
                header_error = Some(err);
                1
            }
            result => result.map_err(io)?,
        };
        if n == 0 {
            return Err(invalid());
        }
        used += n;
        if let Some(pos) = memchr::memchr(0, buf.get(..used).ok_or_else(invalid)?) {
            break pos;
        }
    };
    let (kind, size) = parse(buf.get(..end).ok_or_else(invalid)?)?;
    let mut output = output;
    if let Some(out) = output.as_deref_mut()
        && !prefix(out, kind, size)?
    {
        output = None;
    }
    let Some(output) = output else {
        *state = Some(decoder.state());
        return Ok((kind, size));
    };
    if let Some(err) = header_error {
        return Err(io(err));
    }
    let mut hash = ObjectHasher::<H>::new(kind, size);
    let mut remaining = size;
    let mut chunk = buf.get(end + 1..used).ok_or_else(invalid)?;
    loop {
        remaining = remaining.checked_sub(chunk.len() as u64).ok_or_else(invalid)?;
        hash.update(chunk);
        output.write_all(chunk).map_err(|e| Error::io("write object contents", path, e))?;
        let n = decoder.read(&mut buf).map_err(io)?;
        if n == 0 {
            break;
        }
        chunk = buf.get(..n).ok_or_else(invalid)?;
    }
    if remaining != 0 {
        return Err(invalid());
    }
    if !decoder.input.fill_buf().map_err(io)?.is_empty() {
        return Err(Error::corrupt("garbage at end of loose object"));
    }
    let actual = hash.finish()?;
    if actual != *id {
        return Err(Error::hash_path_mismatch(actual));
    }
    *state = Some(decoder.state());
    Ok((kind, size))
}

#[cfg(test)]
fn compressed(data: &[u8]) -> Result<Vec<u8>> {
    let mut z = zlib_rs::Deflate::new(1, true, 15);
    let mut out = Vec::new();
    if !data.is_empty() {
        super::write::compress(&mut z, data, &mut out)?;
    }
    super::write::compress(&mut z, &[], &mut out)?;
    Ok(out)
}

#[test]
fn short_blob_headers_do_not_inflate_a_damaged_body() -> Result<()> {
    for data in [&b""[..], b"x"] {
        let id = fori_core::hash_object::<fori_core::Sha1>(ObjectKind::Blob, data)?;
        let mut raw = format!("blob {}\0", data.len()).into_bytes();
        raw.extend_from_slice(data);
        let mut encoded = compressed(&raw)?;
        *encoded.last_mut().ok_or_else(invalid)? ^= 1;
        let path = Path::new("blob");
        assert!(decode(encoded.as_slice(), path, &id, Some(&mut io::sink())).is_err());
        let info =
            decode_with(encoded.as_slice(), &mut None, path, &id, Some(&mut io::sink()), true, |_, _, _| Ok(false))?;
        assert_eq!(info, (ObjectKind::Blob, data.len() as u64));
    }
    Ok(())
}

#[test]
fn loose_input_refills_only_after_consumption_and_retries_without_stale_bytes() -> io::Result<()> {
    struct Short(u8);
    impl Read for Short {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.0 += 1;
            match self.0 {
                1 => (&b"abc"[..]).read(buf),
                2 => Err(io::ErrorKind::Interrupted.into()),
                3 => (&b"d"[..]).read(buf),
                _ => Ok(0),
            }
        }
    }
    let mut buf = vec![0xff; 65536];
    let mut input = Input::new(Short(0), &mut buf);
    assert_eq!(input.read(&mut [])?, 0);
    assert_eq!(input.file.0, 0);
    assert_eq!(input.fill_buf()?, b"abc");
    input.consume(1);
    assert_eq!(input.fill_buf()?, b"bc");
    let mut bytes = [0; 4];
    assert_eq!(input.read(&mut bytes)?, 2);
    assert_eq!(&bytes[..2], b"bc");
    assert_eq!(input.fill_buf().expect_err("interrupted refill").kind(), io::ErrorKind::Interrupted);
    assert_eq!(input.fill_buf()?, b"d");
    input.consume(1);
    assert!(input.fill_buf()?.is_empty());
    assert_eq!(buf.len(), 65536);
    assert!(buf[8192..].iter().all(|&b| b == 0xff));
    Ok(())
}

#[test]
fn reused_input_discards_read_ahead_after_partial_and_failed_loose_reads() -> Result<()> {
    use fori_core::{Sha256, hash_object};
    let mut seed = 17u32;
    let data: Vec<_> = (0..25000)
        .map(|_| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 24) as u8
        })
        .collect();
    let id = hash_object::<Sha256>(ObjectKind::Blob, &data)?;
    let encoded = compressed(&[b"blob 25000\0".as_slice(), &data].concat())?;
    assert!(encoded.len() > 16384);
    let small = compressed(b"blob 2\0ok")?;
    let other = hash_object::<Sha256>(ObjectKind::Blob, b"ok")?;
    let mut buf = Vec::new();
    let mut state = None;
    let mut output = Vec::new();
    let mut read = |file: &[u8], name, dest: Option<&mut Vec<u8>>| {
        let input = Input::new(file, &mut buf);
        decode_with(input, &mut state, Path::new("blob"), &name, dest, false, |_, _, _| Ok(true))
    };
    assert_eq!(read(&encoded, id, None)?, (ObjectKind::Blob, 25000));
    assert!(read(&[], other, Some(&mut output)).is_err());
    assert!(read(&encoded[..8192], id, Some(&mut output)).is_err());
    assert!(read(&[small.as_slice(), b"junk"].concat(), other, Some(&mut output)).is_err());
    assert!(read(&small, id, Some(&mut output)).is_err());
    output.clear();
    read(&small, other, Some(&mut output))?;
    assert_eq!(output, b"ok");
    output.clear();
    read(&encoded, id, Some(&mut output))?;
    assert_eq!(output, data);
    assert_eq!(buf.len(), 8192);
    Ok(())
}

#[test]
fn short_body_storage_preserves_decode_limits_and_streaming_cutoff() {
    for size in 0usize..=4096 {
        let cap = body_capacity(size as u64);
        assert_eq!(cap, if size <= 764 { 1024 } else { 4096 });
        assert_eq!((size + BODY_SPARE).min(cap), (size + 260).min(4096));
    }
    for power in 12..=25 {
        let bytes = 1u64 << power;
        assert_eq!(body_capacity(bytes - 1), bytes as usize);
        assert_eq!(body_capacity(bytes), bytes as usize);
        if power < 25 {
            assert_eq!(body_capacity(bytes + 1), bytes as usize * 2);
        }
    }
    for size in [(32 << 20) + 1, u32::MAX as u64, u64::MAX] {
        assert_eq!(body_capacity(size), 128 << 10);
    }
}

#[test]
fn buffered_pack_bodies_stop_at_stream_end() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let mut state = Inflate::new(true, 15);
    let mut buf = vec![0; 4096];
    for size in [0, 1, 31, 259, 260, 261, 763, 764, 765, 1023, 4095, 4096] {
        let data: Vec<_> = (0..size).map(|i| (i % 71) as u8).collect();
        let mut pack = compressed(&data)?;
        let next = pack.len();
        pack.extend(compressed(b"another object")?);
        for capacity in [4096, body_capacity(size as u64)] {
            for chunk in [1, 7, pack.len()] {
                let mut input = BufReader::with_capacity(chunk, pack.as_slice());
                let mut decoder = Decoder::reuse(&mut input, state);
                assert_eq!(decoder.body(&mut buf[..capacity], size)?, data);
                state = decoder.state();
                let mut remaining = Vec::new();
                input.read_to_end(&mut remaining)?;
                assert_eq!(remaining, &pack[next..]);
            }
        }
        let mut damaged = pack[..next].to_vec();
        damaged[next - 1] ^= 1;
        assert!(Decoder::new(damaged.as_slice()).body(&mut buf, size).is_err());
        assert!(Decoder::new(&pack[..next - 1]).body(&mut buf, size).is_err());
        if size > 0 {
            assert!(Decoder::new(pack.as_slice()).body(&mut buf, size - 1).is_err());
        }
        assert!(Decoder::new(pack.as_slice()).body(&mut buf, size + 1).is_err());
    }
    Ok(())
}

#[test]
fn forged_small_body_cannot_use_all_of_a_large_scratch_buffer() -> Result<()> {
    let pack = compressed(&[42; 8192])?;
    let mut decoder = Decoder::new(pack.as_slice());
    let mut scratch = vec![0; 8192];
    assert_eq!(decoder.body(&mut scratch, 1).unwrap_err().kind(), io::ErrorKind::InvalidData);
    assert_eq!(decoder.state().total_out(), 261);
    Ok(())
}

#[test]
fn reset_inflater_after_partial_header_and_full_read() -> Result<()> {
    let mut state = None;
    for data in [&[1; 128][..], b"next"] {
        let id = fori_core::hash_object::<fori_core::Sha1>(ObjectKind::Blob, data)?;
        let mut z = zlib_rs::Deflate::new(1, true, 15);
        let mut encoded = Vec::new();
        super::write::compress(&mut z, format!("blob {}\0", data.len()).as_bytes(), &mut encoded)?;
        super::write::compress(&mut z, data, &mut encoded)?;
        super::write::compress(&mut z, &[], &mut encoded)?;
        let mut out = Vec::new();
        for dest in [None, Some(&mut out)] {
            let header =
                decode_with(encoded.as_slice(), &mut state, Path::new("blob"), &id, dest, false, |_, _, _| Ok(true))?;
            assert_eq!(header, (ObjectKind::Blob, data.len() as u64));
            assert!(state.is_some());
        }
        assert_eq!(out, data);
        let wrong = Id::<fori_core::Sha1>::null();
        let error = decode(encoded.as_slice(), Path::new("blob"), &wrong, Some(&mut io::sink())).unwrap_err();
        assert!(error.is_hash_path_mismatch());
        assert!(matches!(error.reason(), fori_core::Reason::Corrupt(_)));
        assert!(!Error::corrupt(format!("{id}: hash-path mismatch")).is_hash_path_mismatch());
    }
    Ok(())
}
