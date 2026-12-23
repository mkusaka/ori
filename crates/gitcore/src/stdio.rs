//! Buffered streams with C stdio semantics, plus `exit()`/`atexit()`.
//!
//! Upstream relies on stdio details (full buffering unless a terminal, sticky
//! error flags, flushing at exit), so they are modelled explicitly here. The
//! buffers have the size that the C library of the system gives them, and are
//! written at the same moments: otherwise errors would appear at other places,
//! where nobody looks for them.

use crate::usage::{errno, push_decoded, set_errno};
use crate::wrapper::{fstat, write_in_full, xread, xwrite};
use crate::{trace2, usage};
use std::fmt;
use std::ops::{Deref, DerefMut};
use std::panic::Location;
use std::sync::{Arc, Mutex, MutexGuard, Weak};

/// Whether the C library is that of BSD rather than that of GNU.
const BSD: bool = cfg!(target_vendor = "apple");
/// `BUFSIZ`, for descriptors whose status is unknown.
const BUFSZ: usize = if BSD { 1024 } else { 8192 };

/// What is not written yet.
#[derive(Debug)]
enum Pending {
    Own(Vec<u8>),
    /// Also known to [`exit`]
    Shared(Arc<Mutex<Vec<u8>>>),
}

enum PendingGuard<'a> {
    Own(&'a mut Vec<u8>),
    Shared(MutexGuard<'a, Vec<u8>>),
}

impl Pending {
    fn get(&mut self) -> PendingGuard<'_> {
        match self {
            Pending::Own(buf) => PendingGuard::Own(buf),
            Pending::Shared(buf) => PendingGuard::Shared(buf.lock().unwrap_or_else(|e| e.into_inner())),
        }
    }
}

impl Deref for PendingGuard<'_> {
    type Target = Vec<u8>;
    fn deref(&self) -> &Vec<u8> {
        match self {
            PendingGuard::Own(buf) => buf,
            PendingGuard::Shared(buf) => buf,
        }
    }
}

impl DerefMut for PendingGuard<'_> {
    fn deref_mut(&mut self) -> &mut Vec<u8> {
        match self {
            PendingGuard::Own(buf) => buf,
            PendingGuard::Shared(buf) => buf,
        }
    }
}

/// The streams with a descriptor of their own that were written to.
static OPEN: Mutex<Vec<(i32, Weak<Mutex<Vec<u8>>>)>> = Mutex::new(Vec::new());

/// The subset of C's `FILE` that Git uses. Closes its descriptor on drop.
#[derive(Debug)]
pub struct Stream {
    fd: i32,
    rbuf: Vec<u8>,
    rpos: usize,
    wbuf: Pending,
    /// The size of the buffers, 0 before the first use.
    size: usize,
    line_buffered: bool,
    eof: bool,
    failed: bool,
    owned: bool,
    /// Whether [`exit`] writes what is in the buffer.
    kept: bool,
    unbuffered: bool,
}

impl Stream {
    /// `fdopen()`: takes ownership of `fd`.
    pub const fn from_fd(fd: i32) -> Stream {
        let mut stream = Stream::standard(fd);
        (stream.owned, stream.kept) = (true, true);
        stream
    }

    /// [`Self::from_fd`] for a file that is removed at exit
    pub const fn from_temporary(fd: i32) -> Stream {
        let mut stream = Stream::standard(fd);
        stream.owned = true;
        stream
    }

    const fn standard(fd: i32) -> Stream {
        Stream {
            fd,
            rbuf: Vec::new(),
            rpos: 0,
            wbuf: Pending::Own(Vec::new()),
            size: 0,
            line_buffered: false,
            eof: false,
            failed: false,
            owned: false,
            kept: false,
            unbuffered: false,
        }
    }

    /// `fseek(fp, 0, SEEK_SET)` of a stream that has only been read.
    pub fn rewind(&mut self) -> bool {
        self.rbuf.clear();
        (self.rpos, self.eof) = (0, false);
        // SAFETY: lseek has no memory effects.
        unsafe { libc::lseek(self.fd, 0, libc::SEEK_SET) == 0 }
    }

