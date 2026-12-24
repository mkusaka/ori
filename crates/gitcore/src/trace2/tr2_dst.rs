//! Where a target writes to. Ported from trace2/tr2_dst.c.

use super::tr2_sid;
use super::tr2_sysenv::{self, Var};
use crate::abspath::{is_absolute_path, is_dir_sep, is_directory};
use crate::cstdlib::atoi;
use crate::usage::{b, errno, set_c_format, set_errno, strerror};
use crate::wrapper::{close, open, stat};
use crate::{sigchain, strbuf};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

/// Attempts at creating an automatically named trace file.
const MAX_AUTO_ATTEMPTS: u32 = 10;
/// Its presence in a directory makes us discard new traces there.
const DISCARD_SENTINEL_NAME: &[u8] = b"git-trace2-discard";
/// `sizeof(sun_path)`
#[cfg(target_os = "macos")]
const SUN_PATH_LEN: usize = 104;
#[cfg(not(target_os = "macos"))]
const SUN_PATH_LEN: usize = 108;

pub struct Dst {
    sysenv_var: Var,
    fd: AtomicI32,
    initialized: AtomicBool,
    need_close: AtomicBool,
    too_many_files: AtomicBool,
}

fn want_warning() -> bool {
    static DEBUG: OnceLock<bool> = OnceLock::new();
    *DEBUG.get_or_init(|| tr2_sysenv::get(Var::DstDebug).is_some_and(|v| atoi(&v) > 0))
}

static IN_SIGNAL: AtomicBool = AtomicBool::new(false);

/// Called from the signal handler, which may have interrupted a writer.
pub fn in_signal() {
    IN_SIGNAL.store(true, Relaxed);
}

enum TooMany {
    No,
    /// The sentinel exists, so tracing is off.
    SentinelExists,
    /// There was no sentinel. Traces go to the new one, if it was created.
    Created(i32),
}

/// We expect that some trace processing system gradually collects the files.
/// After it removed the sentinel, we start to write traces again.
fn too_many_files(dir: &[u8]) -> TooMany {
    let max_files = tr2_sysenv::get(Var::MaxFiles).filter(|v| !v.is_empty()).map_or(0, |v| atoi(&v));
    let Ok(max_files @ 1..) = usize::try_from(max_files) else { return TooMany::No };
    let sentinel_path = [dir, DISCARD_SENTINEL_NAME].concat();
    if stat(&sentinel_path).is_some() {
        return TooMany::SentinelExists;
    }
    // readdir() also returns "." and "..".
    let file_count = std::fs::read_dir(OsStr::from_bytes(dir))
        .map_or(0, |d| 2 + d.take_while(Result::is_ok).take(max_files).count());
    if file_count < max_files {
        return TooMany::No;
    }
    TooMany::Created(open(&sentinel_path, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL, 0o666))
}

/// Returns the descriptor, or -1 with errno set. Children inherit it. The path
/// is shorter than SUN_PATH_LEN.
fn try_uds_connect(path: &[u8], sock_type: i32) -> i32 {
    // SAFETY: all zeros is a valid address of an unspecified family.
    let mut sa: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    sa.sun_family = libc::AF_UNIX as _;
    for (to, &c) in sa.sun_path.iter_mut().zip(path) {
        *to = c as _;
    }
    // SAFETY: takes no pointers.
    let fd = unsafe { libc::socket(libc::AF_UNIX, sock_type, 0) };
    if fd == -1 {
        return -1;
    }
    // SAFETY: the address has the given length and lives during the call.
    if unsafe { libc::connect(fd, (&raw const sa).cast(), size_of_val(&sa) as libc::socklen_t) } == -1 {
        let saved_errno = errno();
        close(fd);
        set_errno(saved_errno);
        return -1;
    }
    fd
}

impl Dst {
    pub const fn new(sysenv_var: Var) -> Dst {
        Dst {
            sysenv_var,
            fd: AtomicI32::new(0),
            initialized: AtomicBool::new(false),
            need_close: AtomicBool::new(false),
            too_many_files: AtomicBool::new(false),
        }
    }

    pub fn has_too_many_files(&self) -> bool {
        self.too_many_files.load(Relaxed)
    }

    pub fn disable(&self) {
        if self.need_close.swap(false, Relaxed) {
            close(self.fd.load(Relaxed));
        }
        self.fd.store(0, Relaxed);
        self.initialized.store(true, Relaxed);
    }

