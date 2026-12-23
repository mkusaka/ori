//! Buffered streams with C stdio semantics, plus `exit()`/`atexit()`.
//!
//! Upstream relies on stdio details (full buffering unless a terminal, sticky
//! error flags, flushing at exit), so they are modelled explicitly here.

use crate::usage::{errno, set_errno};
use crate::wrapper::{write_in_full, xread};
use crate::{trace2, usage};
use std::fmt;
use std::panic::Location;
use std::sync::{Mutex, MutexGuard};

const BUFSZ: usize = 8192;

/// The subset of C's `FILE` that Git uses. Closes its descriptor on drop.
#[derive(Debug)]
pub struct Stream {
    fd: i32,
    rbuf: Vec<u8>,
    rpos: usize,
    wbuf: Vec<u8>,
    line_buffered: Option<bool>,
    eof: bool,
    /// `errno` of the first failure, or 0.
    err: i32,
    owned: bool,
    unbuffered: bool,
}

impl Stream {
    /// `fdopen()`: takes ownership of `fd`.
    pub const fn from_fd(fd: i32) -> Stream {
        Stream {
            fd,
            rbuf: Vec::new(),
            rpos: 0,
            wbuf: Vec::new(),
            line_buffered: Some(false),
            eof: false,
            err: 0,
            owned: true,
            unbuffered: false,
        }
    }

    const fn standard(fd: i32) -> Stream {
        Stream {
            fd,
            rbuf: Vec::new(),
            rpos: 0,
            wbuf: Vec::new(),
            line_buffered: None,
            eof: false,
            err: 0,
            owned: false,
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
        self.err != 0
    }

    pub fn eof(&self) -> bool {
        self.eof
    }

    fn fill(&mut self) -> bool {
        if self.rpos < self.rbuf.len() {
            return true;
        }
        if self.eof {
            return false;
        }
        self.rbuf.resize(if self.unbuffered { 1 } else { BUFSZ }, 0);
        self.rpos = 0;
        let n = xread(self.fd, &mut self.rbuf);
        self.rbuf.truncate(n.max(0) as usize);
        match n {
            0 => self.eof = true,
            n if n < 0 => self.err = errno(),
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
        while done < buf.len() && self.fill() {
            let n = (self.rbuf.len() - self.rpos).min(buf.len() - done);
            buf[done..done + n].copy_from_slice(&self.rbuf[self.rpos..self.rpos + n]);
            self.rpos += n;
            done += n;
        }
        done
    }

    /// Whether it is a terminal, unless something else was set.
    pub fn is_line_buffered(&mut self) -> bool {
        let fd = self.fd;
        *self.line_buffered.get_or_insert_with(|| {
            let saved = errno();
            // SAFETY: isatty only inspects the descriptor.
            let tty = unsafe { libc::isatty(fd) } == 1;
            set_errno(saved);
            tty
        })
    }

    pub fn write(&mut self, mut data: &[u8]) {
        if self.is_line_buffered() && data.contains(&b'\n') {
            self.wbuf.extend_from_slice(data);
            self.flush();
            return;
        }
        if self.wbuf.len() + data.len() >= BUFSZ {
            // Only whole blocks go out: writes that end within a page are slow.
            if !self.wbuf.is_empty() {
                let (head, rest) = data.split_at(BUFSZ - self.wbuf.len());
                self.wbuf.extend_from_slice(head);
                self.flush();
                data = rest;
            }
            let (blocks, rest) = data.split_at(data.len() / BUFSZ * BUFSZ);
            if !blocks.is_empty() {
                self.write_out(blocks);
            }
            data = rest;
        }
        self.wbuf.extend_from_slice(data);
    }

    pub fn putc(&mut self, c: u8) {
        self.write(&[c]);
    }

    pub fn printf(&mut self, args: fmt::Arguments<'_>) {
        let start = self.wbuf.len();
        crate::strbuf::addf(&mut self.wbuf, args);
        if self.wbuf.len() >= BUFSZ || self.is_line_buffered() {
            let new = self.wbuf.split_off(start);
            self.write(&new);
        }
    }

    fn write_out(&mut self, data: &[u8]) -> bool {
        let ok = write_in_full(self.fd, data);
        if !ok && self.err == 0 {
            self.err = errno();
        }
        ok
    }

    /// `fflush()`: returns false on error, which also sticks to the stream.
    pub fn flush(&mut self) -> bool {
        if self.wbuf.is_empty() {
            return true;
        }
        let mut data = std::mem::take(&mut self.wbuf);
        let ok = self.write_out(&data);
        data.clear();
        self.wbuf = data;
        ok
    }

    /// `fclose()`: false if flushing or closing failed. After a write that failed, macOS keeps
    /// the data and fails again here, while glibc has dropped it, and only `error()` tells.
    pub fn close(mut self) -> bool {
        let pending = if cfg!(target_os = "macos") { self.err } else { 0 };
        let flushed = self.flush();
        let saved = errno();
        self.owned = false;
        // SAFETY: the stream owned this descriptor and forgets it here.
        let closed = unsafe { libc::close(self.fd) } == 0;
        if !flushed {
            set_errno(saved);
        } else if closed && pending != 0 {
            set_errno(pending);
        }
        flushed && closed && pending == 0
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
    stream.line_buffered = Some(true);
    stream
}

pub fn flush_stdout() -> bool {
    stdout().flush()
}

/// Forgets unwritten output; a forked child must not repeat it.
pub fn discard_stdout() {
    stdout().wbuf.clear();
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

/// `abort()`. The one of macOS writes out what is buffered.
pub fn abort() -> ! {
    if cfg!(target_os = "macos")
        && let Ok(mut out) = STDOUT.try_lock()
    {
        out.flush();
    }
    std::process::abort()
}

/// Runs exit handlers, flushes standard output and terminates. Starts with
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
    if let Ok(mut out) = STDOUT.try_lock() {
        out.flush();
    }
    // SAFETY: plain process termination; all Rust-side cleanup is done.
    unsafe { libc::_exit(code) }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        // As a program in C does with the library of the system.
        assert_eq!(stream.close(), !cfg!(target_os = "macos"));
    }
}
