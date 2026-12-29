use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;

use fori_core::{Error, HashKind, Id, ObjectHasher, ObjectKind, Result};
use zlib_rs::{Inflate, InflateFlush, Status};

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
    decode_with(input, &mut None, path, id, output, |_, _, _| Ok(true))
}

pub(super) fn decode_with<H: HashKind, W: Write>(
    input: impl BufRead,
    state: &mut Option<Inflate>,
    path: &Path,
    id: &Id<H>,
    output: Option<&mut W>,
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
    let end = loop {
        let tail = buf.get_mut(used..32).ok_or_else(invalid)?;
        let n = decoder.read(tail).map_err(io)?;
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
            let header = decode_with(encoded.as_slice(), &mut state, Path::new("blob"), &id, dest, |_, _, _| Ok(true))?;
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