    fn name(&self) -> &'static str {
        tr2_sysenv::display_name(self.sysenv_var)
    }

    fn set_opened(&self, fd: i32) -> i32 {
        self.fd.store(fd, Relaxed);
        self.need_close.store(true, Relaxed);
        fd
    }

    fn try_auto_path(&self, tgt_prefix: &[u8]) -> i32 {
        let sid = tr2_sid::get();
        let sid = sid.rsplit(|&c| c == b'/').next().unwrap_or_default();
        let mut dir = tgt_prefix.to_vec();
        if !dir.last().is_some_and(|&c| is_dir_sep(c)) {
            dir.push(b'/');
        }
        let base_path = [&dir, sid].concat();
        let fd = match too_many_files(&dir) {
            TooMany::No => {
                let mut fd = -1;
                for attempt in 0..MAX_AUTO_ATTEMPTS {
                    let mut path = base_path.clone();
                    if attempt > 0 {
                        addf!(path, ".{}", attempt);
                    }
                    fd = open(&path, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL, 0o666);
                    if fd != -1 {
                        break;
                    }
                }
                fd
            }
            TooMany::Created(fd) => {
                self.too_many_files.store(true, Relaxed);
                fd
            }
            TooMany::SentinelExists => {
                if want_warning() {
                    warning!(
                        "trace2: not opening {} trace file due to too many files in target directory {}",
                        self.name(),
                        b(tgt_prefix)
                    );
                }
                return 0;
            }
        };
        if fd == -1 {
            return self.open_failed(&base_path, "%.*s");
        }
        self.set_opened(fd)
    }

    fn open_failed(&self, path: &[u8], conversion: &str) -> i32 {
        let e = errno();
        if want_warning() {
            set_c_format(format_args!("trace2: could not open '{conversion}' for '%s' tracing: %s"));
            warning!("trace2: could not open '{}' for '{}' tracing: {}", b(path), self.name(), strerror(e));
        }
        self.disable();
        0
    }

    fn try_path(&self, path: &[u8]) -> i32 {
        match open(path, libc::O_WRONLY | libc::O_APPEND | libc::O_CREAT, 0o666) {
            -1 => self.open_failed(path, "%s"),
            fd => self.set_opened(fd),
        }
    }

    /// `af_unix:[<type>:]<absolute-path>`. Without a type, `stream` is tried
    /// before `dgram`; either will do, as every message is one write.
    fn try_unix_domain_socket(&self, tgt_value: &[u8]) -> i32 {
        let value = tgt_value.strip_prefix(b"af_unix:").unwrap_or_default();
        let (path, stream, dgram) = if let Some(path) = value.strip_prefix(b"stream:") {
            (path, true, false)
        } else if let Some(path) = value.strip_prefix(b"dgram:") {
            (path, false, true)
        } else {
            (value, true, true)
        };
        if path.is_empty() || !is_absolute_path(path) || path.len() >= SUN_PATH_LEN {
            if want_warning() {
                if path.is_empty() {
                    warning!("trace2: invalid AF_UNIX value '{}' for '{}' tracing", b(tgt_value), self.name());
                } else {
                    warning!("trace2: invalid AF_UNIX path '{}' for '{}' tracing", b(path), self.name());
                }
            }
            self.disable();
            return 0;
        }
        let mut fd = -1;
        if stream {
            fd = try_uds_connect(path, libc::SOCK_STREAM);
        }
        if dgram && (!stream || fd < 0 && errno() == libc::EPROTOTYPE) {
            fd = try_uds_connect(path, libc::SOCK_DGRAM);
        }
        if fd >= 0 {
            return self.set_opened(fd);
        }
        if want_warning() {
            warning!(
                "trace2: could not connect to socket '{}' for '{}' tracing: {}",
                b(path),
                self.name(),
                strerror(errno())
            );
        }
        self.disable();
        0
    }

    fn get_trace_fd(&self) -> i32 {
        if self.initialized.swap(true, Relaxed) {
            return self.fd.load(Relaxed);
        }
        let value = tr2_sysenv::get(self.sysenv_var).unwrap_or_default();
        let fd = match value.as_slice() {
            b"" | b"0" => 0,
            v if v.eq_ignore_ascii_case(b"false") => 0,
            b"1" => 2,
            v if v.eq_ignore_ascii_case(b"true") => 2,
            [c @ b'0'..=b'9'] => i32::from(c - b'0'),
            v if is_absolute_path(v) => {
                return if is_directory(v) { self.try_auto_path(v) } else { self.try_path(v) };
            }
            v if v.starts_with(b"af_unix:") => return self.try_unix_domain_socket(v),
            v => {
                // Always warn about malformed values.
                warning!("trace2: unknown value for '{}': '{}'", self.name(), b(v));
                self.disable();
                return 0;
            }
        };
        self.fd.store(fd, Relaxed);
        fd
    }

    pub fn want(&self) -> bool {
        self.get_trace_fd() != 0
    }

    /// Writes a whole message at once and does not retry after a short write,
    /// because the rest could end up between the messages of others.
    pub fn write_line(&self, mut line: Vec<u8>) {
        // Concurrent changes to the SIGPIPE handler would mix them up.
        static LOCK: Mutex<()> = Mutex::new(());
        let fd = self.get_trace_fd();
        strbuf::complete_line(&mut line);
        let guard = (!IN_SIGNAL.load(Relaxed)).then(|| LOCK.lock().unwrap_or_else(|e| e.into_inner()));
        sigchain::push_ignore(libc::SIGPIPE);
        // SAFETY: `line` is valid for its length.
        let bytes = unsafe { libc::write(fd, line.as_ptr().cast(), line.len()) };
        let e = errno();
        sigchain::pop(libc::SIGPIPE);
        drop(guard);
        if bytes < 0 {
            self.disable();
            if want_warning() {
                warning!("unable to write trace to '{}': {}", self.name(), strerror(e));
            }
            set_errno(e);
        }
    }
}
