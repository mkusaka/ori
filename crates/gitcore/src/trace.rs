//! `GIT_TRACE*` output. Ported from trace.c.
//
// Copyright (C) 2000-2002 Michael R. Elkins <me@mutt.org>
// Copyright (C) 2002-2004 Oswald Buddenhagen <ossi@users.sf.net>
// Copyright (C) 2004 Theodore Y. Ts'o <tytso@mit.edu>
// Copyright (C) 2006 Mike McCormack
// Copyright (C) 2006 Christian Couder
// Licensed under the GPL, version 2 or later.

use crate::abspath::is_absolute_path;
use crate::cstdlib::StrCase;
use crate::quote::sq_quote_argv_pretty;
use crate::repository::Repository;
use crate::usage::{b, errno, strerror};
use crate::wrapper::*;
use crate::{stdio, strbuf};
use std::fmt;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering::Relaxed};

pub struct TraceKey {
    key: &'static str,
    fd: AtomicI32,
    initialized: AtomicBool,
    need_close: AtomicBool,
}

impl TraceKey {
    /// `key` is the full name of the environment variable.
    pub const fn new(key: &'static str) -> TraceKey {
        TraceKey { key, fd: AtomicI32::new(0), initialized: AtomicBool::new(false), need_close: AtomicBool::new(false) }
    }

    fn get_fd(&self, override_value: Option<&[u8]>) -> i32 {
        if self.initialized.load(Relaxed) {
            return self.fd.load(Relaxed);
        }
        let env;
        let trace: &[u8] = match override_value {
            Some(v) => v,
            None => {
                env = getenv(self.key).unwrap_or_default();
                &env
            }
        };
        if trace.is_empty() || trace == b"0" || trace.strcaseeq(b"false") {
            self.fd.store(0, Relaxed);
        } else if trace == b"1" || trace.strcaseeq(b"true") {
            self.fd.store(2, Relaxed);
        } else if trace.len() == 1 && trace[0].is_ascii_digit() {
            self.fd.store(i32::from(trace[0] - b'0'), Relaxed);
        } else if is_absolute_path(trace) {
            let fd = open(trace, libc::O_WRONLY | libc::O_APPEND | libc::O_CREAT, 0o666);
            if fd == -1 {
                warning!("could not open '{}' for tracing: {}", b(trace), strerror(errno()));
                self.disable();
            } else {
                self.fd.store(fd, Relaxed);
                self.need_close.store(true, Relaxed);
            }
        } else {
            warning!(
                "unknown trace value for '{}': {}\n         If you want to trace into a file, then please set {}\n         to an absolute pathname (starting with /)",
                self.key,
                b(trace),
                self.key
            );
            self.disable();
        }
        self.initialized.store(true, Relaxed);
        self.fd.load(Relaxed)
    }

    pub fn want(&self) -> bool {
        self.get_fd(None) != 0
    }

    pub fn disable(&self) {
        if self.need_close.swap(false, Relaxed) {
            close(self.fd.load(Relaxed));
        }
        self.fd.store(0, Relaxed);
        self.initialized.store(true, Relaxed);
    }

    /// Initializes the key from `value` instead of the environment.
    pub fn override_envvar(&self, value: &[u8]) {
        self.disable();
        self.initialized.store(false, Relaxed);
        self.get_fd(Some(value));
    }

    fn write(&self, buf: &[u8]) {
        if !write_in_full(self.get_fd(None), buf) {
            warning!("unable to write trace for {}: {}", self.key, strerror(errno()));
            self.disable();
        }
    }

    pub fn verbatim(&self, buf: &[u8]) {
        if self.want() {
            self.write(buf);
        }
    }
}

pub static TRACE_DEFAULT: TraceKey = TraceKey::new("GIT_TRACE");
pub static TRACE_PERFORMANCE: TraceKey = TraceKey::new("GIT_TRACE_PERFORMANCE");
pub static TRACE_SETUP: TraceKey = TraceKey::new("GIT_TRACE_SETUP");
static TRACE_BARE: TraceKey = TraceKey::new("GIT_TRACE_BARE");

