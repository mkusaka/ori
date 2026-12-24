//! `Stream` against the streams of the C library of this system: the same
//! operations on equal descriptors, comparing after each one what arrived, and
//! the order of all writes of a process up to its end.

use gitcore::progress::start_progress;
use gitcore::repository::the_repository;
use gitcore::stdio::{self, Stream};
use gitcore::usage::{errno, set_errno};
use std::ffi::{CString, c_int};
use std::os::fd::FromRawFd;
use std::os::unix::ffi::OsStrExt;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;

/// What both kinds of streams can do.
trait File {
    fn write(&mut self, data: &[u8]);
    fn putc(&mut self, c: u8);
    fn printf(&mut self, text: &str, short: &str);
    fn flush(&mut self) -> bool;
    fn getc(&mut self) -> Option<u8>;
    fn ungetc(&mut self, c: u8);
    fn read(&mut self, buf: &mut [u8]) -> usize;
    fn line(&mut self) -> Option<Vec<u8>>;
    fn error(&self) -> bool;
    fn eof(&self) -> bool;
    fn close(self: Box<Self>) -> bool;
}

impl File for Stream {
    fn write(&mut self, data: &[u8]) {
        Stream::write(self, data);
    }
    fn putc(&mut self, c: u8) {
        Stream::putc(self, c);
    }
    fn printf(&mut self, text: &str, short: &str) {
        Stream::printf(self, format_args!("text that is always the same: {text}, {short} and\n{}{short}\n", 12345));
    }
    fn flush(&mut self) -> bool {
        Stream::flush(self)
    }
    fn getc(&mut self) -> Option<u8> {
        Stream::getc(self)
    }
    fn ungetc(&mut self, c: u8) {
        Stream::ungetc(self, c);
    }
    fn read(&mut self, buf: &mut [u8]) -> usize {
        Stream::read(self, buf)
    }
    fn line(&mut self) -> Option<Vec<u8>> {
        let mut line = Vec::new();
        self.read_until(b'\n', &mut line).then_some(line)
    }
    fn error(&self) -> bool {
        Stream::error(self)
    }
    fn eof(&self) -> bool {
        Stream::eof(self)
    }
    fn close(self: Box<Self>) -> bool {
        Stream::close(*self)
    }
}

/// `FILE *`, open until `close()`.
struct Native(*mut libc::FILE);

unsafe extern "C" {
    fn getdelim(line: *mut *mut libc::c_char, size: *mut usize, term: c_int, file: *mut libc::FILE) -> isize;
}

// For all of them: the stream is open, and the buffers have the length that is given.
#[allow(clippy::undocumented_unsafe_blocks)]
impl File for Native {
    fn write(&mut self, data: &[u8]) {
        unsafe { libc::fwrite(data.as_ptr().cast(), 1, data.len(), self.0) };
    }
    fn putc(&mut self, c: u8) {
        unsafe { libc::fputc(c.into(), self.0) };
    }
    fn printf(&mut self, text: &str, short: &str) {
        let (text, short) = (CString::new(text).unwrap(), CString::new(short).unwrap());
        let format = c"text that is always the same: %s, %s and\n%d%s\n";
        unsafe {
            libc::fprintf(self.0, format.as_ptr(), text.as_ptr(), short.as_ptr(), 12345 as c_int, short.as_ptr())
        };
    }
    fn flush(&mut self) -> bool {
        unsafe { libc::fflush(self.0) == 0 }
    }
    fn getc(&mut self) -> Option<u8> {
        u8::try_from(unsafe { libc::fgetc(self.0) }).ok()
    }
    fn ungetc(&mut self, c: u8) {
        unsafe { libc::ungetc(c.into(), self.0) };
    }
    fn read(&mut self, buf: &mut [u8]) -> usize {
        unsafe { libc::fread(buf.as_mut_ptr().cast(), 1, buf.len(), self.0) }
    }
    fn line(&mut self) -> Option<Vec<u8>> {
        let (mut line, mut size) = (std::ptr::null_mut(), 0);
        unsafe {
            let n = getdelim(&mut line, &mut size, b'\n'.into(), self.0);
            let found = (n >= 0).then(|| std::slice::from_raw_parts(line.cast::<u8>(), n as usize).to_vec());
            libc::free(line.cast());
            found
        }
    }
    fn error(&self) -> bool {
        unsafe { libc::ferror(self.0) != 0 }
    }
    fn eof(&self) -> bool {
        unsafe { libc::feof(self.0) != 0 }
    }
    fn close(self: Box<Self>) -> bool {
        unsafe { libc::fclose(self.0) == 0 }
    }
}