    pub fn fd(&self) -> i32 {
        self.fd
    }

    /// `setbuf(fp, NULL)` for reading: never takes more than was asked for.
    pub fn set_unbuffered(&mut self) {
        self.unbuffered = true;
    }

    pub fn error(&self) -> bool {
        self.failed
    }

    pub fn eof(&self) -> bool {
        self.eof
    }

    /// Determines the size of the buffers before the first use, like
    /// `__smakebuf()` of BSD and `_IO_file_doallocate()` of GNU.
    fn allocate(&mut self) {
        if self.size != 0 {
            return;
        }
        let saved = errno();
        let st = fstat(self.fd);
        self.size = st.as_ref().map_or(0, |st| st.st_blksize as usize);
        if self.size == 0 {
            self.size = BUFSZ;
        }
        // SAFETY: isatty only inspects the descriptor.
        if st.is_some_and(|st| st.st_mode & libc::S_IFMT == libc::S_IFCHR) && unsafe { libc::isatty(self.fd) } == 1 {
            self.line_buffered = true;
            if BSD {
                self.size = 4096;
            }
        }
        set_errno(saved);
    }

    fn register(&mut self) {
        if self.kept && matches!(self.wbuf, Pending::Own(_)) {
            let buf = Arc::default();
            let mut open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
            open.retain(|(_, buf)| buf.strong_count() != 0);
            open.push((self.fd, Arc::downgrade(&buf)));
            self.wbuf = Pending::Shared(buf);
        }
    }

    fn fill(&mut self) -> bool {
        if self.rpos < self.rbuf.len() {
            return true;
        }
        if self.eof {
            return false;
        }
        self.allocate();
        self.rbuf.resize(if self.unbuffered { 1 } else { self.size }, 0);
        self.rpos = 0;
        let n = xread(self.fd, &mut self.rbuf);
        self.rbuf.truncate(n.max(0) as usize);
        match n {
            0 => self.eof = true,
            n if n < 0 => self.failed = true,
            _ => return true,
        }
        false
    }

    pub fn getc(&mut self) -> Option<u8> {
        if !self.fill() {
            return None;
        }
        self.rpos += 1;
        Some(self.rbuf[self.rpos - 1])
    }

    /// `ungetc()` of the byte most recently returned by [`Self::getc`].
    pub fn ungetc(&mut self, c: u8) {
        if self.rpos > 0 && self.rbuf[self.rpos - 1] == c {
            self.rpos -= 1;
        } else {
            self.rbuf.insert(self.rpos, c);
        }
    }

    /// `getdelim()`: appends through `term`; false when nothing was read.
    pub fn read_until(&mut self, term: u8, out: &mut Vec<u8>) -> bool {
        let start = out.len();
        while self.fill() {
            let avail = &self.rbuf[self.rpos..];
            if let Some(i) = avail.iter().position(|&c| c == term) {
                out.extend_from_slice(&avail[..=i]);
                self.rpos += i + 1;
                return true;
            }
            out.extend_from_slice(avail);
            self.rpos = self.rbuf.len();
        }
        out.len() > start
    }

    /// `fread()`: short only at end of file or on error.
    pub fn read(&mut self, buf: &mut [u8]) -> usize {
        let mut done = 0;
        while done < buf.len() {
            // A request that is not smaller than the buffer goes past it.
            if self.rpos == self.rbuf.len() && !self.eof && self.size != 0 && buf.len() - done >= self.size {
                match xread(self.fd, &mut buf[done..]) {
                    0 => self.eof = true,
                    n if n < 0 => self.failed = true,
                    n => {
                        done += n as usize;
                        continue;
                    }
                }
                break;
            }
            if !self.fill() {
                break;
            }
            let n = (self.rbuf.len() - self.rpos).min(buf.len() - done);
            buf[done..done + n].copy_from_slice(&self.rbuf[self.rpos..self.rpos + n]);
            self.rpos += n;
            done += n;
        }
        done
    }