/// Traces name the upstream file, so `run_command.rs` shows as `run-command.c`.
pub fn upstream_file(file: &str) -> String {
    let base = file.rsplit("/src/").next().unwrap_or(file);
    let Some(stem) = base.strip_suffix(".rs") else { return base.to_string() };
    // Unlike most, the files in trace2/ have underscores in their names.
    let stem = if stem.starts_with("trace2/") { stem.to_string() } else { stem.replace('_', "-") };
    format!("{stem}.c")
}

pub fn local_tm(secs: libc::time_t) -> libc::tm {
    // SAFETY: localtime_r fills the zeroed struct, which is a valid tm.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&secs, &mut tm);
        tm
    }
}

pub fn gettimeofday() -> (i64, u32) {
    let d = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    (d.as_secs() as i64, d.subsec_micros())
}

fn prepare_trace_line(file: &str, line: u32, key: &TraceKey) -> Option<Vec<u8>> {
    if !key.want() {
        return None;
    }
    let mut buf = Vec::new();
    if TRACE_BARE.want() {
        return Some(buf);
    }
    let (secs, usec) = gettimeofday();
    let tm = local_tm(secs as libc::time_t);
    let file = upstream_file(file);
    addf!(&mut buf, "{:02}:{:02}:{:02}.{:06} {}:{}", tm.tm_hour, tm.tm_min, tm.tm_sec, usec, file, line);
    while buf.len() < 40 {
        buf.push(b' ');
    }
    Some(buf)
}

fn print_trace_line(key: &TraceKey, mut buf: Vec<u8>) {
    strbuf::complete_line(&mut buf);
    key.write(&buf);
}

pub fn printf_key_fl(file: &str, line: u32, key: &TraceKey, args: fmt::Arguments<'_>) {
    if let Some(mut buf) = prepare_trace_line(file, line, key) {
        strbuf::addf(&mut buf, args);
        print_trace_line(key, buf);
    }
}

pub fn argv_printf_fl<S: AsRef<[u8]>>(file: &str, line: u32, argv: &[S], args: fmt::Arguments<'_>) {
    if let Some(mut buf) = prepare_trace_line(file, line, &TRACE_DEFAULT) {
        strbuf::addf(&mut buf, args);
        sq_quote_argv_pretty(&mut buf, argv);
        print_trace_line(&TRACE_DEFAULT, buf);
    }
}

#[macro_export]
macro_rules! trace_printf_key {
    ($key:expr, $($a:tt)*) => {{
        let key: &$crate::trace::TraceKey = $key;
        if key.want() {
            $crate::trace::printf_key_fl(file!(), line!(), key, format_args!($($a)*));
        }
    }};
}
#[macro_export]
macro_rules! trace_printf {
    ($($a:tt)*) => { $crate::trace_printf_key!(&$crate::trace::TRACE_DEFAULT, $($a)*) };
}
#[macro_export]
macro_rules! trace_argv_printf {
    ($argv:expr, $($a:tt)*) => {
        if $crate::trace::TRACE_DEFAULT.want() {
            $crate::trace::argv_printf_fl(file!(), line!(), $argv, format_args!($($a)*));
        }
    };
}
#[macro_export]
macro_rules! trace_performance_leave {
    ($($a:tt)*) => {
        $crate::trace::performance_leave_fl(file!(), line!(), $crate::trace::getnanotime(), Some(format_args!($($a)*)))
    };
}

struct Perf {
    start: [u64; 10],
    indent: usize,
}
static PERF: Mutex<Perf> = Mutex::new(Perf { start: [0; 10], indent: 0 });

pub fn performance_enter() -> u64 {
    if !TRACE_PERFORMANCE.want() {
        return 0;
    }
    let now = getnanotime();
    let mut p = PERF.lock().unwrap_or_else(|e| e.into_inner());
    let i = p.indent;
    p.start[i] = now;
    if i + 1 < p.start.len() {
        p.indent += 1;
    } else {
        BUG!("Too deep indentation");
    }
    now
}