fn open(fd: i32, native: bool, mode: &std::ffi::CStr) -> Box<dyn File> {
    if !native {
        return Box::new(Stream::from_fd(fd));
    }
    // SAFETY: the descriptor is open, and the stream becomes its owner.
    let file = unsafe { libc::fdopen(fd, mode.as_ptr()) };
    assert!(!file.is_null());
    Box::new(Native(file))
}

/// xorshift
struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % n
    }

    /// Lengths near the borders of blocks, or small ones.
    fn length(&mut self, block: usize) -> usize {
        match self.below(3) {
            0 => self.below(40),
            1 => self.below(block),
            _ => ((1 + self.below(4)) * block + self.below(5)).saturating_sub(2),
        }
    }
}

#[derive(Debug, Clone)]
enum Op {
    Write(Vec<u8>),
    Putc(u8),
    Flush,
    /// Makes writes possible that failed so far.
    Repair,
    Getc,
    Ungetc,
    Read(usize),
    Line,
    /// Another program appends to the file.
    Grow(usize),
}

fn text(random: &mut Random, len: usize, lines: usize) -> Vec<u8> {
    (0..len).map(|_| if random.below(lines) == 0 { b'\n' } else { b'a' + random.below(26) as u8 }).collect()
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    File,
    /// Keeps the limits of each write.
    Datagrams,
    Terminal,
    ClosedPipe,
    /// Has space for so many bytes, until it is repaired.
    Limited(u64),
    #[cfg(target_os = "linux")]
    Full,
    ReadOnly,
    ClosedDescriptor,
}

fn cvt(ret: c_int) -> c_int {
    assert!(ret >= 0, "{}", std::io::Error::last_os_error());
    ret
}

fn temporary() -> c_int {
    let mut name = std::env::temp_dir().join("ori-stdio-XXXXXX").as_os_str().as_bytes().to_vec();
    name.push(0);
    // SAFETY: the name ends with a NUL and is changed in place.
    unsafe {
        let fd = cvt(libc::mkstemp(name.as_mut_ptr().cast()));
        cvt(libc::unlink(name.as_ptr().cast()));
        fd
    }
}

fn limit(bytes: Option<u64>) {
    // SAFETY: only this structure is read and written.
    unsafe {
        let mut limit = std::mem::zeroed();
        cvt(libc::getrlimit(libc::RLIMIT_FSIZE, &mut limit));
        limit.rlim_cur = bytes.map_or(limit.rlim_max, |n| n as libc::rlim_t);
        cvt(libc::setrlimit(libc::RLIMIT_FSIZE, &limit));
    }
}