    /// Whether it is a terminal, unless something else was set.
    pub fn is_line_buffered(&mut self) -> bool {
        self.allocate();
        self.line_buffered
    }

    /// `fwrite()`: false if not everything was written or could be kept in the
    /// buffer, which also sets the error flag.
    fn put(&mut self, data: &[u8]) -> bool {
        // Usually it just fits.
        if !self.line_buffered {
            let mut buf = self.wbuf.get();
            if !buf.is_empty() && data.len() <= self.size - buf.len() {
                buf.extend_from_slice(data);
                return true;
            }
        }
        self.register();
        if BSD { self.write_bsd(data) } else { self.write_gnu(data) }
    }

    /// `__sfvwrite()`
    fn write_bsd(&mut self, data: &[u8]) -> bool {
        self.allocate();
        if !self.line_buffered {
            return self.put_bsd(data);
        }
        data.split_inclusive(|&c| c == b'\n').all(|line| self.put_bsd(line) && (!line.ends_with(b"\n") || self.flush()))
    }

    fn put_bsd(&mut self, mut data: &[u8]) -> bool {
        while !data.is_empty() {
            let mut buf = self.wbuf.get();
            let space = self.size - buf.len();
            if !buf.is_empty() && data.len() > space {
                // Fill the buffer and flush it.
                let (head, rest) = data.split_at(space);
                buf.extend_from_slice(head);
                drop(buf);
                if !self.flush() {
                    return false;
                }
                data = rest;
            } else if data.len() >= self.size {
                // Whole blocks go out directly.
                let blocks = if self.line_buffered { 1 } else { data.len() / self.size };
                drop(buf);
                let n = xwrite(self.fd, &data[..blocks * self.size]);
                if n <= 0 {
                    self.failed = true;
                    return false;
                }
                data = &data[n as usize..];
            } else {
                buf.extend_from_slice(data);
                break;
            }
        }
        true
    }

    /// `_IO_new_file_xsputn()`
    fn write_gnu(&mut self, data: &[u8]) -> bool {
        // There is no space before the first write.
        let mut count = self.size - self.wbuf.get().len();
        let mut must_flush = false;
        if self.line_buffered
            && count >= data.len()
            && let Some(i) = data.iter().rposition(|&c| c == b'\n')
        {
            count = i + 1;
            must_flush = true;
        }
        let (head, rest) = data.split_at(count.min(data.len()));
        self.wbuf.get().extend_from_slice(head);
        if rest.is_empty() && !must_flush {
            return true;
        }
        self.allocate();
        if !self.flush() {
            return false;
        }
        // Try to maintain alignment: write a whole number of blocks.
        let (blocks, rest) = rest.split_at(rest.len() / self.size * self.size);
        if !blocks.is_empty() && !write_in_full(self.fd, blocks) {
            self.failed = true;
            return false;
        }
        if !self.line_buffered {
            self.wbuf.get().extend_from_slice(rest);
            return true;
        }
        rest.split_inclusive(|&c| c == b'\n').all(|line| {
            self.wbuf.get().extend_from_slice(line);
            !line.ends_with(b"\n") || self.flush()
        })
    }

    /// `fwrite()`; [`Self::error`] tells whether it failed.
    pub fn write(&mut self, data: &[u8]) {
        self.put(data);
    }

    pub fn putc(&mut self, c: u8) {
        self.put(&[c]);
    }

    /// `fprintf()`; [`Self::error`] tells whether it failed.
    pub fn printf(&mut self, args: fmt::Arguments<'_>) {
        // Like vfprintf(), writes each piece on its own up to the first failure.
        let _ = fmt::write(self, args);
    }

    /// `fflush()`: false on an error, which also sets the error flag.
    pub fn flush(&mut self) -> bool {
        let mut buf = self.wbuf.get();
        let mut done = 0;
        while done < buf.len() {
            let n = xwrite(self.fd, &buf[done..]);
            if n <= 0 {
                self.failed = true;
                // BSD keeps what is left for the next try.
                let gone = if BSD { done } else { buf.len() };
                buf.drain(..gone);
                return false;
            }
            done += n as usize;
        }
        buf.clear();
        true
    }