pub fn performance_fl(file: &str, line: u32, nanos: u64, args: Option<fmt::Arguments<'_>>) {
    let Some(mut buf) = prepare_trace_line(file, line, &TRACE_PERFORMANCE) else { return };
    addf!(&mut buf, "performance: {:.9} s", nanos as f64 / 1e9);
    if let Some(args) = args {
        let indent = PERF.lock().unwrap_or_else(|e| e.into_inner()).indent;
        if indent >= 10 {
            BUG!("Too deep indentation");
        }
        addf!(&mut buf, ":{:indent$} ", "");
        strbuf::addf(&mut buf, args);
    }
    print_trace_line(&TRACE_PERFORMANCE, buf);
}

pub fn performance_leave_fl(file: &str, line: u32, nanos: u64, args: Option<fmt::Arguments<'_>>) {
    let since = {
        let mut p = PERF.lock().unwrap_or_else(|e| e.into_inner());
        p.indent = p.indent.saturating_sub(1);
        p.start[p.indent]
    };
    if args.is_some() {
        performance_fl(file, line, nanos.wrapping_sub(since), args);
    }
}

fn quote_crnl(path: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(path.len());
    for &c in path {
        match c {
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\r' => out.extend_from_slice(b"\\r"),
            _ => out.push(c),
        }
    }
    out
}

pub fn repo_setup(r: &Repository) {
    if !TRACE_SETUP.want() {
        return;
    }
    let or_null = |v: Option<&'static [u8]>| quote_crnl(v.unwrap_or(b"(null)"));
    trace_printf_key!(&TRACE_SETUP, "setup: git_dir: {}\n", b(&quote_crnl(r.git_dir())));
    trace_printf_key!(&TRACE_SETUP, "setup: git_common_dir: {}\n", b(&quote_crnl(r.common_dir())));
    trace_printf_key!(&TRACE_SETUP, "setup: worktree: {}\n", b(&or_null(r.work_tree())));
    trace_printf_key!(&TRACE_SETUP, "setup: cwd: {}\n", b(&quote_crnl(&xgetcwd())));
    trace_printf_key!(&TRACE_SETUP, "setup: prefix: {}\n", b(&or_null(r.prefix.get())));
}

fn highres_nanos() -> u64 {
    // Upstream uses clock_gettime() only where config.mak.uname knows about it.
    if cfg!(target_os = "macos") {
        return 0;
    }
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `ts` is valid for writes.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) } != 0 {
        return 0;
    }
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

/// Nanoseconds since the epoch, favouring precision over accuracy.
pub fn getnanotime() -> u64 {
    static OFFSET: AtomicU64 = AtomicU64::new(0);
    let wall = || {
        let (s, us) = gettimeofday();
        s as u64 * 1_000_000_000 + u64::from(us) * 1000
    };
    match OFFSET.load(Relaxed) {
        0 => {
            let now = wall();
            let highres = highres_nanos();
            OFFSET.store(if highres != 0 { now - highres } else { 1 }, Relaxed);
            now
        }
        1 => wall(),
        offset => offset + highres_nanos(),
    }
}

static COMMAND_LINE: Mutex<Vec<u8>> = Mutex::new(Vec::new());

fn print_command_performance_atexit() {
    let line = COMMAND_LINE.lock().unwrap_or_else(|e| e.into_inner()).clone();
    trace_performance_leave!("git command:{}", b(&line));
}

pub fn command_performance<S: AsRef<[u8]>>(argv: &[S]) {
    if !TRACE_PERFORMANCE.want() {
        return;
    }
    let mut line = COMMAND_LINE.lock().unwrap_or_else(|e| e.into_inner());
    if line.is_empty() {
        stdio::atexit(print_command_performance_atexit);
    }
    line.clear();
    sq_quote_argv_pretty(&mut line, argv);
    drop(line);
    performance_enter();
}