/// A descriptor to write to, and one to see what arrives.
fn target(kind: Kind) -> (c_int, c_int, mpsc::Receiver<Vec<u8>>) {
    let mut fds = [-1; 2];
    // SAFETY: the calls get valid pointers, and only descriptors made here are used.
    unsafe {
        match kind {
            Kind::File | Kind::Limited(_) => {
                let fd = temporary();
                fds = [fd, cvt(libc::dup(fd))];
            }
            Kind::Datagrams => {
                cvt(libc::socketpair(libc::AF_UNIX, libc::SOCK_DGRAM, 0, fds.as_mut_ptr()));
                for (fd, option) in [(fds[0], libc::SO_SNDBUF), (fds[1], libc::SO_RCVBUF)] {
                    let size: c_int = 200_000;
                    cvt(libc::setsockopt(fd, libc::SOL_SOCKET, option, (&raw const size).cast(), 4));
                }
            }
            Kind::Terminal => {
                use std::ptr::null_mut as null;
                cvt(libc::openpty(&mut fds[1], &mut fds[0], null(), null(), null()));
                let mut mode = std::mem::zeroed();
                cvt(libc::tcgetattr(fds[0], &mut mode));
                libc::cfmakeraw(&mut mode);
                cvt(libc::tcsetattr(fds[0], libc::TCSANOW, &mode));
            }
            Kind::ClosedPipe => {
                cvt(libc::pipe(fds.as_mut_ptr()));
                libc::close(fds[0]);
                fds = [fds[1], -1];
            }
            #[cfg(target_os = "linux")]
            Kind::Full => fds[0] = cvt(libc::open(c"/dev/full".as_ptr(), libc::O_WRONLY)),
            Kind::ReadOnly | Kind::ClosedDescriptor => fds[0] = temporary(),
        }
    }
    let (sender, receiver) = mpsc::channel();
    if kind == Kind::Terminal {
        // It holds little, so that a write may have to wait for the reader.
        thread::spawn(move || {
            let mut buf = [0; 4096];
            loop {
                // SAFETY: the buffer has the length that is given.
                let n = unsafe { libc::read(fds[1], buf.as_mut_ptr().cast(), buf.len()) };
                if n <= 0 || sender.send(buf[..n as usize].to_vec()).is_err() {
                    break;
                }
            }
            // SAFETY: this thread has the last use of it.
            unsafe { libc::close(fds[1]) };
        });
    }
    (fds[0], fds[1], receiver)
}

/// What arrived since the last call.
fn arrived(kind: Kind, slave: c_int, fd: c_int, terminal: &mpsc::Receiver<Vec<u8>>, from: &mut i64) -> Vec<Vec<u8>> {
    let mut buf = vec![0; 200_000];
    let mut found = Vec::new();
    // SAFETY: the buffer has the length that is given.
    unsafe {
        match kind {
            Kind::File | Kind::Limited(_) => {
                let n = libc::pread(fd, buf.as_mut_ptr().cast(), buf.len(), *from as libc::off_t);
                assert!(n >= 0);
                *from += n as i64;
                found.push(buf[..n as usize].to_vec());
            }
            Kind::Datagrams => loop {
                let n = libc::recv(fd, buf.as_mut_ptr().cast(), buf.len(), libc::MSG_DONTWAIT);
                if n < 0 {
                    break;
                }
                found.push(buf[..n as usize].to_vec());
            },
            Kind::Terminal => {
                // Its data takes a while; the mark comes last.
                assert_eq!(libc::write(slave, c"\x01".as_ptr().cast(), 1), 1);
                let mut data = Vec::new();
                while data.last() != Some(&1) {
                    data.extend(terminal.recv().unwrap());
                }
                found.push(data);
            }
            _ => {}
        }
    }
    found
}

/// The results of each step.
fn write(kind: Kind, ops: &[Op], native: bool) -> Vec<String> {
    let (fd, other, terminal) = target(kind);
    // SAFETY: only descriptors made here are used.
    let slave = unsafe { libc::dup(fd) };
    let mut file = open(fd, native, c"w");
    let (mut log, mut from) = (Vec::new(), 0);
    if let Kind::Limited(bytes) = kind {
        limit(Some(bytes));
    }
    // SAFETY: the stream finds another descriptor or none, which is wanted; fdopen() would refuse them.
    unsafe {
        if kind == Kind::ReadOnly {
            let null = cvt(libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY));
            cvt(libc::dup2(null, fd));
            libc::close(null);
        } else if kind == Kind::ClosedDescriptor {
            libc::close(fd);
        }
    }
    let mut see = |what: String| {
        let data = arrived(kind, slave, other, &terminal, &mut from);
        let sizes: Vec<_> = data.iter().map(Vec::len).collect();
        log.push(format!("{what} {sizes:?} {:?}", String::from_utf8_lossy(&data.concat())));
    };
    for op in ops {
        let before = file.error();
        set_errno(0);
        let ok = match op {
            Op::Write(data) => {
                file.write(data);
                true
            }
            Op::Putc(c) => {
                file.putc(*c);
                true
            }
            Op::Flush => file.flush(),
            Op::Repair => {
                limit(None);
                true
            }
            _ => unreachable!(),
        };
        let number = if !ok || file.error() && !before { errno() } else { 0 };
        see(format!("{ok} error {} errno {number}", file.error()));
    }
    set_errno(0);
    let closed = file.close();
    let number = if closed { 0 } else { errno() };
    see(format!("closed {closed} errno {number}"));
    limit(None);
    // SAFETY: as above.
    unsafe {
        libc::close(slave);
        if kind != Kind::Terminal {
            libc::close(other);
        }
    }
    log
}