    /// `fclose()`: false if flushing or closing fails. An earlier error only
    /// shows in [`Self::error`].
    pub fn close(mut self) -> bool {
        self.shut()
    }

    /// [`Self::close`] of a stream that others still refer to; they must not use it anymore.
    pub fn shut(&mut self) -> bool {
        let flushed = self.flush();
        let saved = errno();
        // What could not be written is lost.
        (self.owned, self.wbuf) = (false, Pending::Own(Vec::new()));
        // SAFETY: the stream owned this descriptor and forgets it here.
        let closed = unsafe { libc::close(self.fd) } == 0;
        if closed {
            set_errno(saved);
        }
        flushed && closed
    }
}

impl fmt::Write for Stream {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let ok = if s.is_ascii() {
            self.put(s.as_bytes())
        } else {
            let mut raw = Vec::with_capacity(s.len());
            push_decoded(&mut raw, s);
            self.put(&raw)
        };
        if ok { Ok(()) } else { Err(fmt::Error) }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        if self.owned {
            self.flush();
            // SAFETY: the stream owns this descriptor.
            unsafe { libc::close(self.fd) };
        }
    }
}

static STDIN: Mutex<Stream> = Mutex::new(Stream::standard(0));
static STDOUT: Mutex<Stream> = Mutex::new(Stream::standard(1));

pub fn stdin() -> MutexGuard<'static, Stream> {
    STDIN.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn stdout() -> MutexGuard<'static, Stream> {
    STDOUT.lock().unwrap_or_else(|e| e.into_inner())
}

/// Standard error for functions that write to a stream; every line is written
/// at once.
pub fn stderr() -> Stream {
    let mut stream = Stream::standard(2);
    stream.line_buffered = true;
    stream
}

pub fn flush_stdout() -> bool {
    stdout().flush()
}

pub fn puts(line: impl AsRef<[u8]>) {
    let mut out = stdout();
    out.write(line.as_ref());
    out.write(b"\n");
}

pub fn eprint_fmt(args: fmt::Arguments<'_>) {
    let mut v = Vec::new();
    crate::strbuf::addf(&mut v, args);
    let _ = write_in_full(2, &v);
}

/// `printf()` to the buffered standard output.
#[macro_export]
macro_rules! printf {
    ($($a:tt)*) => { $crate::stdio::stdout().printf(format_args!($($a)*)) };
}
/// `fprintf(stderr, ...)`.
#[macro_export]
macro_rules! eprintf {
    ($($a:tt)*) => { $crate::stdio::eprint_fmt(format_args!($($a)*)) };
}

static ATEXIT: Mutex<Vec<fn()>> = Mutex::new(Vec::new());

/// Registers a handler to run at exit, in reverse order of registration.
pub fn atexit(f: fn()) {
    ATEXIT.lock().unwrap_or_else(|e| e.into_inner()).push(f);
}

/// Writes out what is buffered. A stream that is locked is in the middle of a write.
fn flush_all() {
    if let Ok(mut out) = STDOUT.try_lock() {
        out.flush();
    }
    for (fd, buf) in OPEN.try_lock().map(|mut open| std::mem::take(&mut *open)).unwrap_or_default() {
        if let Some(buf) = buf.upgrade()
            && let Ok(buf) = buf.try_lock()
        {
            let _ = write_in_full(fd, &buf);
        }
    }
}

/// `abort()`. The one of macOS writes out what is buffered.
pub fn abort() -> ! {
    if cfg!(target_os = "macos") {
        flush_all();
    }
    std::process::abort()
}

