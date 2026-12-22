//! Reading objects piece by piece. Ported from odb/streaming.c.
//!
//! Copyright (c) 2011, Google Inc.

use super::{OBJECT_INFO_DIE_IF_CORRUPT, ObjectInfo, Odb, WANT_CONTENT, WANT_SIZE, WANT_TYPE};
use crate::hash::ObjectId;
use crate::object::ObjectType;
use crate::wrapper::{read_in_full, write_in_full, xwrite};

const FILTER_BUFFER: usize = 1024 * 16;

/// The source of the data; dropping it releases its resources.
pub trait StreamReader {
    /// Reads up to `buf.len()` bytes: 0 at the end, negative on error.
    fn read(&mut self, buf: &mut [u8]) -> isize;
}

/// `struct odb_stream`
pub struct OdbStream {
    pub type_: ObjectType,
    /// Inflated size of the full object, unless it is filtered.
    pub size: usize,
    reader: Box<dyn StreamReader>,
}

/// `struct stream_filter`: see convert.c.
pub trait StreamFilter {
    /// Converts `input`, or drains the filter if it is `None`, into `output`.
    /// Returns how much of each was used, or `None` on error.
    fn filter(&mut self, input: Option<&[u8]>, output: &mut [u8]) -> Option<(usize, usize)>;
}

impl OdbStream {
    pub fn new(type_: ObjectType, size: usize, reader: Box<dyn StreamReader>) -> OdbStream {
        OdbStream { type_, size, reader }
    }

    /// `odb_stream_read()`
    pub fn read(&mut self, buf: &mut [u8]) -> isize {
        self.reader.read(buf)
    }

    /// `odb_stream_from_fd()`; the descriptor is not closed.
    pub fn from_fd(fd: i32, size: usize, type_: ObjectType) -> OdbStream {
        OdbStream::new(type_, size, Box::new(FdStream { fd, remaining: size }))
    }

    /// `attach_stream_filter()`
    fn filtered(self, filter: Box<dyn StreamFilter>) -> OdbStream {
        let type_ = self.type_;
        let reader = Filtered {
            upstream: self,
            filter,
            ibuf: vec![0; FILTER_BUFFER],
            obuf: vec![0; FILTER_BUFFER],
            i: 0..0,
            o: 0..0,
            input_finished: false,
        };
        // The size is unknown.
        OdbStream::new(type_, usize::MAX, Box::new(reader))
    }
}

struct Filtered {
    upstream: OdbStream,
    filter: Box<dyn StreamFilter>,
    ibuf: Vec<u8>,
    obuf: Vec<u8>,
    /// The unprocessed parts of the buffers.
    i: std::ops::Range<usize>,
    o: std::ops::Range<usize>,
    input_finished: bool,
}

impl StreamReader for Filtered {
    fn read(&mut self, buf: &mut [u8]) -> isize {
        let mut filled = 0;
        while filled < buf.len() {
            // do we already have filtered output?
            if !self.o.is_empty() {
                let n = self.o.len().min(buf.len() - filled);
                buf[filled..filled + n].copy_from_slice(&self.obuf[self.o.start..self.o.start + n]);
                self.o.start += n;
                filled += n;
                continue;
            }

            // do we have anything to feed the filter with?
            if !self.i.is_empty() {
                let Some((used, made)) = self.filter.filter(Some(&self.ibuf[self.i.clone()]), &mut self.obuf) else {
                    return -1;
                };
                self.i.start += used;
                self.o = 0..made;
                continue;
            }

            // tell the filter to drain upon no more input
            if self.input_finished {
                let Some((_, made)) = self.filter.filter(None, &mut self.obuf) else {
                    return -1;
                };
                self.o = 0..made;
                if made == 0 {
                    break;
                }
                continue;
            }

            // refill the input from the upstream
            let n = self.upstream.read(&mut self.ibuf);
            if n < 0 {
                return -1;
            }
            self.i = 0..n as usize;
            self.input_finished = n == 0;
        }
        filled as isize
    }
}

struct Incore {
    buf: Vec<u8>,
    pos: usize,
}