/// The first difference
fn compare(what: &str, ops: &[Op], ours: &[String], native: &[String]) -> Option<String> {
    (0..native.len()).find(|&i| ours[i] != native[i]).map(|i| {
        let short = |s: &str| s.chars().take(300).collect::<String>();
        let ops: Vec<_> = ops[..ops.len().min(i + 1)]
            .iter()
            .map(|op| match op {
                Op::Write(data) => {
                    format!("Write({}, last newline {:?})", data.len(), data.iter().rposition(|&c| c == b'\n'))
                }
                op => format!("{op:?}"),
            })
            .collect();
        format!("{what}, step {i} after {ops:?}:\n ours   {:?}\n native {:?}", short(&ours[i]), short(&native[i]))
    })
}

/// Shows them all: the system on which they appear may not be at hand.
fn no_differences(found: &[String]) {
    assert!(found.is_empty(), "{} differences:\n{}", found.len(), found.join("\n"));
}

#[test]
fn writing() {
    // SAFETY: the process ignores these signals from now on.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
        libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
    }
    let mut found = Vec::new();
    for seed in 1..=300 {
        let mut kinds =
            vec![Kind::File, Kind::Datagrams, Kind::Terminal, Kind::ClosedPipe, Kind::ReadOnly, Kind::ClosedDescriptor];
        #[cfg(target_os = "linux")]
        kinds.push(Kind::Full);
        let mut random = Random(0x9E37_79B9_7F4A_7C15 ^ seed << 20);
        kinds.push(Kind::Limited(random.below(30_000) as u64));
        for kind in kinds {
            let block = if kind == Kind::Terminal && cfg!(target_os = "linux") { 1024 } else { 4096 };
            let mut ops: Vec<_> = (0..12)
                .map(|_| match random.below(8) {
                    0 => Op::Putc(if random.below(4) == 0 { b'\n' } else { b'x' }),
                    1 => Op::Flush,
                    2 => Op::Write(Vec::new()),
                    _ => {
                        let (len, lines) = (random.length(block), [2, 50, 100_000][random.below(3)]);
                        Op::Write(text(&mut random, len, lines))
                    }
                })
                .collect();
            if matches!(kind, Kind::Limited(_)) {
                ops.insert(random.below(ops.len()), Op::Repair);
            }
            let what = format!("{kind:?}, seed {seed}");
            found.extend(compare(&what, &ops, &write(kind, &ops, false), &write(kind, &ops, true)));
        }
    }
    no_differences(&found);
}

/// After each step: the sizes of the writes, and all that must be equal.
fn print(kind: Kind, before: usize, text: &str, times: usize, native: bool) -> Vec<(Vec<usize>, String)> {
    let (fd, other, terminal) = target(kind);
    let mut file = open(fd, native, c"w");
    let (mut log, mut from) = (Vec::new(), 0);
    if let Kind::Limited(bytes) = kind {
        limit(Some(bytes));
    }
    for step in 0..times + 2 {
        let failed = file.error();
        set_errno(0);
        let ok = match step {
            0 => {
                file.write(&vec![b'b'; before]);
                true
            }
            step if step <= times => {
                file.printf(text, "short");
                true
            }
            _ => file.flush(),
        };
        let number = if !ok || file.error() && !failed { errno() } else { 0 };
        let data = arrived(kind, -1, other, &terminal, &mut from);
        let sizes = data.iter().map(Vec::len).filter(|&n| n != 0).collect();
        let text = String::from_utf8(data.concat()).unwrap();
        log.push((sizes, format!("{ok} error {} errno {number} {} bytes {text}", file.error(), text.len())));
    }
    set_errno(0);
    let closed = file.close();
    log.push((Vec::new(), format!("closed {closed} errno {}", if closed { 0 } else { errno() })));
    limit(None);
    // SAFETY: it was made here.
    unsafe { libc::close(other) };
    log
}