/// Runs exit handlers, flushes the streams and terminates. Starts with
/// `common_exit()` of common-exit.c.
#[track_caller]
pub fn exit(code: i32) -> ! {
    let code = code & 0xff;
    usage::check_bug_on_exit();
    trace2::cmd_exit(Location::caller(), code);
    loop {
        // Release the lock before the call: handlers may register or exit.
        let next = ATEXIT.lock().unwrap_or_else(|e| e.into_inner()).pop();
        match next {
            Some(f) => f(),
            None => break,
        }
    }
    flush_all();
    // SAFETY: plain process termination; all Rust-side cleanup is done.
    unsafe { libc::_exit(code) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tempfile::mks_tempfile_tsm;
    use crate::wrapper::{close, open};

    /// The size of the file after each step; `None` flushes.
    fn sizes(put: fn(&mut Stream, &[u8]) -> bool, line_buffered: bool, steps: &[Option<&[u8]>]) -> Vec<i64> {
        let temp = mks_tempfile_tsm(b"stdio-XXXXXX", 0, 0o600).unwrap();
        let mut stream = Stream::standard(temp.fd());
        (stream.size, stream.line_buffered) = (16, line_buffered);
        let step = |data: &Option<&[u8]>| -> i64 {
            assert!(if let Some(data) = data { put(&mut stream, data) } else { stream.flush() });
            fstat(temp.fd()).unwrap().st_size
        };
        steps.iter().map(step).collect()
    }

    // What programs in C do on macOS with a buffer of 4096 bytes; the values for GNU are from its source.
    #[test]
    fn full_buffering() {
        let data = [b'x'; 100];
        let n = |n: usize| Some(&data[..n]);
        assert_eq!(sizes(Stream::put_bsd, false, &[n(15), n(1), n(1), None]), [0, 0, 16, 17]);
        assert_eq!(sizes(Stream::put_bsd, false, &[n(16), n(1), None]), [16, 16, 17]);
        assert_eq!(sizes(Stream::put_bsd, false, &[n(3), n(35), n(1), None]), [0, 32, 32, 39]);
        assert_eq!(sizes(Stream::put_bsd, false, &[n(100), n(12), n(1)]), [96, 96, 112]);
        assert_eq!(sizes(Stream::write_gnu, false, &[n(15), n(1), n(1), None]), [0, 0, 16, 17]);
        assert_eq!(sizes(Stream::write_gnu, false, &[n(3), n(35), n(1), None]), [0, 32, 32, 39]);
    }

    #[test]
    fn line_buffering() {
        let steps: [Option<&[u8]>; 4] = [Some(b"abc"), Some(b"de\nfg"), Some(b"h\ni\nj"), Some(b"0123456789abcdefgh")];
        assert_eq!(sizes(Stream::write_bsd, true, &steps), [0, 6, 12, 28]);
        assert_eq!(sizes(Stream::write_gnu, true, &steps), [0, 6, 12, 28]);
    }

    #[test]
    fn errors() {
        // Nothing can be written to it.
        let fd = open(b"/dev/null", libc::O_RDONLY, 0);
        let mut stream = Stream::from_fd(fd);
        stream.size = 16;
        stream.write(b"0123456789");
        assert!(!stream.error());
        stream.write(b"0123456789");
        assert!(stream.error());
        // BSD tries again, GNU has dropped the data.
        assert_eq!(stream.close(), !BSD);

        let mut stream = Stream::from_fd(open(b"/dev/null", libc::O_RDONLY, 0));
        stream.size = 16;
        stream.write(&[b'x'; 16]);
        // The earlier error does not show here.
        assert!(stream.error() && stream.close());

        let fd = open(b"/dev/null", libc::O_RDONLY, 0);
        let stream = Stream::from_fd(fd);
        close(fd);
        assert!(!stream.close());
    }

    #[test]
    fn size_of_the_buffer() {
        let mut stream = Stream::from_fd(open(b"/dev/null", libc::O_WRONLY, 0));
        assert!(!stream.is_line_buffered());
        assert_eq!(stream.size as i64, i64::from(fstat(stream.fd).unwrap().st_blksize));
        let mut stream = Stream::standard(-1);
        stream.allocate();
        assert_eq!(stream.size, BUFSZ);
    }
}