impl StreamReader for Incore {
    fn read(&mut self, buf: &mut [u8]) -> isize {
        let n = buf.len().min(self.buf.len() - self.pos);
        buf[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        n as isize
    }
}

struct FdStream {
    fd: i32,
    remaining: usize,
}

impl StreamReader for FdStream {
    fn read(&mut self, buf: &mut [u8]) -> isize {
        let count = self.remaining.min(buf.len());
        if count == 0 {
            return 0;
        }
        if read_in_full(self.fd, &mut buf[..count]) != count as isize {
            return -1;
        }
        self.remaining -= count;
        count as isize
    }
}

fn lseek_cur(fd: i32, offset: usize) -> bool {
    // SAFETY: plain system call.
    unsafe { libc::lseek(fd, offset as libc::off_t, libc::SEEK_CUR) != -1 }
}

impl Odb {
    fn open_istream_incore(&'static self, oid: &ObjectId) -> Option<OdbStream> {
        let mut oi = ObjectInfo::new(WANT_TYPE | WANT_SIZE | WANT_CONTENT);
        self.read_object_info(oid, Some(&mut oi), OBJECT_INFO_DIE_IF_CORRUPT).ok()?;
        let buf = oi.content.expect("requested");
        Some(OdbStream::new(oi.type_, buf.len(), Box::new(Incore { buf, pos: 0 })))
    }

    /// `odb_stream_from_object()`
    pub fn stream_object(&'static self, oid: &ObjectId, filter: Option<Box<dyn StreamFilter>>) -> Option<OdbStream> {
        let real = crate::replace_object::lookup_replace_object(self.repo, oid);
        let st = self.source().read_object_stream(&real).or_else(|| self.open_istream_incore(&real))?;
        Some(match filter {
            Some(filter) => st.filtered(filter),
            None => st,
        })
    }

    /// `odb_stream_blob_to_fd()`: with `can_seek`, long runs of NUL bytes become
    /// holes.
    pub fn stream_blob_to_fd(
        &'static self,
        fd: i32,
        oid: &ObjectId,
        filter: Option<Box<dyn StreamFilter>>,
        can_seek: bool,
    ) -> i32 {
        let Some(mut st) = self.stream_object(oid, filter) else { return -1 };
        if st.type_ != ObjectType::Blob {
            return -1;
        }
        let mut kept = 0;
        let mut buf = [0; 1024 * 16];
        loop {
            let Ok(n) = usize::try_from(st.read(&mut buf)) else { return -1 };
            if n == 0 {
                break;
            }
            if can_seek && n == buf.len() && buf.iter().all(|&c| c == 0) {
                kept += n;
                continue;
            }
            if kept != 0 && !lseek_cur(fd, kept) {
                return -1;
            }
            kept = 0;
            if !write_in_full(fd, &buf[..n]) {
                return -1;
            }
        }
        if kept != 0 && (!lseek_cur(fd, kept - 1) || xwrite(fd, b"\0") != 1) {
            return -1;
        }
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Doubles every byte, holding one back until drained.
    struct Doubler(Option<u8>);
    impl StreamFilter for Doubler {
        fn filter(&mut self, input: Option<&[u8]>, output: &mut [u8]) -> Option<(usize, usize)> {
            let next = input.map(|i| i[0]);
            let made = match std::mem::replace(&mut self.0, next) {
                Some(c) => {
                    output[..2].fill(c);
                    2
                }
                None => 0,
            };
            Some((usize::from(input.is_some()), made))
        }
    }

    #[test]
    fn filters_are_fed_and_drained() {
        let data: Vec<u8> = (0..100).collect();
        let st = OdbStream::new(ObjectType::Blob, data.len(), Box::new(Incore { buf: data.clone(), pos: 0 }));
        let mut st = st.filtered(Box::new(Doubler(None)));
        let mut out = Vec::new();
        let mut buf = [0; 7];
        loop {
            let n = st.read(&mut buf);
            if n <= 0 {
                break;
            }
            out.extend_from_slice(&buf[..n as usize]);
        }
        assert_eq!(out, data.iter().flat_map(|&c| [c, c]).collect::<Vec<_>>());
    }
}