/// The number and the size of the writes of `fprintf()` may differ from those of C, see
/// docs/known-differences.md, and are only shown. What has arrived after each step must be equal, and the errors.
#[test]
fn printing() {
    // SAFETY: the process ignores these signals from now on.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
        libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
    }
    let mut kinds = vec![Kind::File, Kind::Datagrams, Kind::ClosedPipe];
    #[cfg(target_os = "linux")]
    kinds.push(Kind::Full);
    kinds.extend([0, 1, 100, 4095, 4096, 4097, 5000, 8192, 10_000, 12_288].map(Kind::Limited));
    let (mut found, mut sizes, mut cases) = (Vec::new(), Vec::new(), 0);
    for kind in kinds {
        for before in [0, 1, 100, 4000, 4060, 4090, 4095, 4096, 5000] {
            for (len, times) in
                [(0, 200), (5, 1), (64, 3), (100, 60), (128, 3), (4000, 3), (4096, 2), (5000, 2), (20_000, 2)]
            {
                let text = "t".repeat(len);
                let (ours, native) =
                    (print(kind, before, &text, times, false), print(kind, before, &text, times, true));
                let what = format!("{kind:?}, {before} bytes and {times} times a text of {len}");
                cases += 1;
                if let Some(i) = (0..native.len()).find(|&i| ours[i].1 != native[i].1) {
                    let short = |s: &str| s.chars().take(60).collect::<String>();
                    let (ours, native) = (short(&ours[i].1), short(&native[i].1));
                    found.push(format!("{what}, step {i}:\n ours   {ours:?}\n native {native:?}"));
                } else if kind == Kind::Datagrams && ours != native {
                    let all =
                        |log: &[(Vec<usize>, String)]| log.iter().flat_map(|step| step.0.clone()).collect::<Vec<_>>();
                    sizes.push(format!("{what}: ours {:?}, native {:?}", all(&ours), all(&native)));
                }
            }
        }
    }
    println!("{cases} cases, {} of which only differ in the sizes of the writes\n{}", sizes.len(), sizes.join("\n"));
    no_differences(&found);
}

/// The results of each step, and how far the file was read.
fn read(content: &[u8], ops: &[Op], native: bool) -> Vec<String> {
    let fd = temporary();
    let append = |data: &[u8]| {
        // SAFETY: the data has the length that is given.
        unsafe {
            let end = libc::lseek(fd, 0, libc::SEEK_CUR);
            let size = libc::lseek(fd, 0, libc::SEEK_END);
            assert_eq!(libc::pwrite(fd, data.as_ptr().cast(), data.len(), size), data.len() as isize);
            libc::lseek(fd, end, libc::SEEK_SET);
        }
    };
    append(content);
    let mut file = open(fd, native, c"r");
    let mut last = None;
    let mut log = Vec::new();
    for op in ops {
        let result = match op {
            Op::Getc => {
                last = file.getc();
                format!("{last:?}")
            }
            Op::Ungetc => {
                if let Some(c) = last.take() {
                    file.ungetc(c);
                }
                String::new()
            }
            Op::Read(len) => {
                let mut buf = vec![0; *len];
                let n = file.read(&mut buf);
                last = None;
                format!("{n} {}", String::from_utf8_lossy(&buf[..n]))
            }
            Op::Line => {
                last = None;
                format!("{:?}", file.line())
            }
            Op::Grow(len) => {
                append(&vec![b'g'; *len]);
                String::new()
            }
            _ => unreachable!(),
        };
        // SAFETY: lseek has no memory effects.
        let at = unsafe { libc::lseek(fd, 0, libc::SEEK_CUR) };
        log.push(format!("at {at} eof {} error {} {result}", file.eof(), file.error()));
    }
    log.push(format!("closed {}", file.close()));
    log
}

