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
use std::panic::Location;
use std::sync::{Arc, Mutex, MutexGuard, Weak};

/// Whether the C library is that of BSD rather than that of GNU.
const BSD: bool = cfg!(target_vendor = "apple");
/// `BUFSIZ`, for descriptors whose status is unknown.
const BUFSZ: usize = if BSD { 1024 } else { 8192 };

/// The part of a stream that [`flush_all`] needs. It is only locked within this
/// module, so that it is free when the process exits, whoever uses the stream.
#[derive(Debug)]
struct Pending {
    fd: i32,
    wbuf: Vec<u8>,
    failed: bool,
}

impl Pending {
    const fn new(fd: i32) -> Pending {
        Pending { fd, wbuf: Vec::new(), failed: false }
    }

    fn flush(&mut self) -> bool {
        let mut done = 0;
        while done < self.wbuf.len() {
            let n = xwrite(self.fd, &self.wbuf[done..]);
            if n <= 0 {
                self.failed = true;
                // BSD keeps what is left for the next try.
                self.wbuf.drain(..if BSD { done } else { self.wbuf.len() });
                return false;
            }
            done += n as usize;
        }
        self.wbuf.clear();
        true
    }
}

#[derive(Debug)]
enum Handle {
    Static(&'static Mutex<Pending>),
    Open(Arc<Mutex<Pending>>),
}

impl Handle {
    fn lock(&self) -> MutexGuard<'_, Pending> {
        let pending = match self {
            Handle::Static(pending) => pending,
            Handle::Open(pending) => &**pending,
        };
        pending.lock().unwrap_or_else(|e| e.into_inner())
    }
}

static IN: Mutex<Pending> = Mutex::new(Pending::new(0));
static OUT: Mutex<Pending> = Mutex::new(Pending::new(1));
static ERR: Mutex<Pending> = Mutex::new(Pending::new(2));

/// The streams that own a descriptor, in the order of the C library. BSD has a
/// table in which a new stream takes the first free place; GNU has a list.
static OPEN: Mutex<Vec<Weak<Mutex<Pending>>>> = Mutex::new(Vec::new());

/// The subset of C's `FILE` that Git uses. Closes its descriptor on drop.
#[derive(Debug)]
pub struct Stream {
    fd: i32,
    pending: Handle,
    rbuf: Vec<u8>,
    rpos: usize,
    /// The size of the buffers, 0 before the first use.
    size: usize,
    line_buffered: bool,
    eof: bool,
    owned: bool,
    unbuffered: bool,
}

impl Stream {
    /// `fdopen()`: takes ownership of `fd`.
    pub fn from_fd(fd: i32) -> Stream {
        let pending = Arc::new(Mutex::new(Pending::new(fd)));
        register(&mut OPEN.lock().unwrap_or_else(|e| e.into_inner()), &pending, BSD);
        let mut stream = Stream::standard(fd, Handle::Open(pending));
        stream.owned = true;
        stream
    }

    const fn standard(fd: i32, pending: Handle) -> Stream {
        Stream {
            fd,
            pending,
            rbuf: Vec::new(),
            rpos: 0,
            size: 0,
            line_buffered: false,
            eof: false,
            owned: false,
            unbuffered: false,
        }
    }

    /// `fseek()` of a stream that has only been read. Returns the position from the
    /// start.
    pub fn seek(&mut self, offset: i64, whence: i32) -> Option<i64> {
        self.rbuf.clear();
        (self.rpos, self.eof) = (0, false);
        // SAFETY: lseek has no memory effects.
        let pos = unsafe { libc::lseek(self.fd, offset, whence) };
        (pos >= 0).then_some(pos)
    }

    pub fn fd(&self) -> i32 {
        self.fd
    }

    /// `setbuf(fp, NULL)` for reading: never takes more than was asked for.
    pub fn set_unbuffered(&mut self) {
        self.unbuffered = true;
    }