#[test]
fn reading() {
    let mut found = Vec::new();
    for seed in 1..=2000 {
        let mut random = Random(0x9E37_79B9_7F4A_7C15 ^ seed << 20);
        let (len, lines) = (random.length(4096), [2, 50, 3000][random.below(3)]);
        let content = text(&mut random, len, lines);
        let ops: Vec<_> = (0..12)
            .map(|_| match random.below(8) {
                0 | 1 => Op::Getc,
                2 => Op::Ungetc,
                3 => Op::Grow(random.length(4096)),
                4 | 5 => Op::Line,
                _ => Op::Read(random.length(4096)),
            })
            .collect();
        let what = format!("{len} bytes, seed {seed}");
        found.extend(compare(&what, &ops, &read(&content, &ops, false), &read(&content, &ops, true)));
    }
    no_differences(&found);
}

#[derive(Debug, Clone)]
enum Step {
    Out(String),
    Err(String),
    Open,
    /// To one of the open streams.
    To(usize, String),
    Close(usize),
    /// `error()`, which goes past the buffer of standard error.
    Report,
    Progress,
    FlushAll,
    /// The child has copies of all buffers, writes to one, and ends with `exit()` or `_exit()`.
    Fork(bool),
}

/// The streams of a process, of one kind or the other.
struct Streams {
    native: bool,
    open: Vec<Box<dyn File>>,
}

unsafe extern "C" {
    #[cfg_attr(target_vendor = "apple", link_name = "__stdoutp")]
    static mut stdout: *mut libc::FILE;
    #[cfg_attr(target_vendor = "apple", link_name = "__stderrp")]
    static mut stderr: *mut libc::FILE;
}

impl Streams {
    fn write_stdout(&mut self, data: &[u8]) {
        if self.native {
            // SAFETY: only this thread uses the stream.
            Native(unsafe { stdout }).write(data);
        } else {
            stdio::stdout().write(data);
        }
    }

    fn write_stderr(&mut self, data: &[u8]) {
        if self.native {
            // SAFETY: only this thread uses the stream.
            Native(unsafe { stderr }).write(data);
        } else {
            gitcore::eprintf!("{}", gitcore::usage::b(data));
        }
    }

    // For all of them: only this thread uses the streams, and descriptors stay open.
    #[allow(clippy::undocumented_unsafe_blocks)]
    fn step(&mut self, step: &Step) {
        let past_the_buffer = |text: &[u8]| unsafe {
            libc::fflush(stderr);
            if text.is_empty() {
                return;
            }
            assert_eq!(libc::write(2, text.as_ptr().cast(), text.len()), text.len() as isize);
        };
        match step {
            Step::Out(data) => self.write_stdout(data.as_bytes()),
            Step::Err(data) => self.write_stderr(data.as_bytes()),
            Step::Open => self.open.push(open(cvt(unsafe { libc::dup(1) }), self.native, c"w")),
            Step::To(i, data) => {
                let n = self.open.len().max(1);
                if let Some(file) = self.open.get_mut(i % n) {
                    file.write(data.as_bytes());
                }
            }
            Step::Close(i) => {
                if !self.open.is_empty() {
                    let file = self.open.remove(i % self.open.len());
                    assert!(file.close());
                }
            }
            Step::Report if self.native => past_the_buffer(b"error: report\n"),
            Step::Report => _ = gitcore::error!(raw "report"),
            Step::Progress if self.native => {
                // display() of progress.c, with its fflush(stderr)
                for text in
                    ["steps:   0% (0/2)\r", "steps:  50% (1/2)\r", "steps: 100% (2/2)\r", "steps: 100% (2/2), done.\n"]
                {
                    self.write_stderr(text.as_bytes());
                    past_the_buffer(b"");
                }
            }
            Step::Progress => {
                let mut progress = start_progress(the_repository(), "steps", 2);
                (0..3).for_each(|n| progress.display(n));
                progress.stop();
            }
            Step::FlushAll if self.native => assert_eq!(unsafe { libc::fflush(std::ptr::null_mut()) }, 0),
            Step::FlushAll => stdio::flush_all(),
            Step::Fork(exits) => unsafe {
                let pid = cvt(libc::fork());
                if pid == 0 {
                    self.write_stdout(b"<child>");
                    self.write_stderr(b"<child>");
                    if !exits {
                        libc::_exit(0);
                    }
                    self.exit();
                }
                let mut status = 0;
                assert_eq!((libc::waitpid(pid, &mut status, 0), status), (pid, 0));
            },
        }
    }