    pub fn error(&self) -> bool {
        self.pending.lock().failed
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
            n if n < 0 => self.pending.lock().failed = true,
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
        self.allocate();
        let size = if self.unbuffered { 1 } else { self.size };
        let mut done = 0;
        while done < buf.len() {
            // A request that is not smaller than the buffer goes past it. GNU keeps
            // to whole blocks, and here it tries again after the end of the file.
            let wanted = buf.len() - done;
            if self.rpos == self.rbuf.len() && wanted >= size && !(BSD && self.eof) {
                let len = if BSD || size < 128 { wanted } else { wanted - wanted % size };
                match xread(self.fd, &mut buf[done..done + len]) {
                    0 => self.eof = true,
                    n if n < 0 => self.pending.lock().failed = true,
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
            let wbuf = &mut self.pending.lock().wbuf;
            if !wbuf.is_empty() && data.len() <= self.size - wbuf.len() {
                wbuf.extend_from_slice(data);
                return true;
            }
        }
        // Nothing does not make the buffer, on which the way of the next write depends.
        data.is_empty() || if BSD { self.write_bsd(data) } else { self.write_gnu(data) }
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
        let mut pending = self.pending.lock();
        while !data.is_empty() {
            let space = self.size - pending.wbuf.len();
            if !pending.wbuf.is_empty() && data.len() > space {
                // Fill the buffer and flush it.
                let (head, rest) = data.split_at(space);
                pending.wbuf.extend_from_slice(head);
                if !pending.flush() {
                    return false;
                }
                data = rest;
            } else if data.len() >= self.size {
                // Whole blocks go out directly.
                let blocks = if self.line_buffered { 1 } else { data.len() / self.size };
                let n = xwrite(self.fd, &data[..blocks * self.size]);
                if n <= 0 {
                    pending.failed = true;
                    return false;
                }
                data = &data[n as usize..];
            } else {
                pending.wbuf.extend_from_slice(data);
                break;
            }
        }
        true
    }

    /// `_IO_new_file_xsputn()`
    fn write_gnu(&mut self, data: &[u8]) -> bool {
        // There is no space before the first write.
        let mut count = self.size - self.pending.lock().wbuf.len();
        self.allocate();
        let mut pending = self.pending.lock();
        let mut must_flush = false;
        if self.line_buffered
            && count >= data.len()
            && let Some(i) = data.iter().rposition(|&c| c == b'\n')
        {
            count = i + 1;
            must_flush = true;
        }
        let (head, rest) = data.split_at(count.min(data.len()));
        pending.wbuf.extend_from_slice(head);
        if rest.is_empty() && !must_flush {
            return true;
        }
        if !pending.flush() {
            return false;
        }
        // Try to maintain alignment: write a whole number of blocks.
        let (blocks, rest) = rest.split_at(rest.len() / self.size * self.size);
        if !blocks.is_empty() && !write_in_full(self.fd, blocks) {
            pending.failed = true;
            return false;
        }
        if !self.line_buffered {
            pending.wbuf.extend_from_slice(rest);
            return true;
        }
        rest.split_inclusive(|&c| c == b'\n').all(|line| {
            pending.wbuf.extend_from_slice(line);
            !line.ends_with(b"\n") || pending.flush()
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
        self.pending.lock().flush()
    }

    /// `fclose()`: false if flushing or closing fails. An earlier error only
    /// shows in [`Self::error`].
    pub fn close(mut self) -> bool {
        self.close_shared()
    }

    /// `fclose()` of a stream that others still refer to. What could not be
    /// written is lost, instead of being tried again when it is dropped.
    pub fn close_shared(&mut self) -> bool {
        let mut pending = self.pending.lock();
        let flushed = pending.flush();
        let saved = errno();
        pending.wbuf.clear();
        pending.fd = -1;
        drop(pending);
        self.owned = false;
        // SAFETY: the stream owned this descriptor and forgets it here.
        let closed = unsafe { libc::close(std::mem::replace(&mut self.fd, -1)) } == 0;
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
            self.close_shared();
        }
    }
}

static STDIN: Mutex<Stream> = Mutex::new(Stream::standard(0, Handle::Static(&IN)));
static STDOUT: Mutex<Stream> = Mutex::new(Stream::standard(1, Handle::Static(&OUT)));
/// Only has a buffer after [`buffer_lines_of_stderr`].
static STDERR: Mutex<Stream> = Mutex::new(Stream::standard(2, Handle::Static(&ERR)));

pub fn stdin() -> MutexGuard<'static, Stream> {
    STDIN.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn stdout() -> MutexGuard<'static, Stream> {
    STDOUT.lock().unwrap_or_else(|e| e.into_inner())
}

/// Standard error for functions that write to a stream; every line is written
/// at once.
pub fn stderr() -> Stream {
    let mut stream = Stream::standard(2, Handle::Open(Arc::new(Mutex::new(Pending::new(2)))));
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
    eprint_bytes(&v);
}

/// `fprintf_ln(stderr, ...)`: standard error has no buffer, so the end of the line is a write of its
/// own. A server passes on what it reads at a time, which makes that visible to its client.
pub fn eprint_fmt_ln(args: fmt::Arguments<'_>) {
    eprint_fmt(args);
    eprint_bytes(b"\n");
}

fn eprint_bytes(text: &[u8]) {
    let mut stream = STDERR.lock().unwrap_or_else(|e| e.into_inner());
    if stream.line_buffered {
        stream.write(text);
    } else {
        let _ = write_in_full(2, text);
    }
}

/// `setvbuf(stderr, NULL, _IOLBF, BUFSIZ)`: from now on, what [`eprintf`](crate::eprintf) and
/// [`eprintf_ln`](crate::eprintf_ln) print is written by lines.
pub fn buffer_lines_of_stderr() {
    let mut stream = STDERR.lock().unwrap_or_else(|e| e.into_inner());
    stream.line_buffered = true;
    if BSD {
        // GNU only takes a size together with a buffer.
        stream.size = BUFSZ;
    }
}

/// `fflush(stderr)`, which reports and the progress need, as the reports go past the buffer.
pub fn flush_stderr() {
    ERR.lock().unwrap_or_else(|e| e.into_inner()).flush();
}

/// `printf()` to the buffered standard output.
#[macro_export]
macro_rules! printf {
    ($($a:tt)*) => { $crate::stdio::stdout().printf($crate::fmt!($($a)*)) };
}
/// `fprintf(stderr, ...)`.
#[macro_export]
macro_rules! eprintf {
    ($($a:tt)*) => { $crate::stdio::eprint_fmt($crate::fmt!($($a)*)) };
}
/// `fprintf_ln(stderr, ...)`, see [`eprint_fmt_ln`](crate::stdio::eprint_fmt_ln).
#[macro_export]
macro_rules! eprintf_ln {
    ($($a:tt)*) => { $crate::stdio::eprint_fmt_ln($crate::fmt!($($a)*)) };
}

static ATEXIT: Mutex<Vec<fn()>> = Mutex::new(Vec::new());

fn register(open: &mut Vec<Weak<Mutex<Pending>>>, pending: &Arc<Mutex<Pending>>, bsd: bool) {
    let pending = Arc::downgrade(pending);
    match open.iter().position(|other| other.strong_count() == 0) {
        Some(free) if bsd => open[free] = pending,
        _ => {
            open.retain(|other| other.strong_count() != 0);
            open.push(pending);
        }
    }
}

fn open_streams() -> Vec<Arc<Mutex<Pending>>> {
    OPEN.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(Weak::upgrade).collect()
}

/// `fflush(NULL)`
pub fn flush_all() {
    // A lock can only be held by another thread that is writing.
    let flush = |pending: &Mutex<Pending>| _ = pending.try_lock().map(|mut pending| pending.flush());
    let open = open_streams();
    if BSD {
        flush(&OUT);
        flush(&ERR);
        open.iter().for_each(|pending| flush(pending));
    } else {
        // From the newest to the oldest
        open.iter().rev().for_each(|pending| flush(pending));
        flush(&ERR);
        flush(&OUT);
    }
}

/// For the exit handler that closes the descriptor of a stream: another file may get its number.
pub fn abandon(fd: i32) {
    for pending in open_streams() {
        if let Ok(mut pending) = pending.try_lock()
            && pending.fd == fd
        {
            pending.fd = -1;
            pending.wbuf.clear();
        }
    }
}

/// Registers a handler to run at exit, in reverse order of registration.
pub fn atexit(f: fn()) {
    ATEXIT.lock().unwrap_or_else(|e| e.into_inner()).push(f);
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
        let mut stream = Stream::standard(temp.fd(), Handle::Open(Arc::new(Mutex::new(Pending::new(temp.fd())))));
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
        stream.write(&[b'x'; 32]);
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
        let mut stream = Stream::standard(-1, Handle::Static(&IN));
        stream.allocate();
        assert_eq!(stream.size, BUFSZ);
    }

    #[test]
    fn all_streams() {
        let temp = mks_tempfile_tsm(b"stdio-XXXXXX", 0, 0o600).unwrap();
        let size = || fstat(temp.fd()).unwrap().st_size;
        // SAFETY: dup has no memory effects.
        let mut stream = Stream::from_fd(unsafe { libc::dup(temp.fd()) });
        stream.write(b"12345");
        let busy = &mut stream;
        flush_all();
        assert_eq!(size(), 5);
        busy.write(b"6");
        assert!(busy.close_shared());
        assert_eq!(size(), 6);

        // SAFETY: as above
        let mut stream = Stream::from_fd(unsafe { libc::dup(temp.fd()) });
        stream.write(b"7");
        abandon(stream.fd());
        assert!(stream.close());
        assert_eq!(size(), 6);
    }

    // The order in which programs in C write on macOS; that of GNU is from its source.
    #[test]
    fn order_at_exit() {
        for (bsd, order) in [(true, [0, 3, 2, 1, 4, 5]), (false, [0, 2, 4, 3, 1, 5])] {
            let new = |name| Arc::new(Mutex::new(Pending::new(name)));
            let mut open = Vec::new();
            let mut streams: Vec<_> = (0..5).map(new).collect();
            streams.iter().for_each(|stream| register(&mut open, stream, bsd));
            for closed in [1, 3] {
                streams[closed] = new(-1);
            }
            for name in [3, 1, 5] {
                let stream = new(name);
                register(&mut open, &stream, bsd);
                streams.push(stream);
            }
            assert_eq!(open.iter().map(|p| p.upgrade().unwrap().lock().unwrap().fd).collect::<Vec<_>>(), order);
        }
    }

    #[test]
    fn close_shared_only_tries_once() {
        // Nothing can be written to it.
        let mut stream = Stream::from_fd(open(b"/dev/null", libc::O_RDONLY, 0));
        stream.write(b"lost");
        assert!(!stream.close_shared());
        assert!(stream.pending.lock().wbuf.is_empty() && stream.fd == -1 && stream.flush());
    }

    #[test]
    fn close_after_a_failed_flush() {
        let mut fds = [0; 2];
        // SAFETY: there is space for two descriptors; the first is closed only here.
        unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_IGN);
            assert_eq!(libc::pipe(fds.as_mut_ptr()), 0);
            libc::close(fds[0]);
        }
        let mut stream = Stream::from_fd(fds[1]);
        stream.write(b"nobody reads this\n");
        assert!(!stream.flush() && errno() == libc::EPIPE && stream.error());
        assert_eq!(stream.close(), !BSD);
    }
}