    fn exit(&mut self) -> ! {
        if self.native {
            // SAFETY: no other thread does anything until the end.
            unsafe { libc::exit(0) }
        }
        stdio::exit(0)
    }
}

fn steps(seed: u64) -> Vec<Step> {
    let mut random = Random(0x9E37_79B9_7F4A_7C15 ^ seed << 20);
    let mut steps = Vec::new();
    for i in 0..4 + random.below(16) {
        let mut data = format!("<{i}>");
        if random.below(12) == 0 {
            let len = random.length(1024);
            data.push_str(&String::from_utf8(text(&mut random, len, 200)).unwrap());
        }
        if random.below(3) == 0 {
            data.push('\n');
        }
        steps.push(match random.below(16) {
            0..3 => Step::Out(data),
            3..6 => Step::Err(data),
            6..8 => Step::Open,
            8..11 => Step::To(random.below(9), data),
            11 => Step::Close(random.below(9)),
            12 => Step::Report,
            13 => Step::Progress,
            14 => Step::FlushAll,
            _ => Step::Fork(random.below(3) != 0),
        });
    }
    steps
}

/// The other side of [`exiting`], in a process of its own.
#[test]
fn exiting_process() {
    let Ok(plan) = std::env::var("ORI_TEST_STREAMS") else { return };
    let (seed, native) = plan.split_once(' ').unwrap();
    let (seed, native): (u64, bool) = (seed.parse().unwrap(), native.parse().unwrap());
    // SAFETY: standard input is a socket; standard output and error only get used from here.
    unsafe {
        cvt(libc::dup2(0, 1));
        cvt(libc::dup2(0, 2));
        // As git archive does.
        if seed % 4 != 0 {
            if native {
                assert_eq!(libc::setvbuf(stderr, std::ptr::null_mut(), libc::_IOLBF, libc::BUFSIZ as usize), 0);
            } else {
                stdio::buffer_lines_of_stderr();
            }
        }
    }
    let mut streams = Streams { native, open: Vec::new() };
    steps(seed).iter().for_each(|step| streams.step(step));
    streams.exit()
}

/// Each write of a process until it has ended, as all its streams go to a socket that keeps their limits.
fn writes_of_process(seed: u64, native: bool) -> Vec<String> {
    let (fd, other, terminal) = target(Kind::Datagrams);
    // SAFETY: the descriptor was made here, and the command becomes its owner.
    let input = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) };
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "exiting_process", "--nocapture", "--test-threads=1"])
        .env("ORI_TEST_STREAMS", format!("{seed} {native}"))
        .env("GIT_PROGRESS_DELAY", "0")
        .env("LC_ALL", "C")
        .stdin(input)
        .stdout(Stdio::null())
        .status()
        .unwrap();
    let mut writes: Vec<_> = arrived(Kind::Datagrams, -1, other, &terminal, &mut 0)
        .iter()
        .map(|data| String::from_utf8_lossy(data).into_owned())
        .collect();
    writes.push(status.to_string());
    // SAFETY: it was made here.
    unsafe { libc::close(other) };
    writes
}

/// What is left in the buffers at `exit()`: its order, and that of what goes past the buffers.
#[test]
fn exiting() {
    let mut found = Vec::new();
    for seed in 1..=400 {
        let (ours, native) = (writes_of_process(seed, false), writes_of_process(seed, true));
        if ours != native {
            found.push(format!("seed {seed}: {:?}\n ours   {ours:?}\n native {native:?}", steps(seed)));
        }
    }
    no_differences(&found);
}
